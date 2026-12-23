//! Screenshots: whole screen, one monitor, the focused window, or an
//! interactively picked region/window. Saved as PNG and/or put on the clipboard.
//!
//! The region picker freezes the screen: it copies the root into a pixmap,
//! shows a dimmed copy in an override-redirect window, and copies the bright
//! original into the selection. All of that stays in the X server (CopyArea
//! and one RENDER fill, issue #29): opening the picker moves no pixels through
//! mlcde, which matters when the screen lives in VRAM and a game keeps the GPU
//! busy. Only the chosen rectangle is read back, from the frozen copy, so what
//! you saw when you pressed the key is what you get.
//!
//! PNG encoding and file writing run on a worker thread (issue #28); the
//! result comes back through [`Jobs`] and finishes on the main loop (clipboard,
//! notice, `screenshot` hook).
//!
//! Window captures (window mode, a click on a window in the picker, and a
//! fullscreen client covering the area, issues #31 and #33) read the window's
//! own contents rather than the screen: nothing that overlaps it, and the
//! part off the screen too. A window that is already redirected (compositor
//! on, zoom view open) is read at once through NameWindowPixmap. Otherwise it
//! is redirected for the capture, asked to repaint (Expose), and read once
//! its Damage goes quiet or after WIN_WAIT: a fullscreen game that flips
//! pages is then read from a complete frame instead of the front buffer.
//!
//! The clipboard is served by the WM itself (it outlives any helper process),
//! as `image/png`, with INCR transfers for images larger than one request.

use std::collections::{HashMap, HashSet};
use std::os::fd::RawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection as _};
use x11rb::protocol::render::{self, ConnectionExt as _, PictOp};
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use crate::draw::Canvas;
use crate::layout::Rect;
use crate::wm::{Arg, Core};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every monitor (the whole root window).
    Screen,
    /// The monitor under the pointer.
    Monitor,
    /// The focused window.
    Window,
    /// Drag a rectangle, or click a window.
    Region,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "screen" | "full" | "all" => Mode::Screen,
            "monitor" | "output" => Mode::Monitor,
            "window" => Mode::Window,
            "region" | "select" | "area" => Mode::Region,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Opts {
    pub mode: Mode,
    /// Explicit output file; otherwise a timestamped name in the configured dir.
    pub file: Option<PathBuf>,
    pub save: bool,
    pub clipboard: bool,
    /// Seconds to wait before capturing (#34), with a countdown in the bar.
    pub delay: f64,
}

/// A screenshot waiting for its delay (#34).
pub struct Delayed {
    opts: Opts,
    at: Instant,
    /// The countdown last shown, in whole seconds.
    shown: u64,
}

/// An image in 0xRRGGBB pixels.
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// The rectangle spanned by two corners (both inclusive).
pub fn span(a: (i32, i32), b: (i32, i32)) -> Rect {
    let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
    let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
    Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1)
}

/// `r ∩ bounds`, or None if they don't overlap.
pub fn clamp(r: Rect, bounds: Rect) -> Option<Rect> {
    let x0 = r.x.max(bounds.x);
    let y0 = r.y.max(bounds.y);
    let x1 = (r.x + r.w).min(bounds.x + bounds.w);
    let y1 = (r.y + r.h).min(bounds.y + bounds.h);
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    Rect::new(x0, y0, (a.x + a.w).max(b.x + b.w) - x0, (a.y + a.h).max(b.y + b.h) - y0)
}

pub fn encode_png(img: &Image) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, img.w as u32, img.h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut w = enc.write_header().map_err(|e| e.to_string())?;
        let mut rgb = Vec::with_capacity(img.px.len() * 3);
        for p in &img.px {
            rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
        w.write_image_data(&rgb).map_err(|e| e.to_string())?;
    }
    Ok(out)
}

/// `Screenshot_2026-11-28_14-03-07.png` for a broken-down local time.
pub fn file_name(t: &libc::tm) -> String {
    format!(
        "Screenshot_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png",
        t.tm_year + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    )
}

fn local_now() -> libc::tm {
    // SAFETY: time/localtime_r only write into the struct we pass.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Expands a leading `~` and `$HOME`.
pub fn expand(p: &str) -> PathBuf {
    let h = home();
    if let Some(rest) = p.strip_prefix("~/") {
        return h.join(rest);
    }
    if p == "~" {
        return h;
    }
    PathBuf::from(p.replace("$HOME", &h.to_string_lossy()))
}

/// XDG_PICTURES_DIR from `user-dirs.dirs` (falls back to ~/Pictures).
fn pictures_dir() -> PathBuf {
    let cfg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    if let Ok(s) = std::fs::read_to_string(cfg.join("user-dirs.dirs")) {
        for line in s.lines() {
            if let Some(v) = line.trim().strip_prefix("XDG_PICTURES_DIR=") {
                return expand(v.trim_matches('"'));
            }
        }
    }
    home().join("Pictures")
}

pub fn default_dir(configured: Option<&str>) -> PathBuf {
    match configured {
        Some(d) => expand(d),
        None => pictures_dir().join("Screenshots"),
    }
}

/// A path in `dir` that doesn't exist yet and isn't being written.
fn unique(dir: &Path, name: &str, pending: &HashSet<PathBuf>) -> PathBuf {
    let free = |p: &PathBuf| !p.exists() && !pending.contains(p);
    let p = dir.join(name);
    if free(&p) {
        return p;
    }
    let stem = name.trim_end_matches(".png");
    (2..).map(|i| dir.join(format!("{stem}-{i}.png"))).find(free).unwrap()
}

/// Writes `data` to `path` atomically (temp file in the same dir + rename), so
/// a reader polling for the file never sees it half-written.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.part"));
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// A finished background encode.
struct Done {
    path: Option<PathBuf>,
    clipboard: bool,
    w: usize,
    h: usize,
    result: Result<Vec<u8>, String>,
}

/// Screenshots being encoded/saved on worker threads.
pub struct Jobs {
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
    /// Read end of a pipe the workers write a byte to when they finish; the
    /// main loop polls it.
    wake_rd: RawFd,
    wake_wr: RawFd,
    /// Paths reserved by running jobs (so two quick shots get different names).
    pending: HashSet<PathBuf>,
}

impl Default for Jobs {
    fn default() -> Jobs {
        let (tx, rx) = mpsc::channel();
        let mut fds = [-1; 2];
        // SAFETY: fds has room for two descriptors.
        unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
        Jobs { tx, rx, wake_rd: fds[0], wake_wr: fds[1], pending: HashSet::new() }
    }
}

impl Jobs {
    /// The fd the main loop should poll for finished jobs (-1: none).
    pub fn fd(&self) -> RawFd {
        self.wake_rd
    }

    /// The write end of the wake-up pipe, for other worker threads (the
    /// wallpaper) to wake the main loop with one byte.
    pub fn waker(&self) -> RawFd {
        self.wake_wr
    }

    fn spawn(&mut self, img: Image, path: Option<PathBuf>, clipboard: bool) {
        if let Some(p) = &path {
            self.pending.insert(p.clone());
        }
        let (tx, wake) = (self.tx.clone(), self.wake_wr);
        let (w, h) = (img.w, img.h);
        let run = move || {
            let result = encode_png(&img).and_then(|png| {
                if let Some(p) = &path {
                    write_atomic(p, &png).map_err(|e| format!("{}: {e}", p.display()))?;
                }
                Ok(png)
            });
            let _ = tx.send(Done { path, clipboard, w, h, result });
            // SAFETY: one byte to our own pipe (non-blocking; a full pipe
            // already means the main loop will wake).
            unsafe { libc::write(wake, [1u8].as_ptr() as *const libc::c_void, 1) };
        };
        if let Err(e) = std::thread::Builder::new().name("mlcde-shot".into()).spawn(run) {
            // can't happen in practice; report through the same path
            let _ = self.tx.send(Done { path: None, clipboard: false, w, h, result: Err(e.to_string()) });
            // SAFETY: as above.
            unsafe { libc::write(self.wake_wr, [1u8].as_ptr() as *const libc::c_void, 1) };
        }
    }
}

/// The interactive picker while it is open.
pub struct Picker {
    pub win: Window,
    opts: Opts,
    bright: Pixmap,
    dim: Pixmap,
    gc: Gcontext,
    cursor: Cursor,
    /// Window rectangles (root coordinates), topmost first, with the client
    /// window (None for the bars).
    targets: Vec<(Option<Window>, Rect)>,
    start: Option<(i32, i32)>,
    cur: (i32, i32),
    /// Everything drawn last frame, so it can be cleared back to the dim image.
    drawn: Option<Rect>,
    /// Still trying to grab the pointer (a key binding or a game may hold it
    /// for a moment) until this deadline; None once grabbed or given up.
    grab_until: Option<Instant>,
}

/// A capture of one window's own contents (#31, #33), waiting for the
/// window to repaint into the pixmap we redirected it to.
pub struct WinShot {
    win: Window,
    opts: Opts,
    /// The part to keep, in the window's coordinates (None: all of it).
    crop: Option<Rect>,
    /// We redirected the window for this capture: undo it when done.
    redirected: bool,
    damage: u32,
    deadline: Instant,
    last_damage: Option<Instant>,
}

/// Longest wait for a redirected window to repaint.
const WIN_WAIT: Duration = Duration::from_millis(600);
/// The window counts as repainted once no damage came for this long.
const WIN_QUIET: Duration = Duration::from_millis(80);

/// How long the picker keeps retrying its grabs before giving up.
const GRAB_WAIT: Duration = Duration::from_millis(500);
/// Retry interval while waiting for the grabs (driven by the main loop timer).
pub const GRAB_RETRY: Duration = Duration::from_millis(10);

/// One clipboard transfer too big for a single property write.
struct Incr {
    property: Atom,
    target: Atom,
    sent: usize,
    started: Instant,
}

/// The clipboard contents mlcde is serving.
#[derive(Default)]
pub struct Clip {
    png: Option<std::rc::Rc<Vec<u8>>>,
    incr: HashMap<Window, Incr>,
}

impl Picker {
    /// After an Expose the window shows only its background again.
    pub fn forget_drawn(&mut self) {
        self.drawn = None;
    }
}

impl Clip {
    pub fn is_idle(&self) -> bool {
        self.incr.is_empty()
    }
}

impl Core {
    /// Takes a screenshot. Returns the saved path (None if nothing was saved yet:
    /// region mode returns at once and finishes when the user picks something).
    pub fn screenshot(&mut self, opts: Opts) -> Result<Option<String>, String> {
        if self.picker.is_some() {
            return Err("a screenshot selection is already open".into());
        }
        if opts.delay > 0.0 {
            return self.screenshot_later(opts);
        }
        let root = Rect::new(0, 0, self.screen_w, self.screen_h);
        let r = match opts.mode {
            Mode::Region => return self.open_picker(opts).map(|()| None),
            Mode::Screen => root,
            Mode::Monitor => {
                let (x, y) = self.pointer();
                self.monitors.get(self.monitor_at(x, y)).map(|m| m.rect).ok_or("no monitor")?
            }
            Mode::Window => {
                let w = self.focused.ok_or("no focused window")?;
                return self.capture_window(w, None, opts).map(Some);
            }
        };
        let r = clamp(r, root).ok_or("nothing to capture: the area is off-screen")?;
        if let Some((w, crop)) = self.fullscreen_covering(r) {
            return self.capture_window(w, Some(crop), opts).map(Some);
        }
        let img = self.grab_root(r)?;
        self.deliver(img, &opts).map(Some)
    }

    /// Schedules a delayed capture. Returns where it will be saved (None for
    /// a region: the picker opens when the delay is up).
    fn screenshot_later(&mut self, mut opts: Opts) -> Result<Option<String>, String> {
        if self.shot_delayed.is_some() {
            return Err("a delayed screenshot is already waiting".into());
        }
        let delay = opts.delay.min(3600.0);
        opts.delay = 0.0;
        let what = if opts.mode == Mode::Region { None } else { Some(self.plan(&mut opts)?) };
        self.shot_delayed = Some(Delayed { opts, at: Instant::now() + Duration::from_secs_f64(delay), shown: 0 });
        self.shot_countdown();
        Ok(what)
    }

    /// Updates the countdown notice and takes the screenshot when it's time.
    pub fn shot_countdown(&mut self) {
        let Some(d) = self.shot_delayed.as_mut() else { return };
        let left = d.at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let Some(d) = self.shot_delayed.take() else { return };
            // clear the countdown so it isn't in the picture
            self.notice = None;
            self.dirty_bar = true;
            self.draw_bars();
            let _ = self.conn.flush();
            let file = d.opts.file.clone();
            if let Err(e) = self.screenshot(d.opts) {
                if let Some(p) = file {
                    self.shots.pending.remove(&p);
                }
                self.report_error(format!("screenshot: {e}"));
            }
            return;
        }
        let secs = left.as_secs_f64().ceil() as u64;
        if secs != d.shown {
            d.shown = secs;
            self.notice(format!("screenshot in {secs}…"));
        }
    }

    pub fn shot_delay_deadline(&self) -> Option<Instant> {
        let d = self.shot_delayed.as_ref()?;
        // wake at each whole second for the countdown, and at the end
        let left = d.at.saturating_duration_since(Instant::now());
        let frac = Duration::from_secs_f64(left.as_secs_f64().fract());
        Some(Instant::now() + if frac.is_zero() { left.min(Duration::from_secs(1)) } else { frac })
    }

    /// A fullscreen client whose window covers all of `r` (root coordinates),
    /// with `r` in its coordinates. Without a compositor a game's frames may
    /// never reach the root window's contents (#31), so it's read directly.
    fn fullscreen_covering(&self, r: Rect) -> Option<(Window, Rect)> {
        self.clients.values().filter(|c| c.fullscreen && self.on_screen(c.win)).find_map(|c| {
            let wr = self.window_rect(c.win)?;
            let inside = r.x >= wr.x && r.y >= wr.y && r.x + r.w <= wr.x + wr.w && r.y + r.h <= wr.y + wr.h;
            inside.then(|| (c.win, Rect::new(r.x - wr.x, r.y - wr.y, r.w, r.h)))
        })
    }

    /// Where a capture will be saved, reserved now so a delayed one keeps
    /// its name (and two quick ones get different names).
    fn plan(&mut self, opts: &mut Opts) -> Result<String, String> {
        if !opts.save {
            return Ok("clipboard".into());
        }
        let p = match &opts.file {
            Some(f) => f.clone(),
            None => {
                let dir = default_dir(self.cfg.screenshot.dir.as_deref());
                std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                unique(&dir, &file_name(&local_now()), &self.shots.pending)
            }
        };
        self.shots.pending.insert(p.clone());
        opts.file = Some(p.clone());
        Ok(p.to_string_lossy().into_owned())
    }

    /// Captures `win`'s own contents (or `crop` of it). Returns where it will
    /// be saved; it may finish a little later (see [`WinShot`]).
    fn capture_window(&mut self, win: Window, crop: Option<Rect>, mut opts: Opts) -> Result<String, String> {
        if let Some(img) = self.read_window(win, crop) {
            return self.deliver(img?, &opts);
        }
        // not redirected: without XComposite, read the screen as before
        if self.winshot.is_some() || !self.thumbs.available {
            let r = self.window_rect(win).ok_or("can't get the window's geometry")?;
            let r = match crop {
                Some(c) => Rect::new(r.x + c.x, r.y + c.y, c.w, c.h),
                None => r,
            };
            let r = clamp(r, Rect::new(0, 0, self.screen_w, self.screen_h)).ok_or("the window is off-screen")?;
            let img = self.grab_root(r)?;
            return self.deliver(img, &opts);
        }
        use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
        use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
        if self.conn.composite_redirect_window(win, Redirect::AUTOMATIC).ok().and_then(|c| c.check().ok()).is_none() {
            return Err("can't redirect the window".into());
        }
        let what = self.plan(&mut opts)?;
        let mut damage = NONE;
        if !self.damage_ready.get() {
            let ok = self.conn.damage_query_version(1, 1).ok().and_then(|c| c.reply().ok()).is_some();
            self.damage_ready.set(ok);
        }
        if self.damage_ready.get()
            && let Ok(id) = self.conn.generate_id()
            && self.conn.damage_create(id, win, ReportLevel::NON_EMPTY).is_ok()
        {
            damage = id;
        }
        // the new pixmap starts as a copy of the screen (with whatever overlaps
        // the window): ask the client to repaint all of it
        let _ = self.conn.clear_area(true, win, 0, 0, 0, 0);
        let _ = self.conn.flush();
        self.winshot = Some(WinShot {
            win,
            opts,
            crop,
            redirected: true,
            damage,
            deadline: Instant::now() + WIN_WAIT,
            last_damage: None,
        });
        Ok(what)
    }

    /// Reads a redirected window's pixmap: None if it isn't redirected.
    fn read_window(&self, win: Window, crop: Option<Rect>) -> Option<Result<Image, String>> {
        use x11rb::protocol::composite::ConnectionExt as _;
        let g = self.conn.get_geometry(win).ok()?.reply().ok()?;
        let pix = self.conn.generate_id().ok()?;
        self.conn.composite_name_window_pixmap(win, pix).ok()?.check().ok()?;
        // the pixmap includes the border
        let bw = g.border_width as i32;
        let inside = Rect::new(0, 0, g.width as i32, g.height as i32);
        let area = match crop {
            Some(c) => clamp(c, inside),
            None => Some(inside),
        };
        let img = match area {
            Some(a) => self.grab(pix, Rect::new(a.x + bw, a.y + bw, a.w, a.h)),
            None => Err("nothing to capture".into()),
        };
        let _ = self.conn.free_pixmap(pix);
        Some(img)
    }

    /// DamageNotify for a window capture: the window is repainting.
    pub fn winshot_damage(&mut self, damage: u32) -> bool {
        use x11rb::protocol::damage::ConnectionExt as _;
        let Some(w) = self.winshot.as_mut().filter(|w| w.damage == damage && damage != NONE) else { return false };
        w.last_damage = Some(Instant::now());
        let _ = self.conn.damage_subtract(damage, NONE, NONE);
        true
    }

    pub fn winshot_deadline(&self) -> Option<Instant> {
        let w = self.winshot.as_ref()?;
        Some(w.last_damage.map_or(w.deadline, |t| (t + WIN_QUIET).min(w.deadline)))
    }

    /// Called from the timers: finishes a window capture once it repainted.
    pub fn winshot_tick(&mut self) {
        let now = Instant::now();
        if self.winshot_deadline().is_none_or(|t| t > now) {
            return;
        }
        let Some(w) = self.winshot.take() else { return };
        let img = self.read_window(w.win, w.crop).unwrap_or_else(|| Err("the window went away".into()));
        use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
        use x11rb::protocol::damage::ConnectionExt as _;
        if w.damage != NONE {
            let _ = self.conn.damage_destroy(w.damage);
        }
        if w.redirected {
            let _ = self.conn.composite_unredirect_window(w.win, Redirect::AUTOMATIC);
        }
        let r = img.and_then(|img| self.deliver(img, &w.opts));
        if let Err(e) = r {
            if let Some(p) = &w.opts.file {
                self.shots.pending.remove(p);
            }
            self.report_error(format!("screenshot: {e}"));
        }
    }

    fn pointer(&self) -> (i32, i32) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|p| (p.root_x as i32, p.root_y as i32))
            .unwrap_or((0, 0))
    }

    /// A window's inside (border excluded), in root coordinates.
    fn window_rect(&self, w: Window) -> Option<Rect> {
        let g = self.conn.get_geometry(w).ok()?.reply().ok()?;
        let t = self.conn.translate_coordinates(w, self.root, 0, 0).ok()?.reply().ok()?;
        Some(Rect::new(t.dst_x as i32, t.dst_y as i32, g.width as i32, g.height as i32))
    }

    /// Reads `r` (root coordinates, already clamped) from the root window.
    fn grab_root(&self, r: Rect) -> Result<Image, String> {
        self.grab(self.root, r)
    }

    /// Reads `r` from a window or a pixmap: through shared memory when the
    /// server offers MIT-SHM (#30), else with a plain GetImage.
    fn grab(&self, d: Drawable, r: Rect) -> Result<Image, String> {
        if let Some(img) = self.grab_shm(d, r) {
            return img;
        }
        self.grab_socket(d, r)
    }

    /// MIT-SHM GetImage: the server writes the pixels straight into a shared
    /// segment instead of sending them through the socket. None if SHM isn't
    /// usable (no extension, or a remote display: the attach fails once and
    /// isn't tried again).
    fn grab_shm(&self, d: Drawable, r: Rect) -> Option<Result<Image, String>> {
        use x11rb::protocol::shm::ConnectionExt as _;
        if self.shm.get() == Some(false) {
            return None;
        }
        if self.shm.get().is_none() {
            let ok = self.conn.extension_information(x11rb::protocol::shm::X11_EXTENSION_NAME).ok().flatten().is_some()
                && self.conn.shm_query_version().ok().and_then(|c| c.reply().ok()).is_some();
            self.shm.set(Some(ok));
            if !ok {
                return None;
            }
        }
        let (w, h) = (r.w as usize, r.h as usize);
        let size = w * h * 4;
        if size == 0 {
            return None;
        }
        // SAFETY: plain SysV shared memory calls; every path below detaches and
        // the segment is marked for removal right after the server attached it.
        let id = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if id < 0 {
            return None;
        }
        let addr = unsafe { libc::shmat(id, std::ptr::null(), 0) };
        if addr as isize == -1 {
            unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) };
            return None;
        }
        let seg = self.conn.generate_id().ok();
        let attached = seg
            .is_some_and(|seg| self.conn.shm_attach(seg, id as u32, false).ok().and_then(|c| c.check().ok()).is_some());
        unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) };
        let detach = || unsafe {
            libc::shmdt(addr);
        };
        let Some(seg) = seg.filter(|_| attached) else {
            detach();
            crate::log::info!("shot", "MIT-SHM not usable here; screenshots use GetImage");
            self.shm.set(Some(false));
            return None;
        };
        let reply = self
            .conn
            .shm_get_image(d, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0, ImageFormat::Z_PIXMAP.into(), seg, 0)
            .map_err(|e| e.to_string())
            .and_then(|c| c.reply().map_err(|e| format!("ShmGetImage failed: {e}")));
        let _ = self.conn.shm_detach(seg);
        let out = reply.and_then(|rep| {
            if rep.depth != 24 && rep.depth != 32 || (rep.size as usize) < size {
                return Err(format!("unsupported screen format (depth {})", rep.depth));
            }
            // SAFETY: the segment is `size` bytes, attached at `addr`, and the
            // reply means the server finished writing it.
            let bytes = unsafe { std::slice::from_raw_parts(addr as *const u8, size) };
            let px = bytes.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes([b[0], b[1], b[2], 0])).collect();
            Ok(Image { w, h, px })
        });
        detach();
        Some(out)
    }

    fn grab_socket(&self, d: Drawable, r: Rect) -> Result<Image, String> {
        let img = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, d, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("GetImage failed: {e}"))?;
        let (w, h) = (r.w as usize, r.h as usize);
        if img.data.len() < w * h * 4 {
            return Err(format!("unsupported screen format (depth {})", img.depth));
        }
        let px =
            img.data.as_chunks::<4>().0.iter().take(w * h).map(|b| u32::from_le_bytes([b[0], b[1], b[2], 0])).collect();
        Ok(Image { w, h, px })
    }

    /// Saves and/or copies a finished capture. Encoding and writing happen on
    /// a worker thread; returns at once with where it will be saved (or
    /// "clipboard"). The `screenshot` hook fires once the file is written.
    fn deliver(&mut self, img: Image, opts: &Opts) -> Result<String, String> {
        let mut path = None;
        if opts.save {
            let p = match &opts.file {
                Some(f) => f.clone(),
                None => {
                    let dir = default_dir(self.cfg.screenshot.dir.as_deref());
                    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    unique(&dir, &file_name(&local_now()), &self.shots.pending)
                }
            };
            path = Some(p);
        }
        let what = path.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| "clipboard".into());
        self.shots.spawn(img, path, opts.clipboard);
        Ok(what)
    }

    /// Finishes background screenshots (called when [`Jobs::fd`] is readable).
    pub fn shots_finish(&mut self) {
        let mut buf = [0u8; 64];
        // SAFETY: draining our own non-blocking pipe.
        while unsafe { libc::read(self.shots.wake_rd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) } > 0 {}
        while let Ok(d) = self.shots.rx.try_recv() {
            if let Some(p) = &d.path {
                self.shots.pending.remove(p);
            }
            let png = match d.result {
                Ok(png) => png,
                Err(e) => {
                    self.report_error(format!("screenshot: {e}"));
                    continue;
                }
            };
            let path = d.path.map(|p| p.to_string_lossy().into_owned());
            if d.clipboard {
                self.clip_set(png);
            }
            let what = path.clone().unwrap_or_else(|| "clipboard".into());
            let msg = match (&path, d.clipboard) {
                (Some(p), true) => format!("Screenshot saved to {p} and copied"),
                (Some(p), false) => format!("Screenshot saved to {p}"),
                (None, _) => format!("Screenshot copied ({}×{})", d.w, d.h),
            };
            self.notice(msg);
            self.emit("screenshot", vec![Arg::Str(what), Arg::Int(d.w as i64), Arg::Int(d.h as i64)]);
        }
    }

    // ------------------------------------------------------------------
    // Region picker

    fn open_picker(&mut self, opts: Opts) -> Result<(), String> {
        let targets = self.pick_targets();
        let (sw, sh) = (self.screen_w as u16, self.screen_h as u16);
        let id = || self.conn.generate_id().map_err(|e| e.to_string());
        let (bright, dim, win, gc, cursor, font) = (id()?, id()?, id()?, id()?, id()?, id()?);
        let _ = self.conn.create_pixmap(self.depth, bright, self.root, sw, sh);
        let _ = self.conn.create_pixmap(self.depth, dim, self.root, sw, sh);
        let color = self.cfg.colors.accent_bg | 0xff00_0000;
        // IncludeInferiors: copying from the root takes every window's pixels,
        // like GetImage on the root does.
        let _ = self.conn.create_gc(
            gc,
            self.root,
            &CreateGCAux::new()
                .graphics_exposures(0)
                .foreground(color)
                .line_width(2)
                .subwindow_mode(SubwindowMode::INCLUDE_INFERIORS),
        );
        // freeze: root -> bright -> dim, then darken dim by half, all server-side
        let _ = self.conn.copy_area(self.root, bright, gc, 0, 0, 0, 0, sw, sh);
        let _ = self.conn.copy_area(bright, dim, gc, 0, 0, 0, 0, sw, sh);
        self.darken(dim, sw, sh);
        // crosshair cursor (glyph 34 of the core cursor font)
        let _ = self.conn.open_font(font, b"cursor");
        let _ = self.conn.create_glyph_cursor(cursor, font, font, 34, 35, 0, 0, 0, 0xffff, 0xffff, 0xffff);
        let _ = self.conn.close_font(font);
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixmap(dim)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS)
            .cursor(cursor);
        self.conn
            .create_window(self.depth, win, self.root, 0, 0, sw, sh, 0, WindowClass::INPUT_OUTPUT, self.visual, &aux)
            .map_err(|e| e.to_string())?;
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_NAME,
            AtomEnum::STRING,
            b"mlcde-screenshot",
        );
        let _ = self.conn.map_window(win);
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let cur = self.pointer();
        self.picker = Some(Picker {
            win,
            opts,
            bright,
            dim,
            gc,
            cursor,
            targets,
            start: None,
            cur,
            drawn: None,
            grab_until: Some(Instant::now() + GRAB_WAIT),
        });
        // The keyboard isn't grabbed (#32): the focused window, often a
        // fullscreen game that minimises when it loses focus, keeps it. Only the
        // picker's keys are taken, with passive grabs on the root.
        self.picker_grab_keys();
        // A key binding (or a game) may hold the pointer for a moment: if the
        // first try fails, the main loop retries every GRAB_RETRY without
        // blocking (see `picker_retry_grab`).
        self.picker_try_grab();
        self.draw_picker();
        Ok(())
    }

    /// Darkens a root-sized pixmap by half (RENDER, server-side). Without
    /// RENDER the picker just isn't dimmed.
    fn darken(&self, pix: Pixmap, w: u16, h: u16) {
        let Some(fmt) = self.thumbs.root_picture_format() else { return };
        let Ok(pic) = self.conn.generate_id() else { return };
        let _ = self.conn.render_create_picture(pic, pix, fmt, &Default::default());
        let half_black = render::Color { red: 0, green: 0, blue: 0, alpha: 0x8000 };
        let _ = self.conn.render_fill_rectangles(
            PictOp::OVER,
            pic,
            half_black,
            &[Rectangle { x: 0, y: 0, width: w, height: h }],
        );
        let _ = self.conn.render_free_picture(pic);
    }

    /// Escape, Return, KP_Enter and space, with any modifiers, while the
    /// picker is open. Grabbing with AnyModifier replaces the WM's own grabs on
    /// those keys (e.g. Mod+Return), so `close_picker` restores the bindings.
    fn picker_grab_keys(&self) {
        for sym in [0xff1b, 0xff0d, 0xff8d, 0x20] {
            for code in self.keymap.keycodes_for(sym) {
                let _ = self.conn.grab_key(true, self.root, ModMask::ANY, code, GrabMode::ASYNC, GrabMode::ASYNC);
            }
        }
    }

    /// One attempt at the picker's pointer grab.
    fn picker_try_grab(&mut self) -> bool {
        let Some(p) = self.picker.as_ref() else { return false };
        let (win, cursor) = (p.win, p.cursor);
        let pg = self.conn.grab_pointer(
            false,
            win,
            EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            NONE,
            cursor,
            CURRENT_TIME,
        );
        let ps = pg.ok().and_then(|c| c.reply().ok()).map(|r| r.status);
        if ps == Some(GrabStatus::SUCCESS) {
            if let Some(p) = self.picker.as_mut() {
                p.grab_until = None;
            }
            return true;
        }
        false
    }

    /// When the picker next wants a grab retry (for the main loop's timeout).
    pub fn picker_grab_deadline(&self) -> Option<Instant> {
        self.picker.as_ref()?.grab_until.map(|_| Instant::now() + GRAB_RETRY)
    }

    /// Called from the timers: retries the grabs, gives up after GRAB_WAIT.
    pub fn picker_retry_grab(&mut self) {
        let Some(until) = self.picker.as_ref().and_then(|p| p.grab_until) else { return };
        if self.picker_try_grab() {
            return;
        }
        if Instant::now() >= until {
            // e.g. a game confining the mouse: keep the picker, keyboard only
            if let Some(p) = self.picker.as_mut() {
                p.grab_until = None;
            }
            self.notice("screenshot: another program holds the mouse; Enter takes what's under it, Esc cancels");
        }
    }

    /// Visible managed windows and bars, topmost first, for click-to-pick.
    fn pick_targets(&self) -> Vec<(Option<Window>, Rect)> {
        let Ok(Ok(tree)) = self.conn.query_tree(self.root).map(|c| c.reply()) else { return vec![] };
        let bars: Vec<Window> = self.monitors.iter().map(|m| m.bar).collect();
        let wins: Vec<Window> =
            tree.children.into_iter().filter(|w| self.clients.contains_key(w) || bars.contains(w)).collect();
        let attrs: Vec<_> = wins.iter().map(|&w| self.conn.get_window_attributes(w).ok()).collect();
        let mut out = vec![];
        for (w, a) in wins.iter().zip(attrs) {
            if a.and_then(|c| c.reply().ok()).is_some_and(|a| a.map_state == MapState::VIEWABLE)
                && let Some(r) = self.window_rect(*w)
            {
                out.push((self.clients.contains_key(w).then_some(*w), r));
            }
        }
        out.reverse();
        out
    }

    fn picker_target(&self, x: i32, y: i32) -> Option<Rect> {
        let p = self.picker.as_ref()?;
        let root = Rect::new(0, 0, self.screen_w, self.screen_h);
        p.targets.iter().find(|t| t.1.contains(x, y)).and_then(|t| clamp(t.1, root))
    }

    /// The rectangle the picker would capture right now.
    fn picker_sel(&self) -> Option<Rect> {
        let p = self.picker.as_ref()?;
        match p.start {
            Some(s) if dragged(s, p.cur) => Some(span(s, p.cur)),
            _ => self.picker_target(p.cur.0, p.cur.1),
        }
    }

    pub fn draw_picker(&mut self) {
        let sel = self.picker_sel();
        let Some(p) = self.picker.as_ref() else { return };
        let (win, bright, gc) = (p.win, p.bright, p.gc);
        let label = sel.map(|r| format!("{} × {}", r.w, r.h));
        // label placement: above the selection, or inside it near the top edge
        let fh = self.font.height;
        let lab = label.as_ref().zip(sel).map(|(t, r)| {
            let w = self.font.text_width(t) + 20;
            let h = fh + 8;
            let y = if r.y - h - 4 >= 0 { r.y - h - 4 } else { r.y + 4 };
            let x = r.x.clamp(0, (self.screen_w - w).max(0));
            Rect::new(x, y, w, h)
        });
        let now = match (sel.map(|r| Rect::new(r.x - 2, r.y - 2, r.w + 4, r.h + 4)), lab) {
            (Some(a), Some(b)) => Some(union(a, b)),
            (a, b) => a.or(b),
        };
        let p = self.picker.as_mut().unwrap();
        let clear = match (p.drawn, now) {
            (Some(a), Some(b)) => Some(union(a, b)),
            (a, b) => a.or(b),
        };
        p.drawn = now;
        if let Some(c) = clear {
            let _ = self.conn.clear_area(false, win, c.x as i16, c.y as i16, c.w.max(0) as u16, c.h.max(0) as u16);
        }
        if let Some(r) = sel {
            let _ = self
                .conn
                .copy_area(bright, win, gc, r.x as i16, r.y as i16, r.x as i16, r.y as i16, r.w as u16, r.h as u16);
            let _ = self.conn.poly_rectangle(
                win,
                gc,
                &[Rectangle { x: r.x as i16 - 1, y: r.y as i16 - 1, width: r.w as u16 + 1, height: r.h as u16 + 1 }],
            );
        }
        if let (Some(t), Some(l)) = (label, lab) {
            let col = &self.cfg.colors;
            let mut cv = Canvas::new(l.w as usize, l.h as usize, col.accent_bg);
            cv.text(&mut self.font, 10, &t, col.accent_fg);
            cv.put_at(&self.conn, win, gc, self.depth, l.x, l.y);
        }
        let _ = self.conn.flush();
    }

    pub fn picker_motion(&mut self, x: i32, y: i32) {
        if let Some(p) = self.picker.as_mut() {
            p.cur = (x, y);
            self.draw_picker();
        }
    }

    pub fn picker_press(&mut self, x: i32, y: i32, button: u8) {
        let Some(p) = self.picker.as_mut() else { return };
        match button {
            1 => {
                p.start = Some((x, y));
                p.cur = (x, y);
                self.draw_picker();
            }
            3 => self.close_picker(),
            _ => {}
        }
    }

    pub fn picker_release(&mut self, x: i32, y: i32, button: u8) {
        if button != 1 || self.picker.as_ref().is_none_or(|p| p.start.is_none()) {
            return;
        }
        self.picker.as_mut().unwrap().cur = (x, y);
        let sel = self.picker_sel();
        match sel {
            Some(r) => self.finish_picker(r),
            None => {
                // a click on empty desktop: keep picking
                self.picker.as_mut().unwrap().start = None;
                self.draw_picker();
            }
        }
    }

    pub fn picker_key(&mut self, sym: u32) {
        match sym {
            0xff1b => self.close_picker(), // Escape
            0xff0d | 0xff8d | 0x20 => {
                // Return / KP_Enter / space: what's highlighted, else the monitor
                let r = self.picker_sel().or_else(|| {
                    let (x, y) = self.picker.as_ref()?.cur;
                    self.monitors.get(self.monitor_at(x, y)).map(|m| m.rect)
                });
                if let Some(r) = r {
                    self.finish_picker(r);
                }
            }
            _ => {}
        }
    }

    fn finish_picker(&mut self, r: Rect) {
        let root = Rect::new(0, 0, self.screen_w, self.screen_h);
        // a click on a window: that window's own contents, all of it (#33);
        // a selection inside a fullscreen client: read from the client (#31)
        let clicked = self.picker.as_ref().and_then(|p| {
            let dragged = p.start.is_some_and(|s| dragged(s, p.cur));
            if dragged {
                return None;
            }
            p.targets.iter().find(|t| t.1.contains(p.cur.0, p.cur.1)).and_then(|t| t.0)
        });
        let window = clicked.map(|w| (w, None)).or_else(|| {
            let r = clamp(r, root)?;
            self.fullscreen_covering(r).map(|(w, c)| (w, Some(c)))
        });
        if let Some((w, crop)) = window
            && let Some(opts) = self.picker.as_ref().map(|p| p.opts.clone())
        {
            self.close_picker();
            if let Err(e) = self.capture_window(w, crop, opts) {
                self.report_error(format!("screenshot: {e}"));
            }
            return;
        }
        // read back just the selection, from the frozen copy
        let img = match (self.picker.as_ref(), clamp(r, root)) {
            (Some(p), Some(r)) => {
                self.grab(p.bright, r).map_err(|e| self.report_error(format!("screenshot: {e}"))).ok()
            }
            _ => None,
        };
        let opts = self.picker.as_ref().map(|p| p.opts.clone());
        self.close_picker();
        let (Some(img), Some(opts)) = (img, opts) else { return };
        if let Err(e) = self.deliver(img, &opts) {
            self.report_error(format!("screenshot: {e}"));
        }
    }

    pub fn close_picker(&mut self) {
        let Some(p) = self.picker.take() else { return };
        let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        // drop the picker's key grabs and put the WM's bindings back
        let _ = self.conn.ungrab_key(0, self.root, ModMask::ANY);
        self.dirty_grabs = true;
        let _ = self.conn.destroy_window(p.win);
        let _ = self.conn.free_pixmap(p.bright);
        let _ = self.conn.free_pixmap(p.dim);
        let _ = self.conn.free_gc(p.gc);
        let _ = self.conn.free_cursor(p.cursor);
        let _ = self.conn.flush();
        let f = self.focused;
        self.focus(f);
    }

    // ------------------------------------------------------------------
    // Clipboard

    fn clip_set(&mut self, png: Vec<u8>) {
        self.clip.png = Some(std::rc::Rc::new(png));
        self.clip.incr.clear();
        let _ = self.conn.set_selection_owner(self.check_win, self.atoms.CLIPBOARD, CURRENT_TIME);
        let owner = self.conn.get_selection_owner(self.atoms.CLIPBOARD).ok().and_then(|c| c.reply().ok());
        if owner.is_none_or(|o| o.owner != self.check_win) {
            self.clip.png = None;
            self.report_error("screenshot: couldn't take the clipboard");
        }
    }

    pub fn on_selection_clear(&mut self, e: SelectionClearEvent) {
        if e.selection == self.atoms.CLIPBOARD && e.owner == self.check_win {
            self.clip = Clip::default();
        }
    }

    pub fn on_selection_request(&mut self, e: SelectionRequestEvent) {
        let a = &self.atoms;
        // Obsolete clients send property None: use the target as the property.
        let property = if e.property == NONE { e.target } else { e.property };
        let ok = match &self.clip.png {
            Some(png) if e.selection == a.CLIPBOARD => {
                if e.target == a.TARGETS {
                    let t = [a.TARGETS, a.TIMESTAMP, a.IMAGE_PNG];
                    let _ = self.conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &t);
                    true
                } else if e.target == a.IMAGE_PNG {
                    let png = png.clone();
                    self.clip_send(e.requestor, property, e.target, &png)
                } else {
                    false
                }
            }
            _ => false,
        };
        let ev = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if ok { property } else { NONE },
        };
        let _ = self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, ev);
        let _ = self.conn.flush();
    }

    /// Largest payload we write in one ChangeProperty.
    fn clip_chunk(&self) -> usize {
        (self.conn.maximum_request_bytes().saturating_sub(64)).clamp(4096, 1 << 20)
    }

    fn clip_send(&mut self, req: Window, property: Atom, target: Atom, png: &[u8]) -> bool {
        if png.len() <= self.clip_chunk() {
            let _ = self.conn.change_property8(PropMode::REPLACE, req, property, target, png);
            return true;
        }
        // INCR: announce the size, then send a chunk each time the requestor
        // deletes the property. Watching a managed client's properties is already
        // on; for other windows, ask for PropertyNotify.
        if !self.clients.contains_key(&req) {
            let _ = self.conn.change_window_attributes(
                req,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            );
        }
        let size = [png.len() as u32];
        let _ = self.conn.change_property32(PropMode::REPLACE, req, property, self.atoms.INCR, &size);
        self.clip.incr.insert(req, Incr { property, target, sent: 0, started: Instant::now() });
        true
    }

    /// Feeds INCR transfers. Returns true if the event belonged to one.
    pub fn clip_property(&mut self, e: &PropertyNotifyEvent) -> bool {
        if e.state != Property::DELETE {
            return self.clip.incr.contains_key(&e.window);
        }
        let Some(x) = self.clip.incr.get(&e.window) else { return false };
        if x.property != e.atom {
            return true;
        }
        let Some(png) = self.clip.png.clone() else {
            self.clip.incr.remove(&e.window);
            return true;
        };
        let (property, target, sent) = (x.property, x.target, x.sent);
        let n = self.clip_chunk().min(png.len() - sent);
        let _ = self.conn.change_property8(PropMode::REPLACE, e.window, property, target, &png[sent..sent + n]);
        if n == 0 {
            // the zero-length write that ends the transfer
            self.clip.incr.remove(&e.window);
            if !self.clients.contains_key(&e.window) {
                let _ = self.conn.change_window_attributes(
                    e.window,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                );
            }
        } else if let Some(x) = self.clip.incr.get_mut(&e.window) {
            x.sent += n;
        }
        let _ = self.conn.flush();
        true
    }

    /// Drops INCR transfers whose requestor stopped reading.
    pub fn clip_expire(&mut self) {
        self.clip.incr.retain(|_, x| x.started.elapsed().as_secs() < 30);
    }
}

fn dragged(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() > 3 || (a.1 - b.1).abs() > 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_normalises_corners() {
        assert_eq!(span((10, 20), (5, 4)), Rect::new(5, 4, 6, 17));
        assert_eq!(span((3, 3), (3, 3)), Rect::new(3, 3, 1, 1));
    }

    #[test]
    fn clamp_to_bounds() {
        let b = Rect::new(0, 0, 100, 50);
        assert_eq!(clamp(Rect::new(-10, -10, 30, 30), b), Some(Rect::new(0, 0, 20, 20)));
        assert_eq!(clamp(Rect::new(90, 40, 30, 30), b), Some(Rect::new(90, 40, 10, 10)));
        assert_eq!(clamp(Rect::new(200, 0, 10, 10), b), None);
    }

    #[test]
    fn png_roundtrip() {
        let img = Image { w: 3, h: 2, px: vec![0xff0000, 0x00ff00, 0x0000ff, 0x123456, 0, 0xffffff] };
        let data = encode_png(&img).unwrap();
        let mut r = png::Decoder::new(std::io::Cursor::new(data)).read_info().unwrap();
        let mut buf = vec![0; r.output_buffer_size().unwrap()];
        let info = r.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buf[..6], &[0xff, 0, 0, 0, 0xff, 0]);
        assert_eq!(&buf[9..12], &[0x12, 0x34, 0x56]);
    }

    #[test]
    fn names_and_paths() {
        let mut t: libc::tm = unsafe { std::mem::zeroed() };
        (t.tm_year, t.tm_mon, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec) = (126, 10, 28, 9, 5, 7);
        assert_eq!(file_name(&t), "Screenshot_2026-11-28_09-05-07.png");
        assert_eq!(expand("/x/y"), PathBuf::from("/x/y"));
        assert!(expand("~/Pics").ends_with("Pics"));
        assert_eq!(Mode::parse("region"), Some(Mode::Region));
        assert_eq!(Mode::parse("nope"), None);
    }
}
