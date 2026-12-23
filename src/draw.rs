//! Minimal software rendering: anti-aliased, shaped text into a pixel
//! buffer, which is then uploaded with PutImage. No cairo/xft/pango needed.
//!
//! Text goes through bidi reordering (unicode-bidi), font fallback per
//! grapheme cluster (unicode-segmentation, fontconfig for characters no
//! configured font has), shaping (rustybuzz: kerning, ligatures, combining
//! marks, Arabic joining...) and rasterisation (ab_glyph), with colour
//! bitmap glyphs (emoji) from PNG strikes (issue #14).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ab_glyph::{Font as _, FontVec, GlyphId, PxScale, ScaleFont, point};
use unicode_segmentation::UnicodeSegmentation;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, Gcontext, ImageFormat, Window};

/// Fonts found through fontconfig for characters no configured font covers.
const MAX_FACES: usize = 12;
/// The caches are cleared when they grow past these sizes.
const GLYPH_CACHE_MAX: usize = 4096;
const SHAPE_CACHE_MAX: usize = 512;

pub struct Font {
    faces: Vec<FontVec>,
    scales: Vec<PxScale>,
    /// Font files loaded, so a fallback isn't loaded twice.
    paths: Vec<String>,
    /// Em size in pixels.
    size: f32,
    pub ascent: i32,
    pub height: i32,
    glyphs: HashMap<(usize, u16), Rc<Glyph>>,
    shaped: HashMap<String, Rc<Shaped>>,
    /// Characters fontconfig was already asked about.
    asked: HashSet<char>,
    /// The colour emoji font, once looked for (None inside: there is none).
    emoji: Option<Option<usize>>,
}

struct Glyph {
    xmin: i32,
    /// Offset of the bitmap's top row from the baseline (negative = above).
    top: i32,
    w: usize,
    h: usize,
    bitmap: Bitmap,
}

enum Bitmap {
    /// Coverage, drawn in the text colour.
    Mask(Vec<u8>),
    /// 0xAARRGGBB (emoji).
    Color(Vec<u32>),
}

/// A glyph placed on the line: pen offset from the start, in pixels.
#[derive(Clone, Copy)]
struct Placed {
    face: usize,
    id: u16,
    x: f32,
    /// Downwards.
    y: f32,
}

struct Shaped {
    glyphs: Vec<Placed>,
    width: f32,
}

fn resolve_font_path(name: &str) -> Option<String> {
    if name.contains('/') {
        return std::path::Path::new(name).exists().then(|| name.to_string());
    }
    let out = std::process::Command::new("fc-match").args(["-f", "%{file}", name]).output().ok()?;
    let path = String::from_utf8(out.stdout).ok()?;
    (!path.is_empty()).then_some(path)
}

/// `size` is the em size in pixels; ab_glyph scales by line height instead.
fn scale_for(f: &FontVec, size: f32) -> PxScale {
    let upem = f.units_per_em().unwrap_or(1000.0);
    PxScale::from(size * f.height_unscaled() / upem)
}

/// Characters that don't need a glyph of their own for a font to be usable
/// for a cluster (joiners, variation selectors).
/// Clusters to draw with a colour emoji font when there is one, rather than
/// a text font's monochrome glyph.
fn is_emoji(cluster: &str) -> bool {
    cluster.chars().any(|c| matches!(c, '\u{FE0F}' | '\u{1F000}'..='\u{1FAFF}' | '\u{E0020}'..='\u{E007F}'))
}

fn ignorable(c: char) -> bool {
    matches!(c, '\u{200C}' | '\u{200D}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

impl Font {
    pub fn load(names: &[String], size: f32) -> Result<Font, String> {
        let mut font = Font {
            faces: vec![],
            scales: vec![],
            paths: vec![],
            size,
            ascent: 0,
            height: 0,
            glyphs: HashMap::new(),
            shaped: HashMap::new(),
            asked: HashSet::new(),
            emoji: None,
        };
        let mut tried = vec![];
        let fallbacks = ["sans".to_string(), "monospace".to_string()];
        for name in names.iter().chain(if names.is_empty() { fallbacks.iter() } else { [].iter() }) {
            let Some(path) = resolve_font_path(name) else {
                tried.push(format!("{name}: not found"));
                continue;
            };
            if let Err(e) = font.add_face(&path) {
                tried.push(format!("{path}: {e}"));
            }
        }
        if font.faces.is_empty() {
            return Err(format!("no usable font ({})", tried.join("; ")));
        }
        let primary = font.faces[0].as_scaled(font.scales[0]);
        let (ascent, descent) = (primary.ascent(), primary.descent());
        font.ascent = ascent.ceil() as i32;
        font.height = (ascent - descent).ceil() as i32;
        Ok(font)
    }

    fn add_face(&mut self, path: &str) -> Result<usize, String> {
        if let Some(i) = self.paths.iter().position(|p| p == path) {
            return Ok(i);
        }
        let f = std::fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| FontVec::try_from_vec(b).map_err(|e| e.to_string()))?;
        self.scales.push(scale_for(&f, self.size));
        self.faces.push(f);
        self.paths.push(path.to_string());
        Ok(self.faces.len() - 1)
    }

    fn covers(&self, fi: usize, cluster: &str) -> bool {
        cluster.chars().filter(|&c| !ignorable(c)).all(|c| self.faces[fi].glyph_id(c).0 != 0)
    }

    /// The face to draw a grapheme cluster with: the first that has all its
    /// characters, else one fontconfig suggests for it, else the first face
    /// that has its base character, else the primary face.
    fn face_for(&mut self, cluster: &str) -> usize {
        if is_emoji(cluster)
            && let Some(fi) = self.emoji_face()
            && self.covers(fi, cluster)
        {
            return fi;
        }
        if let Some(fi) = (0..self.faces.len()).find(|&fi| self.covers(fi, cluster)) {
            return fi;
        }
        let Some(base) = cluster.chars().find(|&c| !ignorable(c) && !c.is_control()) else { return 0 };
        if self.faces.len() < MAX_FACES && self.asked.insert(base) {
            let pattern = format!(":charset={:x}", base as u32);
            if let Some(path) = resolve_font_path(&pattern)
                && let Ok(fi) = self.add_face(&path)
                && self.covers(fi, cluster)
            {
                crate::log::debug!("draw", "font fallback for U+{:04X}: {path}", base as u32);
                return fi;
            }
        }
        (0..self.faces.len()).find(|&fi| self.faces[fi].glyph_id(base).0 != 0).unwrap_or(0)
    }

    fn emoji_face(&mut self) -> Option<usize> {
        if self.emoji.is_none() {
            let found = resolve_font_path("emoji:color=true")
                .and_then(|p| self.add_face(&p).ok())
                .filter(|&fi| self.faces[fi].glyph_id('😀').0 != 0);
            self.emoji = Some(found);
        }
        self.emoji.flatten()
    }

    fn shape(&mut self, text: &str) -> Rc<Shaped> {
        if let Some(s) = self.shaped.get(text) {
            return s.clone();
        }
        let mut glyphs = vec![];
        let mut pen = 0.0;
        if !text.is_empty() {
            let bidi = unicode_bidi::BidiInfo::new(text, None);
            for para in &bidi.paragraphs {
                let (levels, runs) = bidi.visual_runs(para, para.range.clone());
                for run in runs {
                    let rtl = levels[run.start].is_rtl();
                    let sub = &text[run.clone()];
                    // consecutive clusters drawn with the same face are shaped together
                    let mut segs: Vec<(usize, std::ops::Range<usize>)> = vec![];
                    for (off, g) in sub.grapheme_indices(true) {
                        if g.chars().all(|c| c == '\n' || c == '\r') {
                            continue;
                        }
                        let fi = self.face_for(g);
                        match segs.last_mut() {
                            Some((f, r)) if *f == fi && r.end == off => r.end = off + g.len(),
                            _ => segs.push((fi, off..off + g.len())),
                        }
                    }
                    if rtl {
                        segs.reverse();
                    }
                    for (fi, r) in segs {
                        pen = self.shape_segment(fi, &sub[r], rtl, pen, &mut glyphs);
                    }
                }
            }
        }
        let s = Rc::new(Shaped { glyphs, width: pen });
        if self.shaped.len() >= SHAPE_CACHE_MAX {
            self.shaped.clear();
        }
        self.shaped.insert(text.to_string(), s.clone());
        s
    }

    fn shape_segment(&self, fi: usize, s: &str, rtl: bool, mut pen: f32, out: &mut Vec<Placed>) -> f32 {
        let font = &self.faces[fi];
        #[cfg(feature = "shaping")]
        if let Some(face) = rustybuzz::Face::from_slice(font.font_data(), 0) {
            return self.shape_with(&face, fi, s, rtl, pen, out);
        }
        // Not shaping: one glyph per character, in visual order.
        let sf = font.as_scaled(self.scales[fi]);
        let chars: Vec<char> = if rtl { s.chars().rev().collect() } else { s.chars().collect() };
        for c in chars {
            let id = font.glyph_id(c);
            out.push(Placed { face: fi, id: id.0, x: pen, y: 0.0 });
            pen += sf.h_advance(id);
        }
        pen
    }

    #[cfg(feature = "shaping")]
    fn shape_with(
        &self,
        face: &rustybuzz::Face,
        fi: usize,
        s: &str,
        rtl: bool,
        mut pen: f32,
        out: &mut Vec<Placed>,
    ) -> f32 {
        let sf = self.faces[fi].as_scaled(self.scales[fi]);
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(s);
        buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
        buf.guess_segment_properties();
        let gb = rustybuzz::shape(face, &[], buf);
        let (hx, vy) = (sf.h_scale_factor(), sf.v_scale_factor());
        for (info, pos) in gb.glyph_infos().iter().zip(gb.glyph_positions()) {
            out.push(Placed {
                face: fi,
                id: info.glyph_id as u16,
                x: pen + pos.x_offset as f32 * hx,
                y: -(pos.y_offset as f32) * vy,
            });
            pen += pos.x_advance as f32 * hx;
        }
        pen
    }

    fn glyph(&mut self, face: usize, id: u16) -> Rc<Glyph> {
        if let Some(g) = self.glyphs.get(&(face, id)) {
            return g.clone();
        }
        let g = Rc::new(self.rasterize(face, GlyphId(id)));
        if self.glyphs.len() >= GLYPH_CACHE_MAX {
            self.glyphs.clear();
        }
        self.glyphs.insert((face, id), g.clone());
        g
    }

    fn rasterize(&self, fi: usize, id: GlyphId) -> Glyph {
        let font = &self.faces[fi];
        let glyph = id.with_scale_and_position(self.scales[fi], point(0.0, 0.0));
        if let Some(og) = font.outline_glyph(glyph) {
            let b = og.px_bounds();
            let (w, h) = (b.width() as usize, b.height() as usize);
            let mut bitmap = vec![0u8; w * h];
            og.draw(|x, y, cov| {
                let i = y as usize * w + x as usize;
                if i < bitmap.len() {
                    bitmap[i] = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                }
            });
            return Glyph { xmin: b.min.x as i32, top: b.min.y as i32, w, h, bitmap: Bitmap::Mask(bitmap) };
        }
        self.color_glyph(fi, id).unwrap_or(Glyph { xmin: 0, top: 0, w: 0, h: 0, bitmap: Bitmap::Mask(vec![]) })
    }

    /// A bitmap glyph (CBDT/sbix PNG strike, e.g. Noto Color Emoji), scaled
    /// to the em size and centred on the line.
    fn color_glyph(&self, fi: usize, id: GlyphId) -> Option<Glyph> {
        let img = self.faces[fi].glyph_raster_image2(id, self.size.round().max(1.0) as u16)?;
        if !matches!(img.format, ab_glyph::GlyphImageFormat::Png) {
            return None;
        }
        let mut dec = png::Decoder::new(std::io::Cursor::new(img.data));
        dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let mut r = dec.read_info().ok()?;
        let mut buf = vec![0; r.output_buffer_size()?];
        let info = r.next_frame(&mut buf).ok()?;
        let (sw, sh) = (info.width as usize, info.height as usize);
        let ch = match info.color_type {
            png::ColorType::Rgba => 4,
            png::ColorType::Rgb => 3,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Grayscale => 1,
            _ => return None,
        };
        let k = self.size / img.pixels_per_em.max(1) as f32;
        let (w, h) = (((sw as f32 * k).round() as usize).max(1), ((sh as f32 * k).round() as usize).max(1));
        // box filter: average the source pixels each target pixel covers
        let mut px = vec![0u32; w * h];
        for y in 0..h {
            let (y0, y1) = (y * sh / h, ((y + 1) * sh / h).max(y * sh / h + 1).min(sh));
            for x in 0..w {
                let (x0, x1) = (x * sw / w, ((x + 1) * sw / w).max(x * sw / w + 1).min(sw));
                let mut acc = [0u32; 4];
                for sy in y0..y1 {
                    for sx in x0..x1 {
                        let p = &buf[(sy * sw + sx) * ch..(sy * sw + sx) * ch + ch];
                        let (r, g, b, a) = match ch {
                            4 => (p[0], p[1], p[2], p[3]),
                            3 => (p[0], p[1], p[2], 255),
                            2 => (p[0], p[0], p[0], p[1]),
                            _ => (p[0], p[0], p[0], 255),
                        };
                        let a32 = a as u32;
                        acc[0] += r as u32 * a32;
                        acc[1] += g as u32 * a32;
                        acc[2] += b as u32 * a32;
                        acc[3] += a32;
                    }
                }
                let n = ((y1 - y0) * (x1 - x0)) as u32;
                if acc[3] > 0 {
                    let c = |v: u32| (v / acc[3]).min(255);
                    px[y * w + x] = ((acc[3] / n) << 24) | (c(acc[0]) << 16) | (c(acc[1]) << 8) | c(acc[2]);
                }
            }
        }
        let top = (self.height - h as i32) / 2 - self.ascent;
        Some(Glyph { xmin: 0, top, w, h, bitmap: Bitmap::Color(px) })
    }

    pub fn text_width(&mut self, text: &str) -> i32 {
        self.shape(text).width.ceil() as i32
    }

    /// Truncates `text` with an ellipsis so it fits in `max` pixels, cutting
    /// only between grapheme clusters.
    pub fn truncate(&mut self, text: &str, max: i32) -> String {
        if self.text_width(text) <= max {
            return text.to_string();
        }
        let ell = self.text_width("…");
        let cuts: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
        // the longest prefix, ending between clusters, that fits with the
        // ellipsis (widths grow with the prefix, near enough); cuts[hi] or the
        // whole text is known not to fit

        let (mut lo, mut hi) = (0, cuts.len());
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if self.text_width(&text[..cuts[mid]]) + ell <= max {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        // cuts[0] = 0: at worst only the ellipsis is left
        let end = cuts.get(lo).copied().unwrap_or(0);
        format!("{}…", text[..end].trim_end())
    }
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

#[inline]
pub fn blend(dst: u32, src: u32, a: u32) -> u32 {
    let mix = |sh: u32| {
        let d = (dst >> sh) & 0xff;
        let s = (src >> sh) & 0xff;
        ((s * a + d * (255 - a)) / 255) << sh
    };
    mix(16) | mix(8) | mix(0)
}

/// Linear blend between two colours: `t` = 0 gives `a`, 1 gives `b`.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 0xff) as f32, ((b >> s) & 0xff) as f32);
        ((x + (y - x) * t).round().clamp(0.0, 255.0) as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

/// Signed distance from (`px`, `py`) to a rounded rectangle; negative inside.
fn rrect_sdf(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    let hx = (w / 2.0 - r).max(0.0);
    let hy = (h / 2.0 - r).max(0.0);
    let qx = (px - cx).abs() - hx;
    let qy = (py - cy).abs() - hy;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

impl Canvas {
    pub fn new(w: usize, h: usize, bg: u32) -> Canvas {
        Canvas { w, h, px: vec![bg; w * h] }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.clamp(0, self.w as i32) as usize;
        let x1 = (x + w).clamp(0, self.w as i32) as usize;
        let y0 = y.clamp(0, self.h as i32) as usize;
        let y1 = (y + h).clamp(0, self.h as i32) as usize;
        for row in y0..y1 {
            self.px[row * self.w + x0..row * self.w + x1].fill(color);
        }
    }

    /// Draws text with its baseline vertically centred in the canvas. Returns the advance.
    pub fn text(&mut self, font: &mut Font, x: i32, text: &str, fg: u32) -> i32 {
        let top = (self.h as i32 - font.height) / 2;
        self.text_at(font, x, top, text, fg)
    }

    /// Draws text whose line box starts at `top`. Returns the advance.
    pub fn text_at(&mut self, font: &mut Font, x: i32, top: i32, text: &str, fg: u32) -> i32 {
        let baseline = top + font.ascent;
        let shaped = font.shape(text);
        for p in &shaped.glyphs {
            let g = font.glyph(p.face, p.id);
            let gx = (x as f32 + p.x).round() as i32 + g.xmin;
            let gy = baseline + p.y.round() as i32 + g.top;
            for row in 0..g.h {
                let py = gy + row as i32;
                if py < 0 || py >= self.h as i32 {
                    continue;
                }
                for col in 0..g.w {
                    let pxx = gx + col as i32;
                    if pxx < 0 || pxx >= self.w as i32 {
                        continue;
                    }
                    let (c, a) = match &g.bitmap {
                        Bitmap::Mask(m) => (fg, m[row * g.w + col] as u32),
                        Bitmap::Color(px) => {
                            let v = px[row * g.w + col];
                            (v & 0xff_ffff, v >> 24)
                        }
                    };
                    if a == 0 {
                        continue;
                    }
                    let i = py as usize * self.w + pxx as usize;
                    self.px[i] = blend(self.px[i], c, a);
                }
            }
        }
        shaped.width.ceil() as i32
    }

    /// Fills a rectangle with `color` at opacity `a` (0..=255).
    pub fn shade(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, a: u32) {
        let x0 = x.clamp(0, self.w as i32) as usize;
        let x1 = (x + w).clamp(0, self.w as i32) as usize;
        let y0 = y.clamp(0, self.h as i32) as usize;
        let y1 = (y + h).clamp(0, self.h as i32) as usize;
        for row in y0..y1 {
            for p in &mut self.px[row * self.w + x0..row * self.w + x1] {
                *p = blend(*p, color, a);
            }
        }
    }

    /// Draws a `sw`×`sh` image scaled (nearest neighbour) into the rect at
    /// (`dx`, `dy`) of size `dw`×`dh`, clipped to the canvas.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_scaled(&mut self, src: &[u32], sw: usize, sh: usize, dx: i32, dy: i32, dw: i32, dh: i32) {
        if sw == 0 || sh == 0 || dw <= 0 || dh <= 0 || src.len() < sw * sh {
            return;
        }
        let x0 = dx.clamp(0, self.w as i32);
        let x1 = (dx + dw).clamp(0, self.w as i32);
        let y0 = dy.clamp(0, self.h as i32);
        let y1 = (dy + dh).clamp(0, self.h as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let cols: Vec<usize> =
            (x0..x1).map(|x| (((x - dx) as i64 * sw as i64 / dw as i64) as usize).min(sw - 1)).collect();
        for y in y0..y1 {
            let sy = (((y - dy) as i64 * sh as i64 / dh as i64) as usize).min(sh - 1);
            let srow = &src[sy * sw..sy * sw + sw];
            let drow = &mut self.px[y as usize * self.w + x0 as usize..y as usize * self.w + x1 as usize];
            for (d, &sx) in drow.iter_mut().zip(&cols) {
                *d = srow[sx];
            }
        }
    }

    pub fn outline(&mut self, x: i32, y: i32, w: i32, h: i32, t: i32, color: u32) {
        self.fill(x, y, w, t, color);
        self.fill(x, y + h - t, w, t, color);
        self.fill(x, y, t, h, color);
        self.fill(x + w - t, y, t, h, color);
    }

    /// Blends `color` into the canvas at pixel (`x`, `y`) with coverage `cov`
    /// (0..=1) and opacity `a` (0..=255).
    #[inline]
    fn blend_cov(&mut self, x: i32, y: i32, color: u32, cov: f32, a: u32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || cov <= 0.0 {
            return;
        }
        let alpha = (cov.clamp(0.0, 1.0) * a as f32).round() as u32;
        if alpha == 0 {
            return;
        }
        let i = y as usize * self.w + x as usize;
        self.px[i] = blend(self.px[i], color, alpha);
    }

    /// Filled rectangle with anti-aliased rounded corners.
    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32) {
        self.round_rect_alpha(x, y, w, h, radius, color, 255);
    }

    /// Like [`Canvas::round_rect`], with opacity `a` (0..=255).
    #[allow(clippy::too_many_arguments)]
    pub fn round_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32, a: u32) {
        if w <= 0 || h <= 0 || a == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).max(0) as f32;
        let (fx, fy, fw, fh) = (x as f32, y as f32, w as f32, h as f32);
        let x0 = x.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y0 = y.max(0);
        let y1 = (y + h).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                self.blend_cov(px, py, color, cov, a);
            }
        }
    }

    /// Rounded rectangle filled with a vertical gradient: `top` at the top
    /// edge, `bottom` at the bottom edge.
    #[allow(clippy::too_many_arguments)]
    pub fn round_rect_v(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, top: u32, bottom: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y0 = y.max(0);
        let y1 = (y + h).min(self.h as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).max(0);
        if r == 0 {
            for py in y0..y1 {
                let t = ((py - y) as f32 + 0.5) / h as f32;
                let color = mix(top, bottom, t);
                let row = &mut self.px[py as usize * self.w + x0 as usize..py as usize * self.w + x1 as usize];
                row.fill(color);
            }
            return;
        }
        let (fx, fy, fw, fh, fr) = (x as f32, y as f32, w as f32, h as f32, r as f32);
        let (mid0, mid1) = ((x + r).max(x0), (x + w - r).min(x1));
        for py in y0..y1 {
            let t = ((py - y) as f32 + 0.5) / h as f32;
            let color = mix(top, bottom, t);
            let row = py as usize * self.w;
            if py >= y + r && py < y + h - r {
                self.px[row + x0 as usize..row + x1 as usize].fill(color);
                continue;
            }
            // only the corner arcs need anti-aliasing
            let (l_end, r_start) = if mid0 < mid1 {
                self.px[row + mid0 as usize..row + mid1 as usize].fill(color);
                (mid0, mid1)
            } else {
                (x0, x0)
            };
            for px in x0..l_end {
                let d = rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, fr);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                self.blend_cov(px, py, color, cov, 255);
            }
            for px in r_start..x1 {
                let d = rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, fr);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                self.blend_cov(px, py, color, cov, 255);
            }
        }
    }

    /// Soft glow around a rounded rectangle: `strength` (0..=255) at the
    /// edge, fading out over `spread` pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn round_glow(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, color: u32, strength: u32, spread: f32) {
        if w <= 0 || h <= 0 || strength == 0 || spread <= 0.0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).max(0) as f32;
        let (fx, fy, fw, fh) = (x as f32, y as f32, w as f32, h as f32);
        let ex = spread.ceil() as i32;
        let x0 = (x - ex).max(0);
        let x1 = (x + w + ex).min(self.w as i32);
        let y0 = (y - ex).max(0);
        let y1 = (y + h + ex).min(self.h as i32);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r);
                if d >= spread {
                    continue;
                }
                let cov = if d > 0.0 {
                    let k = 1.0 - d / spread;
                    k * k
                } else {
                    1.0
                };
                self.blend_cov(px, py, color, cov, strength);
            }
        }
    }

    /// Anti-aliased rounded rectangle outline of thickness `t`.
    #[allow(clippy::too_many_arguments)]
    pub fn round_outline(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, t: i32, color: u32) {
        if w <= 0 || h <= 0 || t <= 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).max(0) as f32;
        let (fx, fy, fw, fh) = (x as f32, y as f32, w as f32, h as f32);
        let ft = t as f32;
        let x0 = x.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y0 = y.max(0);
        let y1 = (y + h).min(self.h as i32);
        // coverage is zero beyond the border band, so skip the interior
        let band = t + 1;
        for py in y0..y1 {
            let full = py < y + band || py >= y + h - band;
            let (a0, a1, b0, b1) = if full {
                (x0, x1, 0, 0)
            } else {
                let (a0, a1) = (x0, (x + band).min(x1));
                let (b0, b1) = ((x + w - band).max(x0), x1);
                if b0 < a1 { (x0, x1, 0, 0) } else { (a0, a1, b0, b1) }
            };
            for px in (a0..a1).chain(b0..b1) {
                let d = rrect_sdf(px as f32 + 0.5, py as f32 + 0.5, fx, fy, fw, fh, r);
                let outer = (0.5 - d).clamp(0.0, 1.0);
                let inner = (0.5 - (d + ft)).clamp(0.0, 1.0);
                self.blend_cov(px, py, color, outer * (1.0 - inner), 255);
            }
        }
    }

    /// Uploads the canvas to `win` in strips that fit the server's request size limit.
    pub fn put<C: Connection>(&self, conn: &C, win: Window, gc: Gcontext, depth: u8) {
        self.put_at(conn, win, gc, depth, 0, 0);
    }

    /// Like [`Canvas::put`], with the canvas's top-left corner at (`x`, `y`).
    pub fn put_at<C: Connection>(&self, conn: &C, win: Window, gc: Gcontext, depth: u8, x: i32, y: i32) {
        let max_bytes = conn.maximum_request_bytes().saturating_sub(64).max(4096);
        let rows_per = (max_bytes / (self.w * 4)).max(1);
        let mut bytes = Vec::with_capacity(self.w * rows_per * 4);
        for y0 in (0..self.h).step_by(rows_per) {
            let y1 = (y0 + rows_per).min(self.h);
            bytes.clear();
            for p in &self.px[y0 * self.w..y1 * self.w] {
                bytes.extend_from_slice(&(p | 0xff00_0000).to_le_bytes());
            }
            let _ = conn.put_image(
                ImageFormat::Z_PIXMAP,
                win,
                gc,
                self.w as u16,
                (y1 - y0) as u16,
                x as i16,
                (y + y0 as i32) as i16,
                0,
                depth,
                &bytes,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs fontconfig and a "sans" font; skipped (passes) without them.
    fn font() -> Option<Font> {
        Font::load(&["sans".into()], 16.0).ok()
    }

    #[cfg(feature = "shaping")]
    #[test]
    fn combining_marks_and_kerning() {
        let Some(mut f) = font() else { return };
        // e + COMBINING ACUTE takes the space of one letter
        assert_eq!(f.text_width("e\u{301}"), f.text_width("e"));
        // shaping applies kerning: "AV" is tighter than its letters apart
        assert!(f.text_width("AV") <= f.text_width("A") + f.text_width("V"));
    }

    #[test]
    fn rtl_and_arabic_joining() {
        let Some(mut f) = font() else { return };
        let he = f.shape("שלום");
        assert_eq!(he.glyphs.len(), 4);
        // visual order: the first logical letter (shin) ends up rightmost
        let shin = f.shape("ש").glyphs[0].id;
        let last = he.glyphs.iter().max_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        assert_eq!(last.id, shin);
        // and of two words, the first is on the right
        let two = f.shape("שלום עולם");
        let shin_x = two.glyphs.iter().find(|g| g.id == shin).unwrap().x;
        assert!(two.glyphs.iter().all(|g| g.x <= shin_x));
        // Arabic letters join: shaped glyphs differ from the isolated forms
        let word: Vec<u16> = f.shape("سلم").glyphs.iter().map(|g| g.id).collect();
        let alone: Vec<u16> = "سلم".chars().map(|c| f.shape(&c.to_string()).glyphs[0].id).collect();
        if cfg!(feature = "shaping") && f.faces.iter().any(|x| x.glyph_id('س').0 != 0) {
            assert_ne!(word.iter().rev().copied().collect::<Vec<_>>(), alone);
        }
    }

    #[test]
    fn truncate_keeps_clusters() {
        let Some(mut f) = font() else { return };
        let text = "ab👍🏽cd e\u{301}f";
        for max in 0..f.text_width(text) + 2 {
            let t = f.truncate(text, max);
            let body = t.strip_suffix('…').unwrap_or(&t);
            assert!(text.starts_with(body), "{t:?}");
            assert!(text[body.len()..].is_empty() || text.is_char_boundary(body.len()));
            // never ends inside a cluster
            assert!(
                body.is_empty() || text.grapheme_indices(true).any(|(i, g)| i + g.len() == body.len()),
                "split a cluster: {t:?}"
            );
        }
    }

    #[test]
    fn gradient_and_glow() {
        let mut c = Canvas::new(10, 10, 0);
        c.round_rect_v(0, 0, 10, 10, 0, 0x000000, 0xffffff);
        let top = c.px[0] & 0xff;
        let bottom = c.px[9 * 10] & 0xff;
        assert!(top < 30 && bottom > 225, "{top} {bottom}");
        let mut c = Canvas::new(20, 20, 0);
        c.round_glow(5, 5, 10, 10, 2, 0xffffff, 255, 4.0);
        assert_eq!(c.px[10 * 20 + 10], 0xffffff);
        let near = c.px[10 * 20 + 16] & 0xff;
        assert!(near > 0 && near < 255, "{near}");
        assert_eq!(c.px[10 * 20 + 19], 0);
    }

    #[test]
    fn caches_are_bounded() {
        let Some(mut f) = font() else { return };
        for i in 0..SHAPE_CACHE_MAX + 10 {
            f.text_width(&i.to_string());
        }
        assert!(f.shaped.len() <= SHAPE_CACHE_MAX);
    }

    #[test]
    fn color_emoji() {
        let Some(mut f) = font() else { return };
        if f.emoji_face().is_none() {
            return; // no colour emoji font installed
        }
        let s = f.shape("😀");
        let p = s.glyphs[0];
        let g = f.glyph(p.face, p.id);
        assert!(matches!(g.bitmap, Bitmap::Color(_)) && g.w > 8 && g.w <= 24, "{}x{}", g.w, g.h);
        // a skin-tone sequence is one glyph
        #[cfg(feature = "shaping")]
        assert_eq!(f.shape("👍🏽").glyphs.len(), 1);
    }
}
