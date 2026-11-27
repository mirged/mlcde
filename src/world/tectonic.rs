//! The tectonic solver: plates (windows) may not overlap. Overlapping plates
//! are pushed apart along the axis that needs the smaller move, until nothing
//! overlaps or the iteration budget runs out. Integer-only and deterministic,
//! so the same input always settles the same way.

use crate::layout::Rect;

#[derive(Clone, Copy, Debug)]
pub struct Plate {
    pub id: u32,
    /// Outer rect in world space (borders included).
    pub rect: Rect,
    /// Anchors and plates outside the push radius never move.
    pub fixed: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Minimum empty space between two plates.
    pub gap: i32,
    pub iterations: usize,
}

/// How far `b` must move to clear `a` (plus the gap), or None if they don't
/// collide. Direction is chosen by comparing centres, the axis by the
/// smaller move (x wins ties).
pub fn separation(a: &Rect, b: &Rect, gap: i32) -> Option<(i32, i32)> {
    let right = a.x + a.w + gap - b.x; // move b right by this to clear a
    let left = b.x + b.w + gap - a.x; // move b left by this
    let down = a.y + a.h + gap - b.y;
    let up = b.y + b.h + gap - a.y;
    if right <= 0 || left <= 0 || down <= 0 || up <= 0 {
        return None;
    }
    let mx = if b.x * 2 + b.w >= a.x * 2 + a.w { right } else { -left };
    let my = if b.y * 2 + b.h >= a.y * 2 + a.h { down } else { -up };
    Some(if mx.abs() <= my.abs() { (mx, 0) } else { (0, my) })
}

/// Distance between the edges of two rects (0 when they touch or overlap).
pub fn rect_distance(a: &Rect, b: &Rect) -> i32 {
    let dx = (a.x - (b.x + b.w)).max(b.x - (a.x + a.w)).max(0);
    let dy = (a.y - (b.y + b.h)).max(b.y - (a.y + a.h)).max(0);
    dx.max(dy)
}

fn colliding(plates: &[Plate], gap: i32) -> bool {
    (0..plates.len()).any(|i| {
        (i + 1..plates.len()).any(|j| {
            !(plates[i].fixed && plates[j].fixed) && separation(&plates[i].rect, &plates[j].rect, gap).is_some()
        })
    })
}

/// How far `b` must travel along unit direction `u` (one axis) to clear `a`.
fn clearance(a: &Rect, b: &Rect, u: (i32, i32), gap: i32) -> (i32, i32) {
    match u {
        (1, _) => (a.x + a.w + gap - b.x, 0),
        (-1, _) => (-(b.x + b.w + gap - a.x), 0),
        (_, 1) => (0, a.y + a.h + gap - b.y),
        _ => (0, -(b.y + b.h + gap - a.y)),
    }
}

/// Fallback that always ends with zero overlaps: plates are frozen one by
/// one, nearest to the already-frozen ones first, and each newcomer is pushed
/// away from frozen plates along one direction only (so it can't ping-pong
/// between two of them).
fn ripple(plates: &mut [Plate], gap: i32) {
    let n = plates.len();
    let mut done: Vec<bool> = plates.iter().map(|p| p.fixed).collect();
    if !done.iter().any(|&d| d)
        && let Some(i) = (0..n).min_by_key(|&i| plates[i].id)
    {
        done[i] = true;
    }
    let d2 = |a: (i32, i32), b: (i32, i32)| ((a.0 - b.0) as i64).pow(2) + ((a.1 - b.1) as i64).pow(2);
    while let Some(i) = (0..n).filter(|&i| !done[i]).min_by_key(|&i| {
        let c = plates[i].rect.center();
        let near = (0..n).filter(|&j| done[j]).map(|j| d2(c, plates[j].rect.center())).min().unwrap_or(0);
        (near, plates[i].id)
    }) {
        let mut dir: Option<(i32, i32)> = None;
        for _ in 0..4 * n + 4 {
            let hit =
                (0..n).filter(|&j| done[j]).find(|&j| separation(&plates[j].rect, &plates[i].rect, gap).is_some());
            let Some(j) = hit else { break };
            let (a, b) = (plates[j].rect, plates[i].rect);
            let (dx, dy) = match dir {
                Some(u) => clearance(&a, &b, u, gap),
                None => {
                    let s = separation(&a, &b, gap).unwrap();
                    dir = Some((s.0.signum(), s.1.signum()));
                    s
                }
            };
            plates[i].rect.x += dx;
            plates[i].rect.y += dy;
        }
        done[i] = true;
    }
}

/// Settles `plates` in place: up to `iterations` passes of pairwise pushes
/// (an anchor pushes 100%, two free plates split the move 50/50), then, if
/// anything still overlaps, a ripple pass that guarantees it doesn't.
/// Returns the number of pairwise passes that moved something.
pub fn solve(plates: &mut [Plate], p: &Params) -> usize {
    let passes = pairwise(plates, p);
    if passes == p.iterations && colliding(plates, p.gap) {
        ripple(plates, p.gap);
    }
    passes
}

fn pairwise(plates: &mut [Plate], p: &Params) -> usize {
    let mut order: Vec<usize> = (0..plates.len()).collect();
    order.sort_by_key(|&i| plates[i].id);
    for pass in 0..p.iterations {
        let mut moved = false;
        for ii in 0..order.len() {
            for jj in ii + 1..order.len() {
                let (i, j) = (order[ii], order[jj]);
                let Some((dx, dy)) = separation(&plates[i].rect, &plates[j].rect, p.gap) else { continue };
                // share of the move taken by b (j); a (i) moves the rest the other way
                let (ka, kb) = match (plates[i].fixed, plates[j].fixed) {
                    (true, true) => continue,
                    (true, false) => ((0, 0), (dx, dy)),
                    (false, true) => ((-dx, -dy), (0, 0)),
                    (false, false) => ((-(dx / 2), -(dy / 2)), (dx - dx / 2, dy - dy / 2)),
                };
                plates[i].rect.x += ka.0;
                plates[i].rect.y += ka.1;
                plates[j].rect.x += kb.0;
                plates[j].rect.y += kb.1;
                moved = true;
            }
        }
        if !moved {
            return pass;
        }
    }
    p.iterations
}

/// Finds a free spot of size w×h inside `viewport` (keeping `gap` from its
/// edges and from every plate), closest to the viewport centre.
pub fn find_free_spot(existing: &[Rect], w: i32, h: i32, viewport: Rect, gap: i32) -> Option<Rect> {
    find_free_spot_near(existing, w, h, viewport, viewport.center(), gap)
}

/// Like `find_free_spot`, searching `region` for the spot closest to `center`.
pub fn find_free_spot_near(
    existing: &[Rect],
    w: i32,
    h: i32,
    region: Rect,
    (vcx, vcy): (i32, i32),
    gap: i32,
) -> Option<Rect> {
    let viewport = region;
    let inner = Rect::new(viewport.x + gap, viewport.y + gap, viewport.w - 2 * gap, viewport.h - 2 * gap);
    if w > inner.w || h > inner.h {
        return None;
    }
    let mut xs = vec![inner.x, inner.x + inner.w - w, vcx - w / 2];
    let mut ys = vec![inner.y, inner.y + inner.h - h, vcy - h / 2];
    for e in existing {
        xs.extend([e.x + e.w + gap, e.x - gap - w, e.x, e.x + e.w - w]);
        ys.extend([e.y + e.h + gap, e.y - gap - h, e.y, e.y + e.h - h]);
    }
    xs.retain(|&x| x >= inner.x && x + w <= inner.x + inner.w);
    ys.retain(|&y| y >= inner.y && y + h <= inner.y + inner.h);
    xs.sort_unstable();
    xs.dedup();
    ys.sort_unstable();
    ys.dedup();
    let mut best: Option<(i64, Rect)> = None;
    for &y in &ys {
        for &x in &xs {
            let r = Rect::new(x, y, w, h);
            if existing.iter().any(|e| separation(e, &r, gap).is_some()) {
                continue;
            }
            let (cx, cy) = r.center();
            let d = ((cx - vcx) as i64).pow(2) + ((cy - vcy) as i64).pow(2);
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, r));
            }
        }
    }
    best.map(|(_, r)| r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: Params = Params { gap: 10, iterations: 16 };

    fn plate(id: u32, x: i32, y: i32, w: i32, h: i32, fixed: bool) -> Plate {
        Plate { id, rect: Rect::new(x, y, w, h), fixed }
    }

    fn no_overlaps(ps: &[Plate], gap: i32) -> bool {
        (0..ps.len()).all(|i| (i + 1..ps.len()).all(|j| separation(&ps[i].rect, &ps[j].rect, gap).is_none()))
    }

    #[test]
    fn separation_picks_short_axis_and_direction() {
        let a = Rect::new(0, 0, 100, 100);
        // b overlaps a's right edge by 20 (plus 10 gap); y overlap is much larger
        assert_eq!(separation(&a, &Rect::new(80, 10, 100, 100), 10), Some((30, 0)));
        // b sits up-left: pushed up
        assert_eq!(separation(&a, &Rect::new(-50, -95, 100, 100), 10), Some((0, -15)));
        // within the gap counts as a collision, beyond it doesn't
        assert_eq!(separation(&a, &Rect::new(105, 0, 50, 50), 10), Some((5, 0)));
        assert_eq!(separation(&a, &Rect::new(110, 0, 50, 50), 10), None);
    }

    #[test]
    fn anchor_never_moves() {
        let mut ps = [plate(1, 0, 0, 400, 300, false), plate(2, 100, 50, 400, 300, true)];
        solve(&mut ps, &P);
        assert_eq!(ps[1].rect, Rect::new(100, 50, 400, 300));
        assert!(no_overlaps(&ps, 10));
    }

    #[test]
    fn free_plates_split_the_move() {
        let mut ps = [plate(1, 0, 0, 100, 100, false), plate(2, 50, 0, 100, 100, false)];
        solve(&mut ps, &P);
        assert_eq!(ps[0].rect.x, -30);
        assert_eq!(ps[1].rect.x, 80);
    }

    #[test]
    fn push_cascades_through_a_row() {
        // a new anchor dropped onto the first of three touching windows
        let mut ps = [
            plate(1, 0, 0, 200, 200, false),
            plate(2, 210, 0, 200, 200, false),
            plate(3, 420, 0, 200, 200, false),
            plate(9, -100, 0, 200, 200, true),
        ];
        solve(&mut ps, &P);
        assert_eq!(ps[3].rect.x, -100);
        assert!(no_overlaps(&ps, 10), "{ps:?}");
    }

    #[test]
    fn settles_a_pile() {
        let mut ps: Vec<Plate> =
            (0..12).map(|i| plate(i, (i as i32 * 37) % 200, (i as i32 * 53) % 150, 300, 200, i == 0)).collect();
        solve(&mut ps, &Params { gap: 16, iterations: 16 });
        assert!(no_overlaps(&ps, 16), "{ps:?}");
        assert_eq!(ps[0].rect, Rect::new(0, 0, 300, 200));
    }

    #[test]
    fn always_ends_without_overlaps() {
        // pseudo-random piles, with and without anchors, tiny budgets
        let mut seed = 12345u32;
        let mut rnd = |m: i32| {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            ((seed >> 8) % m as u32) as i32
        };
        for case in 0..200 {
            let n = 2 + rnd(20) as u32;
            let mut ps: Vec<Plate> = (0..n)
                .map(|i| plate(i, rnd(800), rnd(600), 50 + rnd(500), 50 + rnd(400), case % 3 == 0 && i == 0))
                .collect();
            let before: Vec<Rect> = ps.iter().map(|p| p.rect).collect();
            solve(&mut ps, &Params { gap: 8, iterations: 1 + (case % 4) as usize });
            assert!(no_overlaps(&ps, 8), "case {case}: {ps:?}");
            for (p, b) in ps.iter().zip(&before) {
                assert_eq!((p.rect.w, p.rect.h), (b.w, b.h), "sizes never change");
                if p.fixed {
                    assert_eq!(p.rect, *b);
                }
            }
        }
    }

    #[test]
    fn deterministic() {
        let mk = || (0..8).map(|i| plate(i, i as i32 * 13, i as i32 * 7, 250, 180, false)).collect::<Vec<_>>();
        let (mut a, mut b) = (mk(), mk());
        solve(&mut a, &P);
        solve(&mut b, &P);
        assert!(a.iter().zip(&b).all(|(x, y)| x.rect == y.rect));
    }

    #[test]
    fn free_spot_prefers_centre_then_neighbours() {
        let vp = Rect::new(0, 0, 1000, 800);
        assert_eq!(find_free_spot(&[], 200, 100, vp, 10), Some(Rect::new(400, 350, 200, 100)));
        let taken = [Rect::new(300, 200, 400, 400)];
        let r = find_free_spot(&taken, 200, 100, vp, 10).unwrap();
        assert!(separation(&taken[0], &r, 10).is_none());
        assert!(r.x >= 10 && r.y >= 10 && r.x + r.w <= 990 && r.y + r.h <= 790);
        // nothing fits
        assert_eq!(find_free_spot(&[Rect::new(0, 0, 1000, 800)], 200, 100, vp, 10), None);
        assert_eq!(find_free_spot(&[], 2000, 100, vp, 10), None);
        // a full view: the nearest spot just outside it
        let wide = Rect::new(-1000, -800, 3000, 2400);
        let r = find_free_spot_near(&[Rect::new(0, 0, 1000, 800)], 200, 100, wide, vp.center(), 10).unwrap();
        assert!(separation(&Rect::new(0, 0, 1000, 800), &r, 10).is_none());
        assert!(r.y == 810 || r.y + r.h == -10 || r.x == 1010 || r.x + r.w == -10, "{r:?}");
    }

    #[test]
    fn distance() {
        let a = Rect::new(0, 0, 10, 10);
        assert_eq!(rect_distance(&a, &Rect::new(5, 5, 10, 10)), 0);
        assert_eq!(rect_distance(&a, &Rect::new(30, 0, 10, 10)), 20);
        assert_eq!(rect_distance(&a, &Rect::new(-40, 15, 10, 10)), 30);
    }
}
