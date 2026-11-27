//! Tiny easing queue for camera pans and plate slides.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct Tween {
    pub from: (f64, f64),
    pub to: (f64, f64),
    pub start: Instant,
    pub dur: Duration,
}

pub fn ease_out_cubic(t: f64) -> f64 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

impl Tween {
    pub fn new(from: (f64, f64), to: (f64, f64), dur: Duration, now: Instant) -> Tween {
        Tween { from, to, start: now, dur }
    }

    fn progress(&self, now: Instant) -> f64 {
        if self.dur.is_zero() {
            return 1.0;
        }
        now.saturating_duration_since(self.start).as_secs_f64() / self.dur.as_secs_f64()
    }

    pub fn at(&self, now: Instant) -> (f64, f64) {
        let k = ease_out_cubic(self.progress(now));
        (self.from.0 + (self.to.0 - self.from.0) * k, self.from.1 + (self.to.1 - self.from.1) * k)
    }

    pub fn done(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_from_start_to_end() {
        let t0 = Instant::now();
        let tw = Tween::new((0.0, 0.0), (100.0, -50.0), Duration::from_millis(100), t0);
        assert_eq!(tw.at(t0), (0.0, 0.0));
        let mid = tw.at(t0 + Duration::from_millis(50));
        assert!(mid.0 > 50.0 && mid.0 < 100.0, "ease-out is ahead of linear: {mid:?}");
        assert_eq!(tw.at(t0 + Duration::from_millis(200)), (100.0, -50.0));
        assert!(tw.done(t0 + Duration::from_millis(100)));
        assert!(!tw.done(t0 + Duration::from_millis(99)));
    }
}
