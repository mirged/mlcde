//! Wallpaper (issue #16): a solid colour or a PNG/JPEG image per monitor,
//! drawn into a root pixmap that is advertised in `_XROOTPMAP_ID` /
//! `ESETROOT_PMAP_ID` for compositors and pseudo-transparent terminals.
//!
//! The decoded image is not kept: it is drawn once into the pixmap (server
//! memory) and dropped, and drawn again only when the config, the file or the
//! monitor layout changes.

use std::sync::mpsc;
use std::time::SystemTime;

use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ConnectionExt, Pixmap, PropMode, Rectangle, Window,
};
use x11rb::wrapper::ConnectionExt as _;

use crate::draw::Canvas;
use crate::glass::Glass;
use crate::layout::Rect;
use crate::wm::Core;

/// Corner radius of the menu and the notifications.
pub const POPUP_RADIUS: i32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Scale to cover the monitor, cropping the overflow.
    #[default]
    Fill,
    /// Scale to fit inside the monitor, the rest in the colour.
    Fit,
    /// Scale to the monitor size, ignoring the aspect ratio.
    Stretch,
    /// Unscaled, centred.
    Center,
    /// Unscaled, repeated from the monitor's top-left corner.
    Tile,
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode, String> {
        Ok(match s {
            "fill" => Mode::Fill,
            "fit" => Mode::Fit,
            "stretch" => Mode::Stretch,
            "center" => Mode::Center,
            "tile" => Mode::Tile,
            o => return Err(format!("'{o}' (fill|fit|stretch|center|tile)")),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Fill => "fill",
            Mode::Fit => "fit",
            Mode::Stretch => "stretch",
            Mode::Center => "center",
            Mode::Tile => "tile",
        }
    }
}

/// 0xAARRGGBB pixels.
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// Reads a PNG or JPEG file.
pub fn load(path: &str) -> Result<Image, String> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let img = if data.starts_with(b"\x89PNG") {
        load_png(&data)
    } else if data.starts_with(&[0xff, 0xd8]) {
        load_jpeg(&data)
    } else {
        Err("not a PNG or JPEG file".into())
    };
    img.map_err(|e| format!("{path}: {e}"))
}

fn load_png(data: &[u8]) -> Result<Image, String> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("image too large")?];
    let info = r.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let ch = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        c => return Err(format!("unsupported PNG colour type {c:?}")),
    };
    Ok(pack(&buf, info.width as usize, info.height as usize, ch))
}

fn load_jpeg(data: &[u8]) -> Result<Image, String> {
    let mut dec = zune_jpeg::JpegDecoder::new(data);
    let buf = dec.decode().map_err(|e| format!("{e:?}"))?;
    let info = dec.info().ok_or("no image info")?;
    let ch = dec.get_output_colorspace().map_or(3, |c| c.num_components());
    if !matches!(ch, 1 | 3 | 4) {
        return Err(format!("unsupported JPEG colour space ({ch} channels)"));
    }
    Ok(pack(&buf, info.width as usize, info.height as usize, ch))
}

fn pack(buf: &[u8], w: usize, h: usize, ch: usize) -> Image {
    let px = buf
        .chunks_exact(ch)
        .take(w * h)
        .map(|p| {
            let (r, g, b, a) = match ch {
                4 => (p[0], p[1], p[2], p[3]),
                3 => (p[0], p[1], p[2], 255),
                2 => (p[0], p[0], p[0], p[1]),
                _ => (p[0], p[0], p[0], 255),
            };
            (a as u32) << 24 | (r as u32) << 16 | (g as u32) << 8 | b as u32
        })
        .collect();
    Image { w, h, px }
}

/// Resamples `img` to `dw`×`dh`: averaging when shrinking, bilinear when
/// growing (per axis).
pub fn resize(img: &Image, dw: usize, dh: usize) -> Image {
    if dw == 0 || dh == 0 || img.w == 0 || img.h == 0 {
        return Image { w: dw, h: dh, px: vec![0; dw * dh] };
    }
    if (dw, dh) == (img.w, img.h) {
        return Image { w: dw, h: dh, px: img.px.clone() };
    }
    // separable: rows first, then columns, in f32 RGBA
    let src: Vec<[f32; 4]> = img
        .px
        .iter()
        .map(|&p| [(p >> 16 & 0xff) as f32, (p >> 8 & 0xff) as f32, (p & 0xff) as f32, (p >> 24) as f32])
        .collect();
    let rows = resample_axis(&src, img.w, img.h, dw, true);
    let out = resample_axis(&rows, dw, img.h, dh, false);
    let px = out
        .iter()
        .map(|c| {
            let q = |v: f32| v.round().clamp(0.0, 255.0) as u32;
            q(c[3]) << 24 | q(c[0]) << 16 | q(c[1]) << 8 | q(c[2])
        })
        .collect();
    Image { w: dw, h: dh, px }
}

/// Resamples along x (`horizontal`) or y, from length `n` to `m`.
fn resample_axis(src: &[[f32; 4]], w: usize, h: usize, m: usize, horizontal: bool) -> Vec<[f32; 4]> {
    let n = if horizontal { w } else { h };
    let (ow, oh) = if horizontal { (m, h) } else { (w, m) };
    let at = |line: usize, i: usize| if horizontal { src[line * w + i] } else { src[i * w + line] };
    let lines = if horizontal { h } else { w };
    let mut out = vec![[0.0; 4]; ow * oh];
    let scale = n as f32 / m as f32;
    for line in 0..lines {
        for j in 0..m {
            let mut acc = [0.0f32; 4];
            if scale > 1.0 {
                // box: the source span [j*scale, (j+1)*scale)
                let (a, b) = (j as f32 * scale, (j + 1) as f32 * scale);
                let mut total = 0.0;
                let mut i = a.floor() as usize;
                while (i as f32) < b && i < n {
                    let wgt = ((i + 1) as f32).min(b) - (i as f32).max(a);
                    let p = at(line, i);
                    for k in 0..4 {
                        acc[k] += p[k] * wgt;
                    }
                    total += wgt;
                    i += 1;
                }
                acc.iter_mut().for_each(|v| *v /= total.max(1e-6));
            } else {
                let x = ((j as f32 + 0.5) * scale - 0.5).clamp(0.0, (n - 1) as f32);
                let (i0, t) = (x.floor() as usize, x.fract());
                let i1 = (i0 + 1).min(n - 1);
                let (p0, p1) = (at(line, i0), at(line, i1));
                for k in 0..4 {
                    acc[k] = p0[k] * (1.0 - t) + p1[k] * t;
                }
            }
            let o = if horizontal { line * ow + j } else { j * ow + line };
            out[o] = acc;
        }
    }
    out
}

/// Draws `img` into `area` of the canvas, per `mode`, over what's there.
pub fn draw(canvas: &mut Canvas, img: &Image, mode: Mode, area: Rect) {
    let (aw, ah) = (area.w.max(0) as usize, area.h.max(0) as usize);
    if aw == 0 || ah == 0 || img.w == 0 || img.h == 0 {
        return;
    }
    let (iw, ih) = (img.w as f64, img.h as f64);
    let (sw, sh) = match mode {
        Mode::Fill | Mode::Fit => {
            let k = if mode == Mode::Fill {
                (aw as f64 / iw).max(ah as f64 / ih)
            } else {
                (aw as f64 / iw).min(ah as f64 / ih)
            };
            (((iw * k).round() as usize).max(1), ((ih * k).round() as usize).max(1))
        }
        Mode::Stretch => (aw, ah),
        Mode::Center | Mode::Tile => (img.w, img.h),
    };
    let scaled;
    let src = if (sw, sh) == (img.w, img.h) {
        img
    } else {
        scaled = resize(img, sw, sh);
        &scaled
    };
    // top-left of the image in the area (negative: cropped)
    let (ox, oy) = if mode == Mode::Tile { (0, 0) } else { ((aw as i64 - sw as i64) / 2, (ah as i64 - sh as i64) / 2) };
    for y in 0..ah {
        let cy = area.y as i64 + y as i64;
        if cy < 0 || cy >= canvas.h as i64 {
            continue;
        }
        let sy = y as i64 - oy;
        let sy = if mode == Mode::Tile { sy.rem_euclid(sh as i64) } else { sy };
        if sy < 0 || sy >= sh as i64 {
            continue;
        }
        for x in 0..aw {
            let cx = area.x as i64 + x as i64;
            if cx < 0 || cx >= canvas.w as i64 {
                continue;
            }
            let sx = x as i64 - ox;
            let sx = if mode == Mode::Tile { sx.rem_euclid(sw as i64) } else { sx };
            if sx < 0 || sx >= sw as i64 {
                continue;
            }
            let p = src.px[sy as usize * sw + sx as usize];
            let a = p >> 24;
            let i = cy as usize * canvas.w + cx as usize;
            canvas.px[i] = if a == 255 { p & 0xff_ffff } else { crate::draw::blend(canvas.px[i], p & 0xff_ffff, a) };
        }
    }
}

/// What the wallpaper pixmap shows, to skip redrawing it.
#[derive(Clone, PartialEq)]
pub struct Key {
    color: u32,
    path: Option<(String, Option<SystemTime>)>,
    mode: Mode,
    screen: (i32, i32),
    monitors: Vec<Rect>,
}

type Done = (Key, Result<(Canvas, Glass), String>);

pub struct State {
    pixmap: Pixmap,
    /// The pixmap on the root window: ours, or another tool's (feh).
    pub shown: Pixmap,
    /// What was there when the wallpaper was last configured.
    before: Pixmap,
    /// What the root shows now.
    applied: Option<Key>,
    /// What a worker thread is drawing.
    pending: Option<Key>,
    tx: mpsc::Sender<Done>,
    rx: mpsc::Receiver<Done>,
}

impl Default for State {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        State { pixmap: NONE, shown: NONE, before: NONE, applied: None, pending: None, tx, rx }
    }
}

pub fn expand_home(p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME").unwrap_or_default()),
        None => p.to_string(),
    }
}

/// Decodes and draws the wallpaper: run on a worker thread, as a large
/// photo takes a while (about 0.25 s for 6 MP).
fn render(path: &str, mode: Mode, color: u32, w: usize, h: usize, monitors: &[Rect]) -> Result<Canvas, String> {
    if let Some(p) = crate::scenery::preset(path) {
        let mut canvas = Canvas::new(w, h, color);
        crate::scenery::paint(p?, &mut canvas, monitors);
        return Ok(canvas);
    }
    let img = load(path)?;
    let mut canvas = Canvas::new(w, h, color);
    for &m in monitors {
        draw(&mut canvas, &img, mode, m);
    }
    Ok(canvas)
}

impl Core {
    /// Sets the root window's background from the `wallpaper` config (the
    /// image is drawn in the background, see [`Core::wallpaper_finish`]); does
    /// nothing if it already shows, or is about to show, the same thing.
    pub fn apply_wallpaper(&mut self) {
        let wp = self.cfg.wallpaper.clone();
        let color = wp.color.or(self.cfg.background);
        if color.is_none() && wp.path.is_none() {
            // neither: leave the root alone (feh & co.)
            self.wallpaper.pending = None;
            self.wallpaper.applied = None;
            let now = self.root_pixmap();
            self.adopt_wallpaper(now);
            return;
        }
        let color = color.unwrap_or(0);
        let path = wp.path.as_deref().map(expand_home);
        let key = Key {
            color,
            path: path.as_ref().map(|p| (p.clone(), std::fs::metadata(p).and_then(|m| m.modified()).ok())),
            mode: wp.mode,
            screen: (self.screen_w, self.screen_h),
            monitors: self.monitors.iter().map(|m| m.rect).collect(),
        };
        if self.wallpaper.applied.as_ref() == Some(&key) && self.wallpaper.pending.is_none()
            || self.wallpaper.pending.as_ref() == Some(&key)
        {
            return;
        }
        let Some(path) = path else {
            self.wallpaper.pending = None;
            self.set_root_color(color);
            self.wallpaper.applied = Some(key);
            return;
        };
        self.wallpaper.pending = Some(key.clone());
        let (w, h) = (self.screen_w.max(1) as usize, self.screen_h.max(1) as usize);
        let tx = self.wallpaper.tx.clone();
        let wake = self.shots.waker();
        let run = move || {
            let t0 = std::time::Instant::now();
            let r = render(&path, key.mode, key.color, w, h, &key.monitors).map(|c| {
                let g = Glass::new(&c.px, c.w, c.h);
                (c, g)
            });
            crate::log::debug!("wallpaper", "drew {path:?} in {:.0} ms", t0.elapsed().as_secs_f64() * 1e3);
            let _ = tx.send((key, r));
            // SAFETY: one byte to the main loop's own wake-up pipe.
            unsafe { libc::write(wake, [1u8].as_ptr() as *const libc::c_void, 1) };
        };
        if let Err(e) = std::thread::Builder::new().name("mlcde-wallpaper".into()).spawn(run) {
            self.wallpaper.pending = None;
            self.report_error(format!("wallpaper: {e}"));
        }
    }

    /// Puts a finished wallpaper on the root window (called when the main
    /// loop's wake-up pipe is readable).
    pub fn wallpaper_finish(&mut self) {
        while let Ok((key, r)) = self.wallpaper.rx.try_recv() {
            if self.wallpaper.pending.as_ref() != Some(&key) {
                continue; // superseded
            }
            self.wallpaper.pending = None;
            // The config or ~/.xinitrc ran feh or the like while a built-in
            // wallpaper was being drawn: that one was meant.
            let now = self.root_pixmap();
            let built_in = key.path.as_ref().is_some_and(|p| crate::scenery::preset(&p.0).is_some());
            if built_in && now != NONE && now != self.wallpaper.pixmap && now != self.wallpaper.before {
                crate::log::info!("wallpaper", "another program set one meanwhile: kept");
                self.wallpaper.applied = Some(key);
                self.adopt_wallpaper(now);
                continue;
            }
            let (canvas, glass) = match r {
                Ok(x) => x,
                Err(e) => {
                    self.report_error(format!("wallpaper: {e}"));
                    self.set_root_color(key.color);
                    self.wallpaper.applied = Some(key);
                    continue;
                }
            };
            let Ok(pm) = self.conn.generate_id() else { continue };
            if self.conn.create_pixmap(self.depth, pm, self.root, canvas.w as u16, canvas.h as u16).is_err() {
                continue;
            }
            canvas.put(&self.conn, pm, self.gc, self.depth);
            drop(canvas);
            let a = &self.atoms;
            let _ =
                self.conn.change_window_attributes(self.root, &ChangeWindowAttributesAux::new().background_pixmap(pm));
            let _ = self.conn.clear_area(false, self.root, 0, 0, 0, 0);
            let _ = self.conn.change_property32(PropMode::REPLACE, self.root, a._XROOTPMAP_ID, AtomEnum::PIXMAP, &[pm]);
            let _ =
                self.conn.change_property32(PropMode::REPLACE, self.root, a.ESETROOT_PMAP_ID, AtomEnum::PIXMAP, &[pm]);
            self.free_wallpaper_pixmap();
            self.wallpaper.pixmap = pm;
            self.wallpaper.shown = pm;
            self.set_glass(glass);
            crate::log::info!("wallpaper", "set {} ({})", key.path.as_ref().map_or("", |p| &p.0), key.mode.name());
            self.wallpaper.applied = Some(key);
            // the screen-sized buffers are done with: don't sit on their memory
            let _ = self.conn.flush();
            crate::draw::trim_heap();
        }
    }

    fn set_root_color(&mut self, color: u32) {
        let a = &self.atoms;
        let _ =
            self.conn.change_window_attributes(self.root, &ChangeWindowAttributesAux::new().background_pixel(color));
        let _ = self.conn.clear_area(false, self.root, 0, 0, 0, 0);
        let _ = self.conn.delete_property(self.root, a._XROOTPMAP_ID);
        let _ = self.conn.delete_property(self.root, a.ESETROOT_PMAP_ID);
        self.free_wallpaper_pixmap();
        self.wallpaper.shown = NONE;
        self.set_glass(Glass::solid(color));
    }

    /// The wallpaper is being configured: what is on the root now may be
    /// replaced, what another program puts there later may not.
    pub fn wallpaper_configured(&mut self) {
        self.wallpaper.before = self.root_pixmap();
    }

    /// The pixmap advertised as the wallpaper.
    fn root_pixmap(&self) -> Pixmap {
        self.conn
            .get_property(false, self.root, self.atoms._XROOTPMAP_ID, AtomEnum::PIXMAP, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().and_then(|mut v| v.next()))
            .unwrap_or(NONE)
    }

    /// `_XROOTPMAP_ID` changed: if another program set a wallpaper, the glass
    /// shows that one.
    pub fn wallpaper_changed(&mut self) {
        let now = self.root_pixmap();
        if now != self.wallpaper.shown {
            self.adopt_wallpaper(now);
        }
    }

    fn adopt_wallpaper(&mut self, pm: Pixmap) {
        self.wallpaper.shown = pm;
        let geom = (pm != NONE).then(|| self.conn.get_geometry(pm).ok()?.reply().ok()).flatten();
        let glass = geom.and_then(|g| {
            let px = self.wallpaper_pixels(Rect::new(0, 0, g.width as i32, g.height as i32))?;
            Some(Glass::new(&px, g.width as usize, g.height as usize))
        });
        self.set_glass(glass.unwrap_or_else(|| Glass::solid(self.cfg.colors.bar_bg)));
    }

    /// New glass: everything drawn with it is drawn again.
    fn set_glass(&mut self, glass: Glass) {
        self.glass = glass;
        self.redraw_surfaces();
    }

    /// Draws mlcde's own surfaces again (new wallpaper, colours or glass).
    pub fn redraw_surfaces(&mut self) {
        self.bar_back.clear();
        self.dirty_bar = true;
        self.notes.dirty = true;
        self.zoom_new_backdrop();
        if self.menu.is_some() {
            self.draw_menu();
        }
    }

    /// The wallpaper pixels at `r` of the screen, if there is a wallpaper image.
    pub fn wallpaper_pixels(&self, r: Rect) -> Option<Vec<u32>> {
        if self.wallpaper.shown == NONE {
            return None;
        }
        crate::draw::read_pixels(&self.conn, self.wallpaper.shown, r)
    }

    /// Glass in one of the interface colours, with corners of `radius`.
    pub fn pane(&self, tint: u32, radius: i32) -> crate::glass::Pane {
        crate::glass::Pane { tint, opacity: self.cfg.glass, radius }
    }

    /// Names one of our popups for the compositor, which rounds it and gives
    /// it a shadow. Before it is mapped.
    pub fn mark_popup(&self, win: Window) {
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            win,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"mlcde-popup\0mlcde-popup\0",
        );
    }

    /// Cuts the corners off a popup when no compositor rounds them.
    pub fn round_popup(&self, win: Window, w: i32, h: i32) {
        if self.comp.active.is_some() {
            let _ = self.conn.shape_mask(shape::SO::SET, shape::SK::BOUNDING, win, 0, 0, NONE);
            return;
        }
        let r = POPUP_RADIUS;
        let mut rects = vec![Rectangle { x: 0, y: r as i16, width: w as u16, height: (h - 2 * r).max(0) as u16 }];
        for y in 0..r {
            let dy = r as f32 - y as f32 - 0.5;
            let dx = (r as f32 - ((r * r) as f32 - dy * dy).max(0.0).sqrt()).round() as i32;
            for yy in [y, h - 1 - y] {
                rects.push(Rectangle { x: dx as i16, y: yy as i16, width: (w - 2 * dx).max(1) as u16, height: 1 });
            }
        }
        let _ =
            self.conn.shape_rectangles(shape::SO::SET, shape::SK::BOUNDING, ClipOrdering::UNSORTED, win, 0, 0, &rects);
    }

    fn free_wallpaper_pixmap(&mut self) {
        if self.wallpaper.pixmap != NONE {
            let _ = self.conn.free_pixmap(self.wallpaper.pixmap);
            self.wallpaper.pixmap = NONE;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, p: u32) -> Image {
        Image { w, h, px: vec![p; w * h] }
    }

    #[test]
    fn resize_keeps_flat_colour_and_averages() {
        let r = resize(&solid(40, 30, 0xff336699), 7, 5);
        assert!(r.px.iter().all(|&p| p == 0xff336699));
        let r = resize(&solid(3, 2, 0xff102030), 50, 41);
        assert!(r.px.iter().all(|&p| p == 0xff102030));
        // black/white columns shrink to grey
        let mut img = solid(4, 1, 0xff000000);
        img.px[1] = 0xffffffff;
        img.px[3] = 0xffffffff;
        let r = resize(&img, 2, 1);
        assert!(r.px.iter().all(|&p| (p & 0xff) > 120 && (p & 0xff) < 135), "{:x?}", r.px);
    }

    #[test]
    fn modes_place_the_image() {
        let img = solid(10, 5, 0xffff0000);
        let area = Rect::new(0, 0, 40, 40);
        let red = |c: &Canvas| c.px.iter().filter(|&&p| p == 0xff0000).count();
        let mut c = Canvas::new(40, 40, 0);
        draw(&mut c, &img, Mode::Fill, area);
        assert_eq!(red(&c), 1600);
        let mut c = Canvas::new(40, 40, 0);
        draw(&mut c, &img, Mode::Fit, area);
        assert_eq!(red(&c), 40 * 20);
        assert_eq!(c.px[0], 0); // letterbox
        let mut c = Canvas::new(40, 40, 0);
        draw(&mut c, &img, Mode::Center, area);
        assert_eq!(red(&c), 50);
        assert_eq!(c.px[20 * 40 + 20], 0xff0000);
        let mut c = Canvas::new(40, 40, 0);
        draw(&mut c, &img, Mode::Tile, area);
        assert_eq!(red(&c), 1600);
        // a second monitor's area is offset
        let mut c = Canvas::new(80, 40, 0);
        draw(&mut c, &img, Mode::Center, Rect::new(40, 0, 40, 40));
        assert_eq!(c.px[20 * 80 + 60], 0xff0000);
        assert_eq!(c.px[20 * 80 + 20], 0);
    }

    #[test]
    fn decodes_png_and_jpeg() {
        let dir = std::env::temp_dir().join(format!("mlcde-wp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.png");
        let f = std::fs::File::create(&p).unwrap();
        let mut e = png::Encoder::new(f, 3, 2);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(&[255, 0, 0].repeat(6)).unwrap();
        let img = load(p.to_str().unwrap()).unwrap();
        assert_eq!((img.w, img.h, img.px[5]), (3, 2, 0xffff0000));
        // a 2x2 red JPEG
        let jpg = dir.join("a.jpg");
        std::fs::write(&jpg, TINY_JPEG).unwrap();
        let img = load(jpg.to_str().unwrap()).unwrap();
        assert_eq!((img.w, img.h), (2, 2));
        let r = img.px[0] >> 16 & 0xff;
        assert!(r > 180 && img.px[0] & 0xff < 40, "{:x}", img.px[0]);
        assert!(load(dir.to_str().unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    const TINY_JPEG: &[u8] = include_bytes!("../tests/fixtures/red2x2.jpg");
}
