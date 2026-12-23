//! Built-in wallpapers: `wallpaper = "preset:aurora"`.
//!
//! They are computed, not stored, so they are sharp at any size. Every one is
//! seamless: built only from functions that repeat exactly after one tile, so
//! its right edge continues at its left edge and its bottom at its top. One
//! tile covers the largest monitor and the others carry on from it.

use std::f32::consts::TAU;

use crate::draw::Canvas;
use crate::layout::Rect;

pub const PREFIX: &str = "preset:";

/// (name, what it looks like)
pub const PRESETS: [(&str, &str); 8] = [
    ("aurora", "northern lights over deep blue"),
    ("dusk", "violet and coral evening haze"),
    ("tide", "layered blue waves"),
    ("dunes", "layered warm sand"),
    ("nebula", "purple star clouds"),
    ("silk", "dark folded satin"),
    ("topo", "contour lines on slate"),
    ("mist", "pale pastel fog"),
];

/// The preset a wallpaper path names, if it is one (`preset:NAME`).
pub fn preset(path: &str) -> Option<Result<usize, String>> {
    let name = path.strip_prefix(PREFIX)?;
    Some(PRESETS.iter().position(|p| p.0 == name).ok_or_else(|| {
        let all: Vec<&str> = PRESETS.iter().map(|p| p.0).collect();
        format!("no preset wallpaper '{name}' ({})", all.join("|"))
    }))
}

type Rgb = [f32; 3];

fn hex(c: u32) -> Rgb {
    [(c >> 16 & 0xff) as f32 / 255.0, (c >> 8 & 0xff) as f32 / 255.0, (c & 0xff) as f32 / 255.0]
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
}

fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Colour at `t` (0..=1) along evenly spaced stops.
fn ramp(stops: &[u32], t: f32) -> Rgb {
    let f = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let i = (f as usize).min(stops.len() - 2);
    lerp(hex(stops[i]), hex(stops[i + 1]), smooth(0.0, 1.0, f - i as f32))
}

fn hash(x: i32, y: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77) ^ seed;
    h = (h ^ h >> 15).wrapping_mul(0x2c1b_3c6d);
    h = (h ^ h >> 12).wrapping_mul(0x297a_2d39);
    h ^ h >> 15
}

fn hash01(x: i32, y: i32, seed: u32) -> f32 {
    (hash(x, y, seed) >> 8) as f32 / (1 << 24) as f32
}

/// Per-pixel noise in -0.5..0.5, to break up banding in slow gradients.
pub fn grain(x: i32, y: i32) -> f32 {
    hash01(x, y, 77) - 0.5
}

/// Gradient noise (about -1..=1) that repeats after `cx`×`cy` cells.
fn noise(u: f32, v: f32, cx: i32, cy: i32, seed: u32) -> f32 {
    let (x, y) = (u * cx as f32, v * cy as f32);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let g = |ix: i32, iy: i32| {
        let a = hash01((x0 as i32 + ix).rem_euclid(cx), (y0 as i32 + iy).rem_euclid(cy), seed) * TAU;
        let (s, c) = a.sin_cos();
        c * (fx - ix as f32) + s * (fy - iy as f32)
    };
    let q = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let (tx, ty) = (q(fx), q(fy));
    let (a, b, c, d) = (g(0, 0), g(1, 0), g(0, 1), g(1, 1));
    let top = a + (b - a) * tx;
    let bot = c + (d - c) * tx;
    (top + (bot - top) * ty) * 1.5
}

/// Several octaves of [`noise`]; still periodic, as the cells double.
fn fbm(u: f32, v: f32, cx: i32, cy: i32, octaves: u32, seed: u32) -> f32 {
    let (mut sum, mut amp) = (0.0, 0.5);
    for o in 0..octaves {
        sum += amp * noise(u, v, cx << o, cy << o, seed + o);
        amp *= 0.5;
    }
    sum
}

/// A point (`u`, `v`) of the tile, 0..1 on both axes. `px` is the size of one
/// screen pixel in units of `v`, for smooth edges.
fn eval(preset: usize, u: f32, v: f32, px: f32) -> Rgb {
    match PRESETS[preset].0 {
        "aurora" => aurora(u, v),
        "dusk" => mesh(u, v, 11, &[0x1a1033, 0x43206b, 0x8d3277, 0xe0596a, 0xf7a072]),
        "tide" => layers(u, v, px, 21, &[0x071a35, 0x0b3a67, 0x12669a, 0x2f9cc4, 0x7fd0dd]),
        "dunes" => layers(u, v, px, 35, &[0x2b1526, 0x6b2b3a, 0xb4533f, 0xe08d57, 0xf3c98b]),
        "nebula" => nebula(u, v, px),
        "silk" => silk(u, v),
        "topo" => topo(u, v, px),
        _ => mesh(u, v, 53, &[0xb9c9e6, 0xd6dcec, 0xf1e9e4, 0xefd3d6, 0xc9c3e6]),
    }
}

/// A soft field of colours, bent by noise.
fn mesh(u: f32, v: f32, seed: u32, stops: &[u32]) -> Rgb {
    let a = noise(u, v, 2, 2, seed);
    let b = noise(u, v, 2, 1, seed + 5);
    let t = noise(u + 0.16 * a, v + 0.22 * b, 3, 2, seed + 9);
    let wave = (TAU * (v + 0.10 * (TAU * u).sin() + 0.12 * a)).cos();
    let c = ramp(stops, 0.5 - 0.36 * wave + 0.34 * t);
    // a gentle light and shade
    let l = 1.0 + 0.07 * noise(u + 0.1 * b, v, 4, 3, seed + 13);
    c.map(|x| x * l)
}

fn aurora(u: f32, v: f32) -> Rgb {
    let mut c = ramp(&[0x050a1c, 0x0a1736, 0x10244a], 0.5 - 0.5 * (TAU * (v - 0.12)).cos());
    for (i, (center, tint_lo, tint_hi, gain)) in
        [(0.70, 0x2ff0b0, 0x2b6cff, 0.86), (0.40, 0x35d6d0, 0x8a4dff, 0.66), (0.05, 0x5b6cff, 0xc04dff, 0.44)]
            .into_iter()
            .enumerate()
    {
        let s = 100 + 17 * i as u32;
        let bend = 0.07 * (TAU * (u + 0.31 * i as f32)).sin() + 0.13 * noise(u, 0.5, 3, 1, s);
        // distance above the ribbon's lower edge, wrapped into the tile
        let d = (center + bend - v).rem_euclid(1.0);
        let below = 1.0 - d;
        let body = (-d / 0.17).exp() + (-below / 0.020).exp();
        let rays = 0.72 + 0.34 * noise(u + 0.02 * bend, 0.5, 22, 1, s + 3) + 0.16 * noise(u, 0.5, 60, 1, s + 4);
        let glow = 0.55 + 0.55 * noise(u, 0.5, 4, 1, s + 6);
        let k = gain * body * rays.max(0.0) * glow.max(0.0);
        let tint = lerp(hex(tint_lo), hex(tint_hi), smooth(0.0, 0.26, d));
        // screen blend: never burns out
        c = std::array::from_fn(|j| 1.0 - (1.0 - c[j]) * (1.0 - (tint[j] * k).min(1.0)));
    }
    c
}

/// Paper-cut waves, one in front of the other, each shading the one behind.
fn layers(u: f32, v: f32, px: f32, seed: u32, stops: &[u32]) -> Rgb {
    const N: i32 = 8;
    let edge = |k: i32| {
        let i = k.rem_euclid(N);
        let (h1, h2) = (hash01(i, 1, seed), hash01(i, 2, seed));
        let f = 1.0 + (hash(i, 3, seed) % 2) as f32;
        k as f32 / N as f32
            + 0.045 * (TAU * (f * u + h1)).sin()
            + 0.018 * (TAU * (3.0 * u + h2)).sin()
            + 0.030 * noise(u, 0.5, 5, 1, seed + i as u32)
    };
    let color = |k: i32| {
        // there and back again, so the last layer meets the first
        let t = k.rem_euclid(N) as f32 / N as f32;
        ramp(stops, 0.5 - 0.5 * (TAU * t).cos())
    };
    // the layers reach at most one step beyond their own band
    let k0 = (v * N as f32).floor() as i32;
    let mut c = color(k0 - 2);
    for k in k0 - 2..=k0 + 2 {
        let d = v - edge(k);
        // shadow this layer throws on what is behind it
        if d < 0.0 {
            let s = 0.42 * (d / 0.030).exp();
            c = c.map(|x| x * (1.0 - s));
        }
        let cover = smooth(-px, px, d);
        if cover > 0.0 {
            let lit = color(k).map(|x| x * (1.06 - 0.9 * d.clamp(0.0, 0.25)));
            let rim = 0.10 * (-d.max(0.0) / 0.004).exp();
            c = lerp(c, lit.map(|x| x + (1.0 - x) * rim), cover);
        }
    }
    c
}

fn nebula(u: f32, v: f32, px: f32) -> Rgb {
    let q = fbm(u, v, 3, 2, 4, 201);
    let r = fbm(u + 0.10 * q, v + 0.16 * q, 4, 2, 5, 211);
    let dens = smooth(-0.42, 0.62, r + 0.35 * q);
    let mut c = ramp(&[0x070714, 0x17123a, 0x3b1f6e, 0x8a3a9c, 0xe58bb4], dens * 0.95);
    let blue = smooth(0.05, 0.6, fbm(u - 0.1 * q, v, 3, 2, 4, 231));
    c = std::array::from_fn(|k| 1.0 - (1.0 - c[k]) * (1.0 - hex(0x2a6fd0)[k] * 0.55 * blue));
    // stars: at most one per cell of two grids, faint ones and a few bright
    for (cells, seed, size, share) in [(96, 241, 0.0011f32, 0.30), (28, 251, 0.0020, 0.24)] {
        let (cx, cy) = (cells, cells * 9 / 16);
        let (gx, gy) = (u * cx as f32, v * cy as f32);
        let (ix, iy) = (gx.floor() as i32, gy.floor() as i32);
        if hash01(ix, iy, seed) < share {
            let sx = 0.2 + 0.6 * hash01(ix, iy, seed + 1);
            let sy = 0.2 + 0.6 * hash01(ix, iy, seed + 2);
            // in units of the tile's height
            let dx = (gx - ix as f32 - sx) / cx as f32 * 16.0 / 9.0;
            let dy = (gy - iy as f32 - sy) / cy as f32;
            let d = (dx * dx + dy * dy).sqrt();
            let rad = size.max(px);
            let b = 0.35 + 0.65 * hash01(ix, iy, seed + 3);
            let k = b * ((-(d / rad).powi(2)).exp() + 0.18 * (-d / (rad * 3.0)).exp());
            // the halo ends before the cell does
            let reach = 0.2 / cy as f32;
            let k = k * (1.0 - smooth(0.4 * reach, reach, d));
            let warm = hash01(ix, iy, seed + 4);
            let tint = lerp([0.72, 0.84, 1.0], [1.0, 0.90, 0.80], warm);
            c = std::array::from_fn(|j| 1.0 - (1.0 - c[j]) * (1.0 - tint[j] * k));
        }
    }
    c
}

fn silk(u: f32, v: f32) -> Rgb {
    let a = noise(u, v, 2, 2, 301);
    let b = noise(u + 0.12 * a, v + 0.12 * a, 3, 2, 311);
    let fold = (TAU * (u + 2.0 * v + 0.55 * a + 0.38 * b)).sin();
    let fine = (TAU * (2.0 * u - v + 0.60 * b + 0.30 * a)).sin();
    let h = 0.5 + 0.34 * fold + 0.16 * fine;
    let c = ramp(&[0x0a0b14, 0x14172a, 0x262c4d, 0x46507f], h);
    // light catches the crests
    let sheen = smooth(0.80, 1.0, h);
    std::array::from_fn(|k| c[k] + (hex(0xa9b6f5)[k] - c[k]) * 0.34 * sheen)
}

fn topo(u: f32, v: f32, px: f32) -> Rgb {
    let f = |u: f32, v: f32| {
        let w = noise(u, v, 2, 2, 401);
        (noise(u + 0.08 * w, v + 0.12 * w, 4, 2, 411) + 0.30 * noise(u, v, 7, 4, 421)) * 7.0
    };
    let h = f(u, v);
    let e = 0.0008;
    let gx = (f(u + e * 9.0 / 16.0, v) - h) / e;
    let gy = (f(u, v + e) - h) / e;
    let slope = (gx * gx + gy * gy).sqrt().max(0.5);
    let base = ramp(&[0x12161f, 0x1a2130, 0x202a3c], 0.5 + h / 12.0);
    // distance to the nearest contour, in tile heights
    let near = (h - h.round()).abs() / slope;
    let major = (h.round() as i32).rem_euclid(4) == 0;
    let (half, a, tint) = if major { (0.0011f32, 0.62, 0x7fb4d8) } else { (0.0007, 0.34, 0x5c7ea3) };
    let half = half.max(px * 0.6);
    let line = 1.0 - smooth(half - px * 0.5, half + px, near);
    lerp(base, hex(tint), line * a)
}

/// Size of one tile (16:9) that covers `m`.
fn tile_for(m: &Rect) -> (f32, f32) {
    let k = (m.w as f32 / 16.0).max(m.h as f32 / 9.0).max(1.0);
    (16.0 * k, 9.0 * k)
}

/// Fills the whole canvas, one tile fitting the largest of `monitors`.
pub fn paint(preset: usize, cv: &mut Canvas, monitors: &[Rect]) {
    let full = Rect::new(0, 0, cv.w as i32, cv.h as i32);
    let main = monitors.iter().max_by_key(|m| m.w as i64 * m.h as i64).copied().unwrap_or(full);
    let (tw, th) = tile_for(&main);
    fill(preset, cv, (main.x, main.y), (tw, th));
}

/// Fills the canvas with tiles of `size` pixels, one of them starting at `at`.
fn fill(preset: usize, cv: &mut Canvas, at: (i32, i32), (tw, th): (f32, f32)) {
    let w = cv.w;
    if w == 0 || cv.h == 0 {
        return;
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let rows = cv.h.div_ceil(threads);
    std::thread::scope(|s| {
        for (i, part) in cv.px.chunks_mut(rows * w).enumerate() {
            s.spawn(move || {
                for (j, row) in part.chunks_mut(w).enumerate() {
                    let y = (i * rows + j) as i32;
                    let v = ((y - at.1) as f32 + 0.5) / th;
                    for (x, p) in row.iter_mut().enumerate() {
                        let x = x as i32;
                        let u = ((x - at.0) as f32 + 0.5) / tw;
                        let c = eval(preset, u.rem_euclid(1.0), v.rem_euclid(1.0), 1.0 / th);
                        let g = grain(x, y) * 1.5;
                        let q = |c: f32| (c * 255.0 + g).round().clamp(0.0, 255.0) as u32;
                        *p = q(c[0]) << 16 | q(c[1]) << 8 | q(c[2]);
                    }
                }
            });
        }
    });
}

/// `mlcde wallpapers`: lists the presets, or writes them as PNG tiles.
pub fn export(dir: Option<&str>, size: Option<&str>) -> Result<String, String> {
    let Some(dir) = dir else {
        let list: Vec<String> = PRESETS.iter().map(|(n, d)| format!("{PREFIX}{n:<8} {d}\n")).collect();
        return Ok(list.concat());
    };
    let bad = || "wallpapers: the size is WIDTHxHEIGHT, at most 16384 each".to_string();
    let (w, h) = match size {
        Some(s) => {
            let (a, b) = s.split_once('x').ok_or_else(bad)?;
            (a.parse::<usize>().map_err(|_| bad())?, b.parse::<usize>().map_err(|_| bad())?)
        }
        None => (2560, 1440),
    };
    if !(16..=16384).contains(&w) || !(16..=16384).contains(&h) {
        return Err(bad());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{dir}: {e}"))?;
    let mut out = String::new();
    for (i, (name, _)) in PRESETS.iter().enumerate() {
        let mut cv = Canvas::new(w, h, 0);
        // stretched to the size asked for, so the file itself is one whole tile
        paint_tile(i, &mut cv);
        let path = format!("{}/mlcde-{name}.png", dir.trim_end_matches('/'));
        let err = |e: String| format!("{path}: {e}");
        let f = std::fs::File::create(&path).map_err(|e| err(e.to_string()))?;
        let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let bytes: Vec<u8> = cv.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        let mut wr = enc.write_header().map_err(|e| err(e.to_string()))?;
        wr.write_image_data(&bytes).map_err(|e| err(e.to_string()))?;
        wr.finish().map_err(|e| err(e.to_string()))?;
        out += &format!("{path}\n");
    }
    Ok(out)
}

/// Exactly one tile over the whole canvas (also the settings thumbnails).
pub fn paint_tile(preset: usize, cv: &mut Canvas) {
    let size = (cv.w as f32, cv.h as f32);
    fill(preset, cv, (0, 0), size);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_seamless() {
        let px = 1.0 / 1440.0;
        let eps = 2e-6; // (lines are only a pixel wide)
        for (i, (name, _)) in PRESETS.iter().enumerate() {
            for k in 0..400 {
                let t = (k as f32 + 0.5) / 400.0;
                for (a, b) in [((eps, t), (1.0 - eps, t)), ((t, eps), (t, 1.0 - eps))] {
                    let (a, b) = (eval(i, a.0, a.1, px), eval(i, b.0, b.1, px));
                    for c in 0..3 {
                        assert!((a[c] - b[c]).abs() < 0.02, "{name} has a seam at {t}: {a:?} {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn names() {
        assert!(preset("~/wall.png").is_none());
        assert_eq!(preset("preset:aurora"), Some(Ok(0)));
        assert!(preset("preset:nope").unwrap().unwrap_err().contains("aurora|dusk"));
    }

    #[test]
    fn a_second_monitor_continues_the_first() {
        // two monitors side by side: the tile starts again right at the border
        let mons = [Rect::new(0, 0, 64, 36), Rect::new(64, 0, 64, 36)];
        let mut cv = Canvas::new(128, 36, 0);
        paint(0, &mut cv, &mons);
        for y in 0..36 {
            for x in 0..64 {
                let (a, b) = (cv.px[y * 128 + x], cv.px[y * 128 + x + 64]);
                for s in [0, 8, 16] {
                    assert!(((a >> s & 0xff) as i32 - (b >> s & 0xff) as i32).abs() <= 3);
                }
            }
        }
    }
}
