//! Small line icons, drawn from a few strokes so they fit any size and
//! colour. Coordinates are on a 24×24 grid; strokes are 2 units wide.

use crate::draw::Canvas;

enum P {
    /// Line from (x0, y0) to (x1, y1).
    L(f32, f32, f32, f32),
    /// Rounded rectangle outline: x, y, w, h, radius.
    R(f32, f32, f32, f32, f32),
    /// The same, filled.
    F(f32, f32, f32, f32, f32),
    /// Circle outline: centre and radius.
    C(f32, f32, f32),
    /// Dot.
    D(f32, f32, f32),
    /// Arc: centre, radius, from and to angle in degrees (0 = right, clockwise).
    A(f32, f32, f32, f32, f32),
}
use P::*;

fn parts(name: &str) -> Option<Vec<P>> {
    // "battery:80" carries a level
    let (name, level) = match name.split_once(':') {
        Some((n, l)) => (n, l.parse::<f32>().unwrap_or(0.0).clamp(0.0, 100.0)),
        None => (name, 100.0),
    };
    let speaker = || {
        vec![
            L(3.0, 9.0, 6.5, 9.0),
            L(6.5, 9.0, 11.5, 5.0),
            L(11.5, 5.0, 11.5, 19.0),
            L(11.5, 19.0, 6.5, 15.0),
            L(6.5, 15.0, 3.0, 15.0),
            L(3.0, 15.0, 3.0, 9.0),
        ]
    };
    let frame = || R(3.0, 4.0, 18.0, 16.0, 3.0);
    Some(match name {
        "cpu" => {
            let mut v = vec![R(6.0, 6.0, 12.0, 12.0, 2.5), F(10.0, 10.0, 4.0, 4.0, 1.0)];
            for k in [9.5, 14.5] {
                v.extend([L(k, 2.5, k, 5.0), L(k, 19.0, k, 21.5), L(2.5, k, 5.0, k), L(19.0, k, 21.5, k)]);
            }
            v
        }
        "memory" => vec![
            R(2.5, 6.0, 19.0, 11.0, 2.0),
            L(7.5, 10.0, 7.5, 13.0),
            L(12.0, 10.0, 12.0, 13.0),
            L(16.5, 10.0, 16.5, 13.0),
            L(6.0, 17.5, 6.0, 20.0),
            L(18.0, 17.5, 18.0, 20.0),
        ],
        "battery" | "charging" => {
            let mut v = vec![R(2.0, 7.0, 17.0, 10.0, 3.0), L(22.0, 11.0, 22.0, 13.0)];
            if name == "charging" {
                v.extend([L(11.5, 9.0, 9.0, 12.2), L(9.0, 12.2, 12.0, 12.2), L(12.0, 12.2, 9.5, 15.2)]);
            } else {
                v.push(F(4.6, 9.6, (11.8 * level / 100.0).max(1.0), 4.8, 1.0));
            }
            v
        }
        "volume" => {
            let mut v = speaker();
            v.push(A(12.0, 12.0, 4.5, -48.0, 48.0));
            v.push(A(12.0, 12.0, 8.5, -48.0, 48.0));
            v
        }
        "muted" => {
            let mut v = speaker();
            v.extend([L(16.0, 9.5, 21.0, 14.5), L(21.0, 9.5, 16.0, 14.5)]);
            v
        }
        "clock" => vec![C(12.0, 12.0, 9.0), L(12.0, 7.0, 12.0, 12.0), L(12.0, 12.0, 15.5, 14.0)],
        "search" => vec![C(11.0, 11.0, 7.0), L(16.2, 16.2, 21.0, 21.0)],
        "mouse" => vec![R(6.0, 2.5, 12.0, 19.0, 6.0), L(12.0, 7.0, 12.0, 10.0)],
        "monitor" => vec![R(2.5, 4.0, 19.0, 13.0, 2.5), L(8.0, 21.0, 16.0, 21.0), L(12.0, 17.5, 12.0, 21.0)],
        "keyboard" => {
            let mut v = vec![R(2.0, 6.0, 20.0, 12.5, 2.5), L(8.0, 14.8, 16.0, 14.8)];
            v.extend([6.5, 10.2, 13.8, 17.5].map(|x| D(x, 10.4, 1.15)));
            v
        }
        "palette" => vec![
            C(12.0, 12.0, 9.5),
            D(8.0, 9.5, 1.5),
            D(12.5, 7.3, 1.5),
            D(16.3, 10.3, 1.5),
            D(8.3, 14.5, 1.5),
            D(15.0, 15.8, 2.4),
        ],
        "power" => vec![A(12.0, 13.0, 8.2, -52.0, 232.0), L(12.0, 3.0, 12.0, 12.0)],
        "bell" => vec![
            A(12.0, 9.5, 6.0, 180.0, 360.0),
            L(6.0, 9.5, 6.0, 13.0),
            L(6.0, 13.0, 4.0, 16.8),
            L(18.0, 9.5, 18.0, 13.0),
            L(18.0, 13.0, 20.0, 16.8),
            L(4.0, 16.8, 20.0, 16.8),
            A(12.0, 18.6, 2.4, 20.0, 160.0),
        ],
        "alert" => vec![C(12.0, 12.0, 9.5), L(12.0, 7.0, 12.0, 12.8), D(12.0, 16.6, 1.3)],
        "camera" => vec![C(12.0, 12.0, 8.5), C(12.0, 12.0, 2.6), L(12.0, 1.8, 12.0, 5.5), L(12.0, 18.5, 12.0, 22.2)],
        "check" => vec![L(5.0, 12.5, 10.0, 17.5), L(10.0, 17.5, 19.5, 7.0)],
        "down" => vec![L(6.5, 9.5, 12.0, 15.0), L(12.0, 15.0, 17.5, 9.5)],
        "tile" => vec![frame(), L(13.0, 4.0, 13.0, 20.0), L(13.0, 12.0, 21.0, 12.0)],
        "bstack" => vec![frame(), L(3.0, 13.0, 21.0, 13.0), L(12.0, 13.0, 12.0, 20.0)],
        "monocle" => vec![frame()],
        "grid" => vec![frame(), L(12.0, 4.0, 12.0, 20.0), L(3.0, 12.0, 21.0, 12.0)],
        "centered" => vec![frame(), L(8.5, 4.0, 8.5, 20.0), L(15.5, 4.0, 15.5, 20.0)],
        "columns" => vec![frame(), L(9.0, 4.0, 9.0, 20.0), L(15.0, 4.0, 15.0, 20.0)],
        "dwindle" => vec![frame(), L(12.0, 4.0, 12.0, 20.0), L(12.0, 12.0, 21.0, 12.0), L(16.5, 12.0, 16.5, 20.0)],
        "float" => vec![R(3.0, 3.5, 12.0, 11.0, 2.5), R(9.0, 9.5, 12.0, 11.0, 2.5)],
        _ => return None,
    })
}

pub fn exists(name: &str) -> bool {
    parts(name).is_some()
}

fn round_box(x: f32, y: f32, bx: f32, by: f32, bw: f32, bh: f32, r: f32) -> f32 {
    let qx = (x - bx - bw / 2.0).abs() - bw / 2.0 + r;
    let qy = (y - by - bh / 2.0).abs() - bh / 2.0 + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Distance from (`x`, `y`) to the ink of a stroke of half-width `hw`.
fn dist(p: &P, x: f32, y: f32, hw: f32) -> f32 {
    match *p {
        L(x0, y0, x1, y1) => {
            let (dx, dy) = (x1 - x0, y1 - y0);
            let t = (((x - x0) * dx + (y - y0) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0.0, 1.0);
            (x - x0 - t * dx).hypot(y - y0 - t * dy) - hw
        }
        R(bx, by, bw, bh, r) => round_box(x, y, bx, by, bw, bh, r).abs() - hw,
        F(bx, by, bw, bh, r) => round_box(x, y, bx, by, bw, bh, r.min(bw / 2.0)),
        C(cx, cy, r) => ((x - cx).hypot(y - cy) - r).abs() - hw,
        D(cx, cy, r) => (x - cx).hypot(y - cy) - r,
        A(cx, cy, r, from, to) => {
            let a = (y - cy).atan2(x - cx).to_degrees();
            if (a - from).rem_euclid(360.0) <= to - from {
                return ((x - cx).hypot(y - cy) - r).abs() - hw;
            }
            let end = |deg: f32| {
                let (s, c) = deg.to_radians().sin_cos();
                (x - cx - r * c).hypot(y - cy - r * s)
            };
            end(from).min(end(to)) - hw
        }
    }
}

/// Draws icon `name` in a `size`×`size` box at (`x`, `y`); unknown names draw nothing.
pub fn draw(cv: &mut Canvas, name: &str, x: i32, y: i32, size: i32, color: u32) {
    let Some(parts) = parts(name) else { return };
    let k = size as f32 / 24.0;
    // never thinner than about 1.3 px, or small icons fade away
    let hw = (1.0f32).max(0.65 / k);
    for py in 0..size {
        for px in 0..size {
            let (gx, gy) = ((px as f32 + 0.5) / k, (py as f32 + 0.5) / k);
            let d = parts.iter().map(|p| dist(p, gx, gy, hw)).fold(f32::MAX, f32::min);
            cv.blend_cov(x + px, y + py, color, 0.5 - d * k, 255);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_stay_in_their_box_and_have_ink() {
        for n in [
            "cpu",
            "memory",
            "battery:50",
            "charging",
            "volume",
            "muted",
            "clock",
            "search",
            "mouse",
            "monitor",
            "keyboard",
            "palette",
            "power",
            "bell",
            "alert",
            "camera",
            "check",
            "down",
            "tile",
            "bstack",
            "monocle",
            "grid",
            "centered",
            "columns",
            "dwindle",
            "float",
        ] {
            let mut cv = Canvas::new(40, 40, 0);
            draw(&mut cv, n, 12, 12, 16, 0xffffff);
            let ink = |x: usize, y: usize| cv.px[y * 40 + x] != 0;
            assert!((0..1600).filter(|i| ink(i % 40, i / 40)).count() > 12, "{n} is blank");
            assert!((0..1600).all(|i| !ink(i % 40, i / 40) || (12..28).contains(&(i % 40))), "{n}");
        }
        assert!(!exists("no such icon"));
    }
}
