//! Main-loop latency probe (#42).
//!
//! Every handler the main loop runs goes through `app::guarded`, which
//! times it here. At the end of a turn the turn's busy time (not the time
//! spent waiting in poll) is recorded with its slowest step, so a report like
//! "laggy while a game runs" turns into numbers: is mlcde slow (a Lua hook,
//! a synchronous screenshot, layout), or is the X server or GPU behind?
//!
//! Costs two `Instant::now()` per handler and a few additions per turn;
//! labels are only built for the slowest step of a turn.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Histogram bucket upper bounds, in milliseconds (the last is open).
pub const BUCKETS: [u64; 6] = [1, 4, 16, 50, 100, 250];
/// A turn this slow is kept in the recent list (and logged).
pub const SLOW: Duration = Duration::from_millis(50);
/// A turn this slow goes to telemetry as a `stall`.
pub const STALL: Duration = Duration::from_millis(100);
const MINUTES: usize = 60;
const RECENT: usize = 20;

#[derive(Clone)]
pub struct Minute {
    pub start: Instant,
    pub turns: u64,
    pub busy: Duration,
    pub worst: Duration,
    pub what: String,
}

#[derive(Clone)]
pub struct Slow {
    pub at: Instant,
    pub took: Duration,
    pub what: String,
    pub step: Duration,
}

pub struct Probe {
    pub since: Instant,
    pub turns: u64,
    pub busy: Duration,
    pub hist: [u64; BUCKETS.len() + 1],
    pub worst: Option<Slow>,
    /// Oldest first; the last one is the current minute.
    pub minutes: VecDeque<Minute>,
    pub recent: VecDeque<Slow>,
    /// The slowest step of the turn in progress.
    step: Duration,
    step_what: String,
}

impl Default for Probe {
    fn default() -> Probe {
        Probe {
            since: Instant::now(),
            turns: 0,
            busy: Duration::ZERO,
            hist: [0; BUCKETS.len() + 1],
            worst: None,
            minutes: VecDeque::new(),
            recent: VecDeque::new(),
            step: Duration::ZERO,
            step_what: String::new(),
        }
    }
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::new(Probe::default());
}

/// Records one step of the current turn. `what` is only called if this is
/// the slowest step so far.
pub fn step(took: Duration, what: impl FnOnce() -> String) {
    PROBE.with(|p| {
        let mut p = p.borrow_mut();
        if took > p.step {
            p.step = took;
            p.step_what = what();
        }
    });
}

/// Ends a turn that kept the WM busy for `took`. Returns the slowest step
/// if the turn was slow (for the log and telemetry).
pub fn end_turn(took: Duration) -> Option<(String, Duration)> {
    PROBE.with(|p| p.borrow_mut().end_turn(took, Instant::now()))
}

impl Probe {
    fn end_turn(&mut self, took: Duration, now: Instant) -> Option<(String, Duration)> {
        let step = std::mem::take(&mut self.step);
        let what = std::mem::take(&mut self.step_what);
        let what = if what.is_empty() { "the main loop".to_string() } else { what };
        self.turns += 1;
        self.busy += took;
        let ms = took.as_millis() as u64;
        let b = BUCKETS.iter().position(|&u| ms < u).unwrap_or(BUCKETS.len());
        self.hist[b] += 1;
        if self.minutes.back().is_none_or(|m| now.duration_since(m.start) >= Duration::from_secs(60)) {
            if self.minutes.len() == MINUTES {
                self.minutes.pop_front();
            }
            self.minutes.push_back(Minute {
                start: now,
                turns: 0,
                busy: Duration::ZERO,
                worst: Duration::ZERO,
                what: String::new(),
            });
        }
        if let Some(m) = self.minutes.back_mut() {
            m.turns += 1;
            m.busy += took;
            if took > m.worst {
                m.worst = took;
                m.what = what.clone();
            }
        }
        let slow = Slow { at: now, took, what: what.clone(), step };
        if self.worst.as_ref().is_none_or(|w| took > w.took) {
            self.worst = Some(slow.clone());
        }
        if took < SLOW {
            return None;
        }
        if self.recent.len() == RECENT {
            self.recent.pop_front();
        }
        self.recent.push_back(slow);
        Some((what, step))
    }
}

/// A copy of the numbers, for `de.debug.stats()`.
pub fn snapshot() -> Probe {
    PROBE.with(|p| {
        let p = p.borrow();
        Probe {
            since: p.since,
            turns: p.turns,
            busy: p.busy,
            hist: p.hist,
            worst: p.worst.clone(),
            minutes: p.minutes.clone(),
            recent: p.recent.clone(),
            step: Duration::ZERO,
            step_what: String::new(),
        }
    })
}

pub fn reset() {
    PROBE.with(|p| *p.borrow_mut() = Probe::default());
}

pub fn bucket_name(i: usize) -> String {
    match i {
        0 => format!("<{}ms", BUCKETS[0]),
        i if i < BUCKETS.len() => format!("{}-{}ms", BUCKETS[i - 1], BUCKETS[i]),
        _ => format!(">={}ms", BUCKETS[BUCKETS.len() - 1]),
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// A readable report, for `mlcde stats`.
pub fn report() -> String {
    let p = snapshot();
    let now = Instant::now();
    let up = now.duration_since(p.since).as_secs();
    let mut s = format!(
        "main loop: {} turns in {}h{:02}m{:02}s, busy {} total ({} per turn)\n",
        p.turns,
        up / 3600,
        up / 60 % 60,
        up % 60,
        ms(p.busy),
        ms(p.busy.checked_div(p.turns.max(1) as u32).unwrap_or_default()),
    );
    s += "turn times:";
    for (i, n) in p.hist.iter().enumerate() {
        s += &format!("  {} {n}", bucket_name(i));
    }
    s += "\n";
    if let Some(w) = &p.worst {
        s += &format!(
            "worst: {} ({}s ago), slowest step {} took {}\n",
            ms(w.took),
            now.duration_since(w.at).as_secs(),
            w.what,
            ms(w.step)
        );
    }
    s += "worst turn per minute (newest first):\n";
    for m in p.minutes.iter().rev().take(10) {
        s += &format!(
            "  {:>4} min ago  {:>9}  {:>6} turns  {}\n",
            now.duration_since(m.start).as_secs() / 60,
            ms(m.worst),
            m.turns,
            m.what
        );
    }
    if !p.recent.is_empty() {
        s += &format!("slow turns (>= {} ms, newest first):\n", SLOW.as_millis());
        for r in p.recent.iter().rev() {
            s += &format!(
                "  {:>6}s ago  {:>9}  {} ({})\n",
                now.duration_since(r.at).as_secs(),
                ms(r.took),
                r.what,
                ms(r.step)
            );
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_turns_minutes_and_slow_steps() {
        let mut p = Probe::default();
        let t0 = Instant::now();
        p.step = Duration::from_millis(70);
        p.step_what = "hook focus".into();
        let slow = p.end_turn(Duration::from_millis(80), t0);
        assert_eq!(slow, Some(("hook focus".to_string(), Duration::from_millis(70))));
        assert!(p.end_turn(Duration::from_micros(300), t0 + Duration::from_secs(1)).is_none());
        // a new minute starts a new window
        p.end_turn(Duration::from_millis(3), t0 + Duration::from_secs(61));
        assert_eq!(p.turns, 3);
        assert_eq!(p.hist[0], 1); // < 1 ms
        assert_eq!(p.hist[1], 1); // 1-4 ms
        assert_eq!(p.hist[4], 1); // 50-100 ms
        assert_eq!(p.minutes.len(), 2);
        assert_eq!(p.minutes[0].worst, Duration::from_millis(80));
        assert_eq!(p.minutes[0].what, "hook focus");
        assert_eq!(p.minutes[1].what, "the main loop");
        assert_eq!(p.recent.len(), 1);
        assert_eq!(p.worst.as_ref().map(|w| w.took), Some(Duration::from_millis(80)));
    }
}
