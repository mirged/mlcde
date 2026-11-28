//! Geometry helpers and built-in tiling layouts.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Rect { x, y, w, h }
    }
    pub fn inset(&self, d: i32) -> Rect {
        Rect::new(self.x + d, self.y + d, (self.w - 2 * d).max(1), (self.h - 2 * d).max(1))
    }
    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    /// True if `o` lies entirely inside `self`.
    pub fn covers(&self, o: &Rect) -> bool {
        self.x <= o.x && self.y <= o.y && self.x + self.w >= o.x + o.w && self.y + self.h >= o.y + o.h
    }
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
    pub fn intersect_area(&self, o: &Rect) -> i64 {
        let w = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let h = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        if w > 0 && h > 0 { w as i64 * h as i64 } else { 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Tile,
    BStack,
    Monocle,
    Grid,
    Centered,
    Float,
}

impl Builtin {
    pub const ALL: [(&'static str, &'static str, Builtin); 6] = [
        ("tile", "[]=", Builtin::Tile),
        ("bstack", "TTT", Builtin::BStack),
        ("monocle", "[M]", Builtin::Monocle),
        ("grid", "[#]", Builtin::Grid),
        ("centered", "|M|", Builtin::Centered),
        ("float", "><>", Builtin::Float),
    ];
}

pub struct Params {
    pub n: usize,
    pub nmaster: usize,
    pub ratio: f32,
}

/// Splits `len` into `n` pieces that add up exactly to `len`.
fn split(start: i32, len: i32, n: usize) -> Vec<(i32, i32)> {
    let n = n.max(1) as i32;
    (0..n)
        .map(|i| {
            let a = start + len * i / n;
            let b = start + len * (i + 1) / n;
            (a, b - a)
        })
        .collect()
}

fn column(area: Rect, n: usize) -> Vec<Rect> {
    split(area.y, area.h, n).into_iter().map(|(y, h)| Rect::new(area.x, y, area.w, h)).collect()
}

fn row(area: Rect, n: usize) -> Vec<Rect> {
    split(area.x, area.w, n).into_iter().map(|(x, w)| Rect::new(x, area.y, w, area.h)).collect()
}

/// Returns `None` for the floating layout (clients keep their own geometry).
pub fn arrange(kind: Builtin, area: Rect, p: &Params) -> Option<Vec<Rect>> {
    let n = p.n;
    if n == 0 {
        return Some(vec![]);
    }
    let nm = p.nmaster.min(n);
    let ratio = p.ratio.clamp(0.05, 0.95);
    Some(match kind {
        Builtin::Float => return None,
        Builtin::Monocle => vec![area; n],
        Builtin::Tile | Builtin::BStack => {
            let horiz = kind == Builtin::Tile;
            if nm == 0 || nm == n {
                return Some(if horiz { column(area, n) } else { row(area, n) });
            }
            let (m, s) = if horiz {
                let mw = (area.w as f32 * ratio) as i32;
                (Rect::new(area.x, area.y, mw, area.h), Rect::new(area.x + mw, area.y, area.w - mw, area.h))
            } else {
                let mh = (area.h as f32 * ratio) as i32;
                (Rect::new(area.x, area.y, area.w, mh), Rect::new(area.x, area.y + mh, area.w, area.h - mh))
            };
            let mut v = if horiz { column(m, nm) } else { row(m, nm) };
            v.extend(if horiz { column(s, n - nm) } else { row(s, n - nm) });
            v
        }
        Builtin::Grid => {
            let cols = (n as f32).sqrt().ceil() as usize;
            let rows = n.div_ceil(cols);
            let mut v = Vec::with_capacity(n);
            for (r, (y, h)) in split(area.y, area.h, rows).into_iter().enumerate() {
                let in_row = if r == rows - 1 { n - cols * (rows - 1) } else { cols };
                for (x, w) in split(area.x, area.w, in_row) {
                    v.push(Rect::new(x, y, w, h));
                }
            }
            v
        }
        Builtin::Centered => {
            let nm = nm.max(1);
            if n <= nm {
                return Some(column(area, n));
            }
            let mw = (area.w as f32 * ratio) as i32;
            let stack = n - nm;
            if stack == 1 {
                // master left, single stack right
                let mut v = column(Rect::new(area.x, area.y, mw, area.h), nm);
                v.push(Rect::new(area.x + mw, area.y, area.w - mw, area.h));
                return Some(v);
            }
            let side = (area.w - mw) / 2;
            let mut v = column(Rect::new(area.x + side, area.y, mw, area.h), nm);
            let left = stack / 2;
            let right = stack - left;
            let lcol = column(Rect::new(area.x, area.y, side, area.h), left);
            let rcol = column(Rect::new(area.x + side + mw, area.y, area.w - side - mw, area.h), right);
            // alternate right/left so new windows fill both sides
            let (mut li, mut ri) = (lcol.into_iter(), rcol.into_iter());
            for i in 0..stack {
                v.push(
                    if i % 2 == 0 { ri.next().or_else(|| li.next()) } else { li.next().or_else(|| ri.next()) }.unwrap(),
                );
            }
            v
        }
    })
}

/// Applies the inner gap: shrink each rect by half the gap on every side
/// that does not touch the outer edge of `area`.
pub fn apply_inner_gap(r: Rect, area: Rect, gap: i32) -> Rect {
    if gap <= 0 {
        return r;
    }
    let h = gap / 2;
    let left = if r.x > area.x { h } else { 0 };
    let top = if r.y > area.y { h } else { 0 };
    let right = if r.x + r.w < area.x + area.w { gap - h } else { 0 };
    let bottom = if r.y + r.h < area.y + area.h { gap - h } else { 0 };
    Rect::new(r.x + left, r.y + top, (r.w - left - right).max(1), (r.h - top - bottom).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covers(area: Rect, rects: &[Rect]) -> bool {
        let total: i64 = rects.iter().map(|r| r.w as i64 * r.h as i64).sum();
        total == area.w as i64 * area.h as i64
    }

    #[test]
    fn covers_whole_monitor_only() {
        let left = Rect::new(0, 0, 1920, 1080);
        let right = Rect::new(1920, 0, 2560, 1440);
        let game = Rect::new(1920, 0, 2560, 1440);
        assert!(game.covers(&right));
        assert!(!game.covers(&left));
        assert!(!Rect::new(1920, 0, 2560, 1400).covers(&right));
    }

    #[test]
    fn layouts_cover_area() {
        let area = Rect::new(10, 20, 1001, 703);
        for n in 1..12 {
            for (_, _, kind) in Builtin::ALL {
                if matches!(kind, Builtin::Float | Builtin::Monocle) {
                    continue;
                }
                let p = Params { n, nmaster: 1, ratio: 0.55 };
                let v = arrange(kind, area, &p).unwrap();
                assert_eq!(v.len(), n, "{kind:?} n={n}");
                assert!(covers(area, &v), "{kind:?} n={n} {v:?}");
                for r in &v {
                    assert!(area.intersect_area(r) == r.w as i64 * r.h as i64);
                }
            }
        }
    }

    #[test]
    fn gaps() {
        let area = Rect::new(0, 0, 100, 100);
        assert_eq!(apply_inner_gap(area, area, 10), area);
        assert_eq!(apply_inner_gap(Rect::new(0, 0, 50, 100), area, 10), Rect::new(0, 0, 45, 100));
    }
}
