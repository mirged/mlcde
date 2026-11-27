//! The spatial model: an unbounded world plane, the camera sliding over it,
//! and named camera bookmarks ("districts").
//!
//! World space is i32 and never clamped. Screen (root window) space is
//! `world - camera`. With several monitors all of them share the one camera
//! (a "unified rig"): they are panes of the same glass, offset by their RandR
//! position.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::anim::Tween;

#[derive(Clone, Debug, Default)]
pub struct Camera {
    /// Where the camera is going (or is).
    pub target: (f64, f64),
    pub tween: Option<Tween>,
}

impl Camera {
    pub fn shown(&self, now: Instant) -> (f64, f64) {
        match &self.tween {
            Some(t) => t.at(now),
            None => self.target,
        }
    }

    /// The integer offset to subtract from world coordinates right now.
    pub fn offset(&self, now: Instant) -> (i32, i32) {
        let (x, y) = self.shown(now);
        (x.round() as i32, y.round() as i32)
    }

    pub fn target_i(&self) -> (i32, i32) {
        (self.target.0.round() as i32, self.target.1.round() as i32)
    }

    /// Moves the camera, continuing smoothly from wherever it is shown now.
    pub fn go(&mut self, to: (f64, f64), dur: Duration, now: Instant) {
        let from = self.shown(now);
        self.target = to;
        self.tween = (!dur.is_zero() && from != to).then(|| Tween::new(from, to, dur, now));
    }

    pub fn animating(&self, now: Instant) -> bool {
        self.tween.as_ref().is_some_and(|t| !t.done(now))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub x: i32,
    pub y: i32,
    pub name: String,
}

#[derive(Debug, Default)]
pub struct World {
    pub camera: Camera,
    pub bookmarks: BTreeMap<u32, Bookmark>,
    /// The bookmark the camera was last sent to, while it stays there.
    pub at_bookmark: Option<u32>,
}

impl World {
    pub fn new() -> World {
        let mut w = World::default();
        w.bookmarks.insert(1, Bookmark { x: 0, y: 0, name: "origin".into() });
        w
    }

    /// Text form stored in the `_MLCDE_WORLD` root property across restarts.
    pub fn serialize(&self) -> String {
        let (x, y) = self.camera.target_i();
        let mut s = format!("cam {x} {y}\n");
        for (n, b) in &self.bookmarks {
            s += &format!("bm {n} {} {} {}\n", b.x, b.y, b.name.replace('\n', " "));
        }
        s
    }

    pub fn deserialize(&mut self, s: &str) {
        let mut bookmarks = BTreeMap::new();
        for line in s.lines() {
            let mut it = line.splitn(5, ' ');
            match it.next() {
                Some("cam") => {
                    let x = it.next().and_then(|v| v.parse().ok());
                    let y = it.next().and_then(|v| v.parse().ok());
                    if let (Some(x), Some(y)) = (x, y) {
                        self.camera = Camera { target: (x, y), tween: None };
                    }
                }
                Some("bm") => {
                    let n = it.next().and_then(|v| v.parse::<u32>().ok());
                    let x = it.next().and_then(|v| v.parse::<i32>().ok());
                    let y = it.next().and_then(|v| v.parse::<i32>().ok());
                    let name = it.next().unwrap_or("").to_string();
                    if let (Some(n), Some(x), Some(y)) = (n, x, y) {
                        bookmarks.insert(n, Bookmark { x, y, name });
                    }
                }
                _ => {}
            }
        }
        if !bookmarks.is_empty() {
            self.bookmarks = bookmarks;
        }
    }
}

/// One of 8 compass arrows pointing from (0,0) towards (dx, dy) (screen axes: +y is down).
pub fn arrow(dx: i32, dy: i32) -> &'static str {
    if dx == 0 && dy == 0 {
        return "·";
    }
    const ARROWS: [&str; 8] = ["→", "↘", "↓", "↙", "←", "↖", "↑", "↗"];
    let a = (dy as f64).atan2(dx as f64); // -pi..pi, 0 = east, +pi/2 = south
    let i = ((a / std::f64::consts::FRAC_PI_4).round() as i32).rem_euclid(8) as usize;
    ARROWS[i]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut w = World::new();
        w.camera.target = (1240.0, -320.0);
        w.bookmarks.insert(3, Bookmark { x: 5000, y: -10, name: "comms swamp".into() });
        let mut back = World::new();
        back.deserialize(&w.serialize());
        assert_eq!(back.camera.target, (1240.0, -320.0));
        assert_eq!(back.bookmarks, w.bookmarks);
    }

    #[test]
    fn camera_retargets_smoothly() {
        let t0 = Instant::now();
        let mut c = Camera::default();
        c.go((100.0, 0.0), Duration::from_millis(100), t0);
        assert!(c.animating(t0));
        let mid = c.shown(t0 + Duration::from_millis(50));
        c.go((200.0, 0.0), Duration::from_millis(100), t0 + Duration::from_millis(50));
        assert_eq!(c.shown(t0 + Duration::from_millis(50)), mid);
        assert_eq!(c.shown(t0 + Duration::from_secs(1)), (200.0, 0.0));
        c.go((0.0, 0.0), Duration::ZERO, t0);
        assert!(!c.animating(t0));
        assert_eq!(c.offset(t0), (0, 0));
    }

    #[test]
    fn arrows() {
        assert_eq!(arrow(10, 0), "→");
        assert_eq!(arrow(0, 10), "↓");
        assert_eq!(arrow(-10, -10), "↖");
        assert_eq!(arrow(10, -9), "↗");
        assert_eq!(arrow(0, 0), "·");
    }
}
