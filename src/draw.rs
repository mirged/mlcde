//! Minimal software rendering: anti-aliased text via ab_glyph into a pixel
//! buffer, which is then uploaded with PutImage. No cairo/xft/pango needed.

use std::collections::HashMap;

use ab_glyph::{Font as _, FontVec, PxScale, ScaleFont, point};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, Gcontext, ImageFormat, Window};

pub struct Font {
    faces: Vec<FontVec>,
    scales: Vec<PxScale>,
    pub ascent: i32,
    pub height: i32,
    cache: HashMap<char, Glyph>,
}

struct Glyph {
    xmin: i32,
    /// Offset of the bitmap's top row from the baseline (negative = above).
    top: i32,
    w: usize,
    h: usize,
    advance: f32,
    bitmap: Vec<u8>,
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

impl Font {
    pub fn load(names: &[String], size: f32) -> Result<Font, String> {
        let mut faces = vec![];
        let mut tried = vec![];
        let fallbacks = ["sans".to_string(), "monospace".to_string()];
        for name in names.iter().chain(if names.is_empty() { fallbacks.iter() } else { [].iter() }) {
            let Some(path) = resolve_font_path(name) else {
                tried.push(format!("{name}: not found"));
                continue;
            };
            match std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| FontVec::try_from_vec(b).map_err(|e| e.to_string()))
            {
                Ok(f) => faces.push(f),
                Err(e) => tried.push(format!("{path}: {e}")),
            }
        }
        if faces.is_empty() {
            return Err(format!("no usable font ({})", tried.join("; ")));
        }
        let scales: Vec<PxScale> = faces.iter().map(|f| scale_for(f, size)).collect();
        let primary = faces[0].as_scaled(scales[0]);
        let (ascent, descent) = (primary.ascent(), primary.descent());
        Ok(Font {
            faces,
            scales,
            ascent: ascent.ceil() as i32,
            height: (ascent - descent).ceil() as i32,
            cache: HashMap::new(),
        })
    }

    fn glyph(&mut self, c: char) -> &Glyph {
        let faces = &self.faces;
        let scales = &self.scales;
        self.cache.entry(c).or_insert_with(|| {
            let fi = faces.iter().position(|f| f.glyph_id(c).0 != 0).unwrap_or(0);
            let font = faces[fi].as_scaled(scales[fi]);
            let id = font.glyph_id(c);
            let advance = font.h_advance(id);
            let glyph = id.with_scale_and_position(scales[fi], point(0.0, 0.0));
            match faces[fi].outline_glyph(glyph) {
                Some(og) => {
                    let b = og.px_bounds();
                    let (w, h) = (b.width() as usize, b.height() as usize);
                    let mut bitmap = vec![0u8; w * h];
                    og.draw(|x, y, cov| {
                        let i = y as usize * w + x as usize;
                        if i < bitmap.len() {
                            bitmap[i] = (cov.clamp(0.0, 1.0) * 255.0) as u8;
                        }
                    });
                    Glyph { xmin: b.min.x as i32, top: b.min.y as i32, w, h, advance, bitmap }
                }
                None => Glyph { xmin: 0, top: 0, w: 0, h: 0, advance, bitmap: vec![] },
            }
        })
    }

    pub fn text_width(&mut self, text: &str) -> i32 {
        let mut w = 0.0;
        for c in text.chars() {
            w += self.glyph(c).advance;
        }
        w.ceil() as i32
    }

    /// Truncates `text` with an ellipsis so it fits in `max` pixels.
    pub fn truncate(&mut self, text: &str, max: i32) -> String {
        if self.text_width(text) <= max {
            return text.to_string();
        }
        let ell = self.text_width("…");
        let mut w = 0.0;
        let mut out = String::new();
        for c in text.chars() {
            let a = self.glyph(c).advance;
            if (w + a).ceil() as i32 + ell > max {
                break;
            }
            w += a;
            out.push(c);
        }
        out.push('…');
        out
    }
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

#[inline]
fn blend(dst: u32, src: u32, a: u32) -> u32 {
    let mix = |sh: u32| {
        let d = (dst >> sh) & 0xff;
        let s = (src >> sh) & 0xff;
        ((s * a + d * (255 - a)) / 255) << sh
    };
    mix(16) | mix(8) | mix(0)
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
        let mut pen = x as f32;
        for c in text.chars() {
            let g = font.glyph(c);
            let gx = pen.round() as i32 + g.xmin;
            let gy = baseline + g.top;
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
                    let a = g.bitmap[row * g.w + col] as u32;
                    if a == 0 {
                        continue;
                    }
                    let i = py as usize * self.w + pxx as usize;
                    self.px[i] = blend(self.px[i], fg, a);
                }
            }
            pen += g.advance;
        }
        (pen - x as f32).ceil() as i32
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
