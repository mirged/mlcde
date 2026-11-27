//! Screenshots: whole screen, one monitor, the focused window, or an
//! interactively picked region/window. Saved as PNG and/or put on the clipboard.
//!
//! The region picker freezes the screen: it grabs the root image once, shows it
//! dimmed in an override-redirect window, and copies the bright original into
//! the selection. All of that is server-side (two pixmaps + CopyArea), so
//! dragging costs no image uploads. The crop is taken from the frozen image, so
//! what you saw when you pressed the key is what you get.
//!
//! The clipboard is served by the WM itself (it outlives any helper process),
//! as `image/png`, with INCR transfers for images larger than one request.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use x11rb::connection::{Connection, RequestConnection as _};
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
}

/// An image in 0xRRGGBB pixels.
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

impl Image {
    /// The part of the image inside `r` (clamped to the image).
    pub fn crop(&self, r: Rect) -> Option<Image> {
        let r = clamp(r, Rect::new(0, 0, self.w as i32, self.h as i32))?;
        let mut px = Vec::with_capacity((r.w * r.h) as usize);
        for y in r.y..r.y + r.h {
            let row = y as usize * self.w;
            px.extend_from_slice(&self.px[row + r.x as usize..row + (r.x + r.w) as usize]);
        }
        Some(Image { w: r.w as usize, h: r.h as usize, px })
    }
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

/// A path in `dir` that doesn't exist yet.
fn unique(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() {
        return p;
    }
    let stem = name.trim_end_matches(".png");
    (2..).map(|i| dir.join(format!("{stem}-{i}.png"))).find(|p| !p.exists()).unwrap()
}

/// The interactive picker while it is open.
pub struct Picker {
    pub win: Window,
    opts: Opts,
    snap: Image,
    bright: Pixmap,
    dim: Pixmap,
    gc: Gcontext,
    cursor: Cursor,
    /// Window rectangles (root coordinates), topmost first.
    targets: Vec<Rect>,
    start: Option<(i32, i32)>,
    cur: (i32, i32),
    /// Everything drawn last frame, so it can be cleared back to the dim image.
    drawn: Option<Rect>,
}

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
                self.window_rect(w).ok_or("can't get the focused window's geometry")?
            }
        };
        let r = clamp(r, root).ok_or("nothing to capture: the area is off-screen")?;
        let img = self.grab_root(r)?;
        self.deliver(img, &opts).map(Some)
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
        let img = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, self.root, r.x as i16, r.y as i16, r.w as u16, r.h as u16, !0)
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

    /// Saves and/or copies a finished capture; returns where it was saved (or
    /// "clipboard").
    fn deliver(&mut self, img: Image, opts: &Opts) -> Result<String, String> {
        let png = encode_png(&img)?;
        let mut path = None;
        if opts.save {
            let p = match &opts.file {
                Some(f) => f.clone(),
                None => {
                    let dir = default_dir(self.cfg.screenshot.dir.as_deref());
                    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    unique(&dir, &file_name(&local_now()))
                }
            };
            std::fs::write(&p, &png).map_err(|e| format!("{}: {e}", p.display()))?;
            path = Some(p.to_string_lossy().into_owned());
        }
        if opts.clipboard {
            self.clip_set(png);
        }
        let what = path.clone().unwrap_or_else(|| "clipboard".into());
        let msg = match (&path, opts.clipboard) {
            (Some(p), true) => format!("Screenshot saved to {p} and copied"),
            (Some(p), false) => format!("Screenshot saved to {p}"),
            (None, _) => format!("Screenshot copied ({}×{})", img.w, img.h),
        };
        self.notice(msg);
        self.emit("screenshot", vec![Arg::Str(what.clone()), Arg::Int(img.w as i64), Arg::Int(img.h as i64)]);
        Ok(what)
    }

    // ------------------------------------------------------------------
    // Region picker

    fn open_picker(&mut self, opts: Opts) -> Result<(), String> {
        let root = Rect::new(0, 0, self.screen_w, self.screen_h);
        let snap = self.grab_root(root)?;
        let targets = self.pick_targets();
        let (sw, sh) = (self.screen_w as u16, self.screen_h as u16);
        let id = || self.conn.generate_id().map_err(|e| e.to_string());
        let (bright, dim, win, gc, cursor, font) = (id()?, id()?, id()?, id()?, id()?, id()?);
        let _ = self.conn.create_pixmap(self.depth, bright, self.root, sw, sh);
        let _ = self.conn.create_pixmap(self.depth, dim, self.root, sw, sh);
        let color = self.cfg.colors.accent_bg | 0xff00_0000;
        let _ = self.conn.create_gc(
            gc,
            self.root,
            &CreateGCAux::new().graphics_exposures(0).foreground(color).line_width(2),
        );
        let mut cv = Canvas { w: snap.w, h: snap.h, px: snap.px.clone() };
        cv.put(&self.conn, bright, gc, self.depth);
        for p in cv.px.iter_mut() {
            *p = (*p >> 1) & 0x7f7f7f;
        }
        cv.put(&self.conn, dim, gc, self.depth);
        drop(cv);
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
        // A key binding may still hold the keyboard for a moment: retry briefly.
        let mut grabbed = false;
        for _ in 0..100 {
            let k = self.conn.grab_keyboard(true, win, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC);
            let p = self.conn.grab_pointer(
                false,
                win,
                EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                NONE,
                cursor,
                CURRENT_TIME,
            );
            let ok = |r: Option<GrabStatus>| r == Some(GrabStatus::SUCCESS);
            let ks = k.ok().and_then(|c| c.reply().ok()).map(|r| r.status);
            let ps = p.ok().and_then(|c| c.reply().ok()).map(|r| r.status);
            if ok(ks) && ok(ps) {
                grabbed = true;
                break;
            }
            let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
            let _ = self.conn.ungrab_pointer(CURRENT_TIME);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let cur = self.pointer();
        self.picker = Some(Picker { win, opts, snap, bright, dim, gc, cursor, targets, start: None, cur, drawn: None });
        if !grabbed {
            self.close_picker();
            return Err("couldn't grab the keyboard and pointer".into());
        }
        self.draw_picker();
        Ok(())
    }

    /// Visible managed windows and bars, topmost first, for click-to-pick.
    fn pick_targets(&self) -> Vec<Rect> {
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
                out.push(r);
            }
        }
        out.reverse();
        out
    }

    fn picker_target(&self, x: i32, y: i32) -> Option<Rect> {
        let p = self.picker.as_ref()?;
        let root = Rect::new(0, 0, self.screen_w, self.screen_h);
        p.targets.iter().find(|r| r.contains(x, y)).and_then(|r| clamp(*r, root))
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
            let w = self.font.text_width(t) + 12;
            let h = fh + 6;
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
            cv.text(&mut self.font, 6, &t, col.accent_fg);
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
        let img = self.picker.as_ref().and_then(|p| p.snap.crop(r));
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
        let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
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
    fn crop_takes_rows() {
        let img = Image { w: 4, h: 3, px: (0..12).collect() };
        let c = img.crop(Rect::new(1, 1, 2, 2)).unwrap();
        assert_eq!((c.w, c.h, c.px), (2, 2, vec![5, 6, 9, 10]));
        assert!(img.crop(Rect::new(10, 10, 2, 2)).is_none());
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
