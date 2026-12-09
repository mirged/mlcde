//! Flight recorder: appends focus and "WM tax" events to a CSV file so that
//! classic (workspaces + tiling) and tectonic mode can be compared on real
//! use. `mlcde telemetry-report` turns the file into the comparison.
//!
//! Only window ids and action names are recorded, never titles or classes.
//!
//! Columns: `ts_ms,event,mode,client,value,detail`
//! - `mode_start`        detail = mode
//! - `focus_change`      client = window that lost focus, value = its dwell (ms), detail = new window
//! - `thrash_event`      value = number of short focus dwells in a row
//! - `wm_tax`            detail = pan | jump | move | resize | swap | workspace_switch | layout | tectonic_settle
//! - `tectonic_shift`    client = window pushed by the solver, value = distance (px)
//! - `rescue_event`      client = window the user went back to, value = ms since it was pushed
//! - `session_end`

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HEADER: &str = "ts_ms,event,mode,client,value,detail\n";
/// A focus that lasts less than this counts as "hunting".
const SHORT_DWELL: Duration = Duration::from_millis(2500);
const THRASH_RUN: u32 = 3;
/// Going back to a pushed window within this time is a rescue.
const RESCUE_WINDOW: Duration = Duration::from_secs(10);
/// Gaps between events longer than this are idle time, not use.
const IDLE_GAP_MS: u64 = 5 * 60 * 1000;
/// The file is moved to `<name>.1` (replacing the previous one) past this size.
const MAX_SIZE: u64 = 10 << 20;

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local").join("share"));
    base.join("mlcde").join("telemetry.csv")
}

/// Opens the file for appending (writing the header to a new one) and sets
/// `size` to its length.
fn open(path: &std::path::Path, size: &mut u64) -> std::io::Result<File> {
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    *size = f.metadata().map(|m| m.len()).unwrap_or(0);
    if *size == 0 {
        f.write_all(HEADER.as_bytes())?;
        *size = HEADER.len() as u64;
    }
    Ok(f)
}

#[derive(Default)]
pub struct Telemetry {
    out: Option<File>,
    path: Option<PathBuf>,
    mode: &'static str,
    last_focus: Option<(u32, Instant)>,
    short_run: u32,
    shifts: HashMap<u32, Instant>,
    /// Set while the WM rearranges on its own (mode switch): those pushes aren't the solver fighting the user.
    pub muted: bool,
    /// Bytes in the current file, for rotation.
    size: u64,
    /// Why recording stopped, until the WM has reported it (once).
    error: Option<String>,
    /// While set, lines are kept in memory instead of written (game mode, #41).
    pub hold: bool,
    held: Vec<u8>,
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

impl Telemetry {
    /// Opens (or closes) the recorder to match the config. Logs `mode_start`
    /// when recording starts or the mode changes.
    pub fn sync(&mut self, enabled: bool, path: Option<&str>, mode: &'static str) -> Result<(), String> {
        if !enabled {
            if self.out.is_some() {
                self.write("session_end", 0, 0, "");
                self.flush();
            }
            self.out = None;
            self.path = None;
            return Ok(());
        }
        let path = path.map(PathBuf::from).unwrap_or_else(default_path);
        if self.out.is_none() || self.path.as_ref() != Some(&path) {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("telemetry: {}: {e}", dir.display()))?;
            }
            self.out = Some(open(&path, &mut self.size).map_err(|e| format!("telemetry: {}: {e}", path.display()))?);
            self.path = Some(path);
            self.mode = "";
        }
        if self.mode != mode {
            self.mode = mode;
            self.last_focus = None;
            self.short_run = 0;
            self.shifts.clear();
            self.write("mode_start", 0, 0, mode);
        }
        Ok(())
    }

    fn write(&mut self, event: &str, client: u32, value: u64, detail: &str) {
        if self.out.is_none() {
            return;
        }
        let line = format!("{},{event},{},{client},{value},{detail}\n", now_ms(), self.mode);
        self.held.extend_from_slice(line.as_bytes());
        if !self.hold {
            self.flush();
        }
    }

    /// A main-loop turn that kept the WM busy for `ms` (#42).
    pub fn stall(&mut self, ms: u64, what: &str) {
        let what: String = what.chars().map(|c| if c == ',' || c == '\n' { ' ' } else { c }).collect();
        self.write("stall", 0, ms, &what);
    }

    /// Writes the lines kept while `hold` was set (and any pending ones).
    pub fn flush(&mut self) {
        if self.held.is_empty() {
            return;
        }
        if self.size + self.held.len() as u64 > MAX_SIZE
            && let Some(p) = self.path.clone()
        {
            self.out = None;
            let mut old = p.clone().into_os_string();
            old.push(".1");
            let r = std::fs::rename(&p, &old).and_then(|_| open(&p, &mut self.size));
            match r {
                Ok(f) => self.out = Some(f),
                Err(e) => return self.fail(format!("telemetry: rotating {}: {e}", p.display())),
            }
        }
        let Some(f) = self.out.as_mut() else { return };
        let buf = std::mem::take(&mut self.held);
        match f.write_all(&buf) {
            Ok(()) => self.size += buf.len() as u64,
            Err(e) => {
                let p = self.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                self.fail(format!("telemetry stopped: writing {p}: {e}"));
            }
        }
    }

    fn fail(&mut self, msg: String) {
        self.out = None;
        self.held.clear();
        self.error = Some(msg);
    }

    /// Why recording stopped, once.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }

    pub fn recording(&self) -> bool {
        self.out.is_some()
    }

    pub fn focus(&mut self, new: Option<u32>) {
        if self.out.is_none() {
            return;
        }
        let now = Instant::now();
        let new = new.unwrap_or(0);
        if let Some((old, since)) = self.last_focus {
            if old == new {
                return;
            }
            let dwell = now.duration_since(since);
            self.write("focus_change", old, dwell.as_millis() as u64, &new.to_string());
            if dwell < SHORT_DWELL && old != 0 {
                self.short_run += 1;
                if self.short_run == THRASH_RUN {
                    self.write("thrash_event", 0, THRASH_RUN as u64, "");
                }
            } else {
                self.short_run = 0;
            }
        }
        self.last_focus = Some((new, now));
    }

    pub fn tax(&mut self, action: &str) {
        self.write("wm_tax", 0, 0, action);
    }

    pub fn shift(&mut self, client: u32, dist: u64) {
        if self.out.is_some() && !self.muted {
            self.shifts.insert(client, Instant::now());
            self.write("tectonic_shift", client, dist, "");
        }
    }

    /// The user deliberately went back to `client` (moved it, or panned to it).
    pub fn rescue_check(&mut self, client: u32) {
        if let Some(at) = self.shifts.remove(&client) {
            let ago = at.elapsed();
            if ago <= RESCUE_WINDOW {
                self.write("rescue_event", client, ago.as_millis() as u64, "");
            }
        }
    }

    pub fn end(&mut self) {
        self.write("session_end", 0, 0, "");
        self.flush();
    }
}

// ----------------------------------------------------------------------
// Report

#[derive(Default)]
struct Stats {
    active_ms: u64,
    days: std::collections::BTreeSet<u64>,
    thrash: u64,
    tax: u64,
    shifts: u64,
    rescues: u64,
    dwells: Vec<u64>,
    tax_by: std::collections::BTreeMap<String, u64>,
}

impl Stats {
    fn hours(&self) -> f64 {
        self.active_ms as f64 / 3_600_000.0
    }
    fn per_hour(&self, n: u64) -> Option<f64> {
        (self.active_ms > 0).then(|| n as f64 / self.hours())
    }
    fn median_dwell(&mut self) -> Option<f64> {
        if self.dwells.is_empty() {
            return None;
        }
        self.dwells.sort_unstable();
        Some(self.dwells[self.dwells.len() / 2] as f64 / 1000.0)
    }
    fn rescue_rate(&self) -> Option<f64> {
        (self.shifts > 0).then_some(self.rescues as f64 / self.shifts as f64)
    }
}

pub fn report(path: Option<PathBuf>) -> Result<String, String> {
    let path = path.unwrap_or_else(default_path);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut stats: [Stats; 2] = Default::default();
    let idx = |m: &str| match m {
        "classic" => Some(0),
        "tectonic" => Some(1),
        _ => None,
    };
    let mut last: Option<(u64, usize)> = None;
    for line in text.lines().skip_while(|l| l.starts_with("ts_ms")) {
        let f: Vec<&str> = line.splitn(6, ',').collect();
        if f.len() < 6 {
            continue;
        }
        let (Ok(ts), Some(mi)) = (f[0].parse::<u64>(), idx(f[2])) else { continue };
        let value: u64 = f[4].parse().unwrap_or(0);
        let s = &mut stats[mi];
        if let Some((prev, pm)) = last
            && pm == mi
            && f[1] != "mode_start"
            && ts >= prev
        {
            s.active_ms += (ts - prev).min(IDLE_GAP_MS);
        }
        last = if f[1] == "session_end" { None } else { Some((ts, mi)) };
        s.days.insert(ts / 86_400_000);
        match f[1] {
            "focus_change" if value > 0 => s.dwells.push(value),
            "thrash_event" => s.thrash += 1,
            "wm_tax" => {
                s.tax += 1;
                *s.tax_by.entry(f[5].to_string()).or_default() += 1;
            }
            "tectonic_shift" => s.shifts += 1,
            "rescue_event" => s.rescues += 1,
            _ => {}
        }
    }

    let fmt = |v: Option<f64>, unit: &str| v.map(|v| format!("{v:.2}{unit}")).unwrap_or_else(|| "-".into());
    let [mut c, mut t] = stats;
    let (cd, td) = (c.median_dwell(), t.median_dwell());
    let mut out = format!("telemetry: {}\n\n", path.display());
    out += &format!("{:<22}{:>14}{:>14}\n", "", "classic", "tectonic");
    let row = |name: &str, a: String, b: String| format!("{name:<22}{a:>14}{b:>14}\n");
    out += &row("days with data", c.days.len().to_string(), t.days.len().to_string());
    out += &row("active hours", format!("{:.2}", c.hours()), format!("{:.2}", t.hours()));
    out += &row("thrash events / hr", fmt(c.per_hour(c.thrash), ""), fmt(t.per_hour(t.thrash), ""));
    out += &row("wm tax / hr", fmt(c.per_hour(c.tax), ""), fmt(t.per_hour(t.tax), ""));
    out += &row("median dwell", fmt(cd, "s"), fmt(td, "s"));
    out += &row("tectonic shifts", c.shifts.to_string(), t.shifts.to_string());
    out += &row("rescue rate", "-".into(), fmt(t.rescue_rate().map(|r| r * 100.0), "%"));
    for (name, s) in [("classic", &c), ("tectonic", &t)] {
        if !s.tax_by.is_empty() {
            let parts: Vec<String> = s.tax_by.iter().map(|(k, v)| format!("{k} {v}")).collect();
            out += &format!("\n{name} tax: {}", parts.join(", "));
        }
    }
    out += "\n\nsuccess criteria (tectonic vs classic):\n";
    let verdict = |ok: Option<bool>| match ok {
        Some(true) => "pass",
        Some(false) => "FAIL",
        None => "not enough data",
    };
    let both = |a: Option<f64>, b: Option<f64>, f: fn(f64, f64) -> bool| a.zip(b).map(|(a, b)| f(a, b));
    out += &format!(
        "  1. thrash/hr lower        {}\n",
        verdict(both(c.per_hour(c.thrash), t.per_hour(t.thrash), |c, t| t < c || (t == 0.0 && c == 0.0)))
    );
    out += &format!(
        "  2. wm tax/hr equal/lower  {}\n",
        verdict(both(c.per_hour(c.tax), t.per_hour(t.tax), |c, t| t <= c))
    );
    out += &format!("  3. rescue rate < 10%     {}\n", verdict(t.rescue_rate().map(|r| r < 0.10)));
    out += &format!("  4. median dwell >=       {}\n", verdict(both(cd, td, |c, t| t >= c)));
    if c.days.len() < 5 || t.days.len() < 5 {
        out += "\n(the plan calls for 5+ days in each mode before drawing conclusions)\n";
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_holds_and_reports_failure() {
        let dir = std::env::temp_dir().join(format!("mlcde-telemetry-rot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.csv");
        let mut t = Telemetry::default();
        t.sync(true, p.to_str(), "classic").unwrap();
        // held lines aren't written until flushed
        t.hold = true;
        t.tax("pan");
        let before = std::fs::metadata(&p).unwrap().len();
        t.hold = false;
        t.flush();
        assert!(std::fs::metadata(&p).unwrap().len() > before);
        // past MAX_SIZE the file moves to t.csv.1 and a new one starts with the header
        let detail = "x".repeat(4000);
        for _ in 0..(MAX_SIZE / 4000 + 2) {
            t.write("wm_tax", 0, 0, &detail);
        }
        let old = dir.join("t.csv.1");
        assert!(std::fs::metadata(&old).unwrap().len() <= MAX_SIZE);
        assert!(std::fs::read_to_string(&p).unwrap().starts_with(HEADER));
        assert!(t.take_error().is_none());
        // a write error stops recording and is reported once
        t.out = Some(File::open("/dev/null").unwrap()); // read-only: writes fail
        t.tax("pan");
        assert!(t.take_error().is_some_and(|e| e.contains("telemetry stopped")));
        assert!(t.take_error().is_none() && !t.recording());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_counts_events() {
        let dir = std::env::temp_dir().join(format!("mlcde-telemetry-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("t.csv");
        let csv = "ts_ms,event,mode,client,value,detail\n\
            1000,mode_start,classic,0,0,classic\n\
            2000,focus_change,classic,5,1000,6\n\
            3000,wm_tax,classic,0,0,workspace_switch\n\
            4000,thrash_event,classic,0,3,\n\
            5000,session_end,classic,0,0,\n\
            9000,mode_start,tectonic,0,0,tectonic\n\
            10000,tectonic_shift,tectonic,7,40,\n\
            11000,rescue_event,tectonic,7,1000,\n\
            12000,focus_change,tectonic,7,3000,8\n";
        std::fs::write(&p, csv).unwrap();
        let r = report(Some(p)).unwrap();
        assert!(r.contains("classic tax: workspace_switch 1"), "{r}");
        assert!(r.contains("100.00%"), "{r}");
        assert!(r.contains("3.00s"), "{r}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
