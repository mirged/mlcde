//! Frosted glass for mlcde's own surfaces (bar, menu, notifications, zoom
//! view, settings window): a small, heavily blurred copy of the wallpaper
//! that a surface samples at its own place on the screen and tints.
//!
//! It works without a compositor and costs little: the blur is computed once
//! per wallpaper at 1/8 size, and only the pixels of the surface are drawn.
//! What shows through is the wallpaper, not the windows in between.

use crate::draw::Canvas;
use crate::layout::Rect;

/// The blurred copy is this many times smaller than the screen.
const SCALE: usize = 8;
/// Box blur radius (in small pixels) and passes; three boxes ≈ a Gaussian.
const RADIUS: usize = 5;
const PASSES: usize = 3;
/// Colours behind the glass are made this much more vivid.
const SATURATION: f32 = 1.35;

pub struct Glass {
    w: usize,
    h: usize,
    /// RGB, 0..=255. Floats, so slow gradients don't show 8-bit steps.
    px: Vec<[f32; 3]>,
}

fn rgb(c: u32) -> [f32; 3] {
    [(c >> 16 & 0xff) as f32, (c >> 8 & 0xff) as f32, (c & 0xff) as f32]
}

/// How a pane of glass looks.
#[derive(Clone, Copy)]
pub struct Pane {
    pub tint: u32,
    /// How much of the tint covers the backdrop, 0..=1 (1: opaque).
    pub opacity: f32,
    pub radius: i32,
}

impl Glass {
    /// Behind it is one flat colour (no wallpaper).
    pub fn solid(color: u32) -> Glass {
        Glass { w: 1, h: 1, px: vec![rgb(color)] }
    }

    /// Blurs a `w`×`h` picture of the screen.
    pub fn new(src: &[u32], w: usize, h: usize) -> Glass {
        if w == 0 || h == 0 || src.len() < w * h {
            return Glass::solid(0);
        }
        let (sw, sh) = (w.div_ceil(SCALE), h.div_ceil(SCALE));
        let mut px = Vec::with_capacity(sw * sh);
        for y in 0..sh {
            for x in 0..sw {
                let mut acc = [0.0f32; 3];
                let mut n = 0.0;
                for row in src[y * SCALE * w..].chunks(w).take(SCALE.min(h - y * SCALE)) {
                    for &p in &row[x * SCALE..((x + 1) * SCALE).min(w)] {
                        let c = rgb(p);
                        (0..3).for_each(|k| acc[k] += c[k]);
                        n += 1.0;
                    }
                }
                px.push(acc.map(|v| v / n));
            }
        }
        for _ in 0..PASSES {
            px = box_blur(&px, sw, sh, true);
            px = box_blur(&px, sw, sh, false);
        }
        for p in &mut px {
            let l = p[0] * 0.299 + p[1] * 0.587 + p[2] * 0.114;
            *p = p.map(|v| (l + (v - l) * SATURATION).clamp(0.0, 255.0));
        }
        Glass { w: sw, h: sh, px }
    }

    /// The backdrop at a point of the screen (bilinear).
    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let fx = ((x + 0.5) / SCALE as f32 - 0.5).clamp(0.0, (self.w - 1) as f32);
        let fy = ((y + 0.5) / SCALE as f32 - 0.5).clamp(0.0, (self.h - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let (a, b) = (self.px[y0 * self.w + x0], self.px[y0 * self.w + x1]);
        let (c, d) = (self.px[y1 * self.w + x0], self.px[y1 * self.w + x1]);
        std::array::from_fn(|k| {
            let top = a[k] + (b[k] - a[k]) * tx;
            let bot = c[k] + (d[k] - c[k]) * tx;
            top + (bot - top) * ty
        })
    }

    /// Draws a pane at `r` of the canvas, whose top-left corner is at `origin`
    /// on the screen: blurred backdrop, tint, a sheen from above and a bright
    /// hairline around the edge.
    pub fn pane(&self, cv: &mut Canvas, origin: (i32, i32), r: Rect, p: Pane) {
        self.fill(cv, origin, r, p, 0.045);
        cv.round_edge(r.x, r.y, r.w, r.h, p.radius, 0xffffff, 62, 20);
    }

    /// The pane without its edge. `sheen` is the white added at the top.
    pub fn fill(&self, cv: &mut Canvas, origin: (i32, i32), r: Rect, p: Pane, sheen: f32) {
        let tint = rgb(p.tint);
        let o = p.opacity.clamp(0.0, 1.0);
        // Text on the glass is made to contrast with the tint: a much lighter
        // or darker backdrop shows through less.
        let luma = |c: [f32; 3]| c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
        let tint_luma = luma(tint);
        let most = 26.0 + 60.0 * (0.62 - o).max(0.0);
        let flat = (self.w == 1 && self.h == 1).then(|| self.px[0]);
        cv.round_fill_with(r.x, r.y, r.w, r.h, p.radius, |x, y| {
            let (sx, sy) = (origin.0 + x, origin.1 + y);
            let back = flat.unwrap_or_else(|| self.at(sx as f32, sy as f32));
            let shine = sheen * (1.0 - (y - r.y) as f32 / r.h.max(1) as f32);
            // a fine grain hides banding, and is what frosted glass looks like
            let grain = crate::scenery::grain(sx, sy) * 1.6;
            let off = (luma(back) - tint_luma).abs() * (1.0 - o);
            // (levels off smoothly instead of clipping)
            let see = (1.0 - o) / (1.0 + (off / most).powi(2)).sqrt();
            let ch = |k: usize| {
                let v = tint[k] + (back[k] - tint[k]) * see;
                (v + (255.0 - v) * shine + grain).round().clamp(0.0, 255.0) as u32
            };
            ch(0) << 16 | ch(1) << 8 | ch(2)
        });
    }
}

/// One box blur pass along x or y, clamping at the edges.
fn box_blur(src: &[[f32; 3]], w: usize, h: usize, horizontal: bool) -> Vec<[f32; 3]> {
    let (n, lines) = if horizontal { (w, h) } else { (h, w) };
    let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let mut out = vec![[0.0; 3]; w * h];
    let span = (2 * RADIUS + 1) as f32;
    let at = |line: usize, i: isize| src[idx(line, i.clamp(0, n as isize - 1) as usize)];
    for line in 0..lines {
        let mut sum = [0.0f32; 3];
        for i in -(RADIUS as isize)..=RADIUS as isize {
            let c = at(line, i);
            (0..3).for_each(|k| sum[k] += c[k]);
        }
        for i in 0..n {
            out[idx(line, i)] = sum.map(|v| v / span);
            let add = at(line, (i + RADIUS + 1) as isize);
            let sub = at(line, i as isize - RADIUS as isize);
            (0..3).for_each(|k| sum[k] += add[k] - sub[k]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_keeps_flat_colour_and_softens_edges() {
        let g = Glass::new(&[0x808080; 100 * 60], 100, 60);
        assert!(g.px.iter().all(|p| p.iter().all(|v| (v - 128.0).abs() < 0.1)));
        // half black, half white: the middle is grey, the ends stay
        let src: Vec<u32> = (0..800 * 80).map(|i| if i % 800 < 400 { 0 } else { 0xffffff }).collect();
        let g = Glass::new(&src, 800, 80);
        let mid = g.at(400.0, 40.0)[0];
        assert!((100.0..155.0).contains(&mid), "{mid}");
        assert!(g.at(0.0, 40.0)[0] < 1.0 && g.at(799.0, 40.0)[0] > 254.0);
    }

    #[test]
    fn odd_sizes_and_out_of_range_points() {
        for (w, h) in [(1, 1), (7, 3), (9, 17), (1366, 1)] {
            let g = Glass::new(&vec![0x102030; w * h], w, h);
            for p in [(-50.0, -50.0), (0.0, 0.0), (9999.0, 9999.0)] {
                // 0x30, a little more saturated
                assert!((48.0..58.0).contains(&g.at(p.0, p.1)[2]));
            }
        }
    }

    #[test]
    fn text_stays_readable_on_a_bright_backdrop() {
        let g = Glass::solid(0xffffff);
        let mut cv = Canvas::new(20, 20, 0);
        for (opacity, most) in [(0.62, 0x1e + 32), (0.0, 0x1e + 75)] {
            g.fill(&mut cv, (0, 0), Rect::new(0, 0, 20, 20), Pane { tint: 0x1e1e1e, opacity, radius: 0 }, 0.0);
            assert!(cv.px[210] & 0xff <= most, "{:x}", cv.px[210]);
        }
    }

    #[test]
    fn opaque_pane_is_its_tint() {
        let g = Glass::solid(0xffffff);
        let mut cv = Canvas::new(20, 20, 0);
        g.fill(&mut cv, (0, 0), Rect::new(0, 0, 20, 20), Pane { tint: 0x404040, opacity: 1.0, radius: 6 }, 0.0);
        let mid = cv.px[10 * 20 + 10] & 0xff;
        assert!((0x3e..=0x42).contains(&mid), "{mid:x}");
        assert_eq!(cv.px[0], 0); // outside the rounded corner
    }
}
