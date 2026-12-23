//! The GL compositor in a child process (#38, #35).
//!
//! A crash in the GPU driver (a segfault in libGL on the compositor thread,
//! #35) used to take the whole WM, and so the X session, with it. Now the WM
//! re-executes itself as `mlcde compositor-child`, and the child runs the
//! compositor thread ([`Handle`]) exactly as the WM used to. If the child
//! dies, its X connections close and the server un-redirects every window by
//! itself: the screen keeps working, just uncomposited, and the WM restarts
//! the compositor with a growing delay (and gives up after a few crashes).
//!
//! The protocol is a few lines over two pipes:
//!
//! * child → WM (its stdout): `ok RENDERER` or `err MESSAGE` once GL setup
//!   finished, then `frames N` about once a second while painting.
//! * WM → child (its stdin): closing it means stop. The child also stops if
//!   the WM dies, since that closes the pipe too (and PR_SET_PDEATHSIG
//!   covers a child stuck in the driver).
//!
//! GL setup happens in the child while the WM keeps running: nothing on the
//! WM's main thread waits for the driver.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::RawFd;
use std::process::{ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::compositor::{Handle, Options};
use crate::wm::Core;

/// How long GL setup in the child may take.
const SETUP_WAIT: Duration = Duration::from_secs(10);
/// How long a stopped child gets to let go of the screen before SIGKILL.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Crashes within this window count towards giving up.
const CRASH_WINDOW: Duration = Duration::from_secs(600);
const MAX_CRASHES: usize = 5;

#[derive(Default)]
struct Shared {
    /// The first line: Ok(renderer) or Err(setup error).
    setup: Mutex<Option<Result<String, String>>>,
    frames: AtomicU64,
    /// The child's stdout closed: it exited (or is about to).
    eof: AtomicBool,
}

/// A running (or starting) compositor child.
pub struct Child {
    proc: std::process::Child,
    stdin: Option<ChildStdin>,
    shared: Arc<Shared>,
    started: Instant,
    pub pid: u32,
    announced: bool,
}

/// What [`Child::poll`] found.
pub enum Status {
    Starting,
    /// Just finished setup (reported once).
    Up(String),
    Running,
    /// GL setup failed (or timed out): the message.
    SetupFailed(String),
    /// The child exited on its own: a crash.
    Died,
}

impl Child {
    /// Starts the child. Returns at once; GL setup finishes in the background
    /// and `waker` (a pipe the main loop polls) is written when the child
    /// reports in or exits.
    pub fn spawn(opts: &Options, bg: u32, waker: RawFd) -> Result<Child, String> {
        // /proc/self/exe is the running binary even if the file was replaced
        // since, so the child always matches the WM.
        let mut proc = Command::new("/proc/self/exe")
            .arg("compositor-child")
            .arg(if opts.vsync { "1" } else { "0" })
            .arg(if opts.unredirect_fullscreen { "1" } else { "0" })
            .arg(format!("{bg:06x}"))
            .arg(opts.radius.to_string())
            .arg(if opts.shadows { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("compositor: can't start the compositor process: {e}"))?;
        let stdout = proc.stdout.take().ok_or("compositor: no pipe to the child")?;
        let shared = Arc::new(Shared::default());
        let sh = shared.clone();
        let wake = move || {
            // SAFETY: one byte to the main loop's wake pipe (non-blocking).
            unsafe { libc::write(waker, [1u8].as_ptr() as *const libc::c_void, 1) };
        };
        let reader = std::thread::Builder::new().name("mlcde-comp-pipe".into()).spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Some(n) = line.strip_prefix("frames ") {
                    sh.frames.store(n.trim().parse().unwrap_or(0), Ordering::Relaxed);
                    continue;
                }
                let r = if let Some(r) = line.strip_prefix("ok ") {
                    Ok(r.to_string())
                } else if let Some(e) = line.strip_prefix("err ") {
                    Err(e.to_string())
                } else {
                    continue;
                };
                *sh.setup.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
                wake();
            }
            sh.eof.store(true, Ordering::Relaxed);
            wake();
        });
        if let Err(e) = reader {
            let _ = proc.kill();
            let _ = proc.wait();
            return Err(format!("compositor: can't start a thread: {e}"));
        }
        let pid = proc.id();
        let stdin = proc.stdin.take();
        Ok(Child { proc, stdin, shared, started: Instant::now(), pid, announced: false })
    }

    pub fn renderer(&self) -> Option<String> {
        self.shared.setup.lock().ok()?.as_ref()?.as_ref().ok().cloned()
    }

    pub fn frames(&self) -> u64 {
        self.shared.frames.load(Ordering::Relaxed)
    }

    pub fn poll(&mut self) -> Status {
        let setup = self.shared.setup.lock().map(|s| s.clone()).unwrap_or(None);
        match setup {
            Some(Err(e)) => Status::SetupFailed(e),
            Some(Ok(r)) if !self.announced => {
                self.announced = true;
                Status::Up(r)
            }
            Some(Ok(_)) if self.shared.eof.load(Ordering::Relaxed) => Status::Died,
            Some(Ok(_)) => Status::Running,
            None if self.shared.eof.load(Ordering::Relaxed) => Status::Died,
            None if self.started.elapsed() > SETUP_WAIT => Status::SetupFailed("compositor: GL setup timed out".into()),
            None => Status::Starting,
        }
    }

    /// When the main loop should look again (the setup timeout).
    pub fn deadline(&self) -> Option<Instant> {
        let waiting = self.shared.setup.lock().map(|s| s.is_none()).unwrap_or(false);
        waiting.then_some(self.started + SETUP_WAIT)
    }

    /// Asks the child to stop and waits (briefly) for it to let go of the
    /// screen, so a new compositor can take over right after.
    pub fn stop(mut self) {
        self.stdin.take(); // EOF: stop
        let until = Instant::now() + STOP_WAIT;
        loop {
            match self.proc.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if Instant::now() >= until => break,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        crate::log::warn!("compositor", "the compositor process didn't stop; killing it");
        let _ = self.proc.kill();
        let _ = self.proc.wait();
    }

    /// Kills the child (setup timed out) and collects it.
    fn kill(mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
    }

    /// Collects a child that exited on its own; describes how.
    fn reap(mut self) -> String {
        self.stdin.take();
        let until = Instant::now() + STOP_WAIT;
        let status = loop {
            match self.proc.try_wait() {
                Ok(Some(s)) => break Some(s),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = self.proc.kill();
                    break self.proc.wait().ok();
                }
            }
        };
        status.map(describe).unwrap_or_else(|| "exited".into())
    }
}

fn describe(s: ExitStatus) -> String {
    use std::os::unix::process::ExitStatusExt;
    if let Some(sig) = s.signal() {
        // SAFETY: strsignal returns a static (or thread-local) C string.
        let name = unsafe { std::ffi::CStr::from_ptr(libc::strsignal(sig)) }.to_string_lossy().into_owned();
        format!("killed by signal {sig} ({name}){}", if s.core_dumped() { ", core dumped" } else { "" })
    } else {
        format!("exited with status {}", s.code().unwrap_or(-1))
    }
}

/// Crash bookkeeping for restarts with backoff.
#[derive(Default)]
pub struct Supervisor {
    crashes: VecDeque<Instant>,
    retry_at: Option<Instant>,
    pub last_crash: Option<String>,
}

/// Delay before restart number `n` (1-based): 1, 2, 4, 8 s…
fn backoff(n: usize) -> Duration {
    Duration::from_secs(1 << n.saturating_sub(1).min(6))
}

impl Core {
    /// Looks after the compositor child: announces it once it's up, handles
    /// setup failures and crashes. Returns false while a restart waits out
    /// its backoff (the caller then doesn't start one).
    pub fn comp_supervise(&mut self) -> bool {
        if let Some(c) = self.comp.active.as_mut() {
            match c.poll() {
                Status::Starting | Status::Running => {}
                Status::Up(r) => crate::log::info!("compositor", "on ({r}, pid {})", c.pid),
                Status::SetupFailed(e) => {
                    if let Some(c) = self.comp_take() {
                        c.kill();
                    }
                    self.report_error(format!("{e}; running without a compositor"));
                    self.comp.error = Some(e);
                }
                Status::Died => {
                    let how = self.comp_take().map(Child::reap).unwrap_or_default();
                    self.comp_crashed(how);
                }
            }
        }
        match self.comp_sup.retry_at {
            Some(t) if Instant::now() < t => false,
            Some(_) => {
                self.comp_sup.retry_at = None;
                true
            }
            None => true,
        }
    }

    fn comp_take(&mut self) -> Option<Child> {
        let c = self.comp.active.take()?;
        self.comp.started_with = None;
        self.thumbs.external_redirect = false;
        Some(c)
    }

    fn comp_crashed(&mut self, how: String) {
        let now = Instant::now();
        let sup = &mut self.comp_sup;
        sup.crashes.push_back(now);
        while sup.crashes.front().is_some_and(|t| now.duration_since(*t) > CRASH_WINDOW) {
            sup.crashes.pop_front();
        }
        let n = sup.crashes.len();
        sup.last_crash = Some(how.clone());
        let crash_log = crate::log::state_dir().join("compositor-crash.log");
        let see = if crash_log.exists() { format!(" (see {})", crash_log.display()) } else { String::new() };
        if n >= MAX_CRASHES {
            let e = format!(
                "compositor crashed {n} times in 10 minutes, last {how}; off until it is turned off and on again"
            );
            self.report_error(format!("{e}{see}"));
            self.comp.error = Some(e);
            sup_clear(&mut self.comp_sup);
            return;
        }
        let wait = backoff(n);
        self.comp_sup.retry_at = Some(now + wait);
        self.report_error(format!(
            "compositor {how}{see}; windows are uncomposited, restarting in {}s",
            wait.as_secs()
        ));
    }

    /// Whether a window asks for the compositor to step aside right now.
    /// A fullscreen window covering a whole monitor (checking against the
    /// root would never match with more than one monitor, #39), if
    /// `unredirect_fullscreen` is on; or a window with
    /// `_NET_WM_BYPASS_COMPOSITOR = 1` that is fullscreen or focused,
    /// whatever that option says (#40). A window that set it to 2 never
    /// suspends compositing. Never while the zoom view, a menu or the
    /// screenshot picker is up: they need the compositor's view.
    pub fn comp_bypassed(&self, unredirect_fullscreen: bool) -> bool {
        if self.zoom.is_some() || self.menu.is_some() || self.picker.is_some() {
            return false;
        }
        if self.game_wants_bypass() {
            return true; // game mode (#41)
        }
        self.clients.iter().any(|(&w, c)| {
            if c.bypass == 2 || !self.is_visible(w) {
                return false;
            }
            let covers = self.fullscreen_in_front(w) && self.monitors.iter().any(|m| c.geom.covers(&m.rect));
            (covers && unredirect_fullscreen) || (c.bypass == 1 && (c.fullscreen || self.focused == Some(w)))
        })
    }

    /// When the main loop should next look at the compositor.
    pub fn comp_deadline(&self) -> Option<Instant> {
        let setup = self.comp.active.as_ref().and_then(|c| c.deadline());
        match (setup, self.comp_sup.retry_at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

fn sup_clear(s: &mut Supervisor) {
    s.crashes.clear();
    s.retry_at = None;
}

impl Supervisor {
    /// The config changed (or the compositor was turned off): forget crashes.
    pub fn reset(&mut self) {
        sup_clear(self);
    }
}

/// `mlcde compositor-child VSYNC UNREDIRECT BG`: the child's main.
pub fn child_main(args: &[String]) -> i32 {
    crate::log::init_compositor_child();
    // SAFETY: plain prctl calls on ourselves.
    unsafe {
        // stop if the WM goes away, even if we're stuck in the driver
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
        libc::prctl(libc::PR_SET_NAME, c"mlcde-comp".as_ptr());
    }
    if unsafe { libc::getppid() } == 1 {
        return 0; // the WM already went away
    }
    let flag = |i: usize| args.get(i).is_some_and(|a| a == "1");
    let opts = Options {
        vsync: flag(0),
        unredirect_fullscreen: flag(1),
        radius: args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0),
        shadows: flag(4),
    };
    let bg = args.get(2).and_then(|s| u32::from_str_radix(s, 16).ok()).unwrap_or(0);
    let mut out = std::io::stdout().lock();
    let h = match Handle::spawn(opts, bg) {
        Ok(h) => h,
        Err(e) => {
            let _ = writeln!(out, "err {}", e.replace('\n', " "));
            return 1;
        }
    };
    let _ = writeln!(out, "ok {}", h.renderer);
    let _ = out.flush();
    // Watch stdin on its own thread; this one reports frames.
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    let _ = std::thread::Builder::new().name("mlcde-comp-stdin".into()).spawn(move || {
        let mut buf = [0u8; 64];
        let mut stdin = std::io::stdin().lock();
        // anything but EOF is reserved for future commands
        while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
        d.store(true, Ordering::Relaxed);
    });
    let mut last = u64::MAX;
    while !done.load(Ordering::Relaxed) {
        let f = h.frames();
        if f != last {
            last = f;
            if writeln!(out, "frames {f}").and_then(|()| out.flush()).is_err() {
                break; // the WM is gone
            }
        }
        for _ in 0..20 {
            if done.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    h.stop();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff(1), Duration::from_secs(1));
        assert_eq!(backoff(2), Duration::from_secs(2));
        assert_eq!(backoff(4), Duration::from_secs(8));
        assert_eq!(backoff(50), Duration::from_secs(64));
    }
}
