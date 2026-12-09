//! Logging (issue #43) and crash traces (issue #37).
//!
//! - Levels error..trace, filtered per target (subsystem: `wm`, `x11`, `lua`,
//!   `ipc`, `compositor`, `shot`, ...). Default: info to the file, warn and
//!   above to stderr (the journal under gdm).
//! - File: `$XDG_STATE_HOME/mlcde/mlcde.log` (default `~/.local/state/mlcde`),
//!   rotated by size; a new session moves the last one to `mlcde.log.1` (an
//!   in-place restart keeps appending).
//! - A ring buffer keeps the last [`RING`] lines at debug level whatever the
//!   file level, and is written to `crash.log` on a panic or a fatal signal, so
//!   a crash comes with what led up to it.
//! - Repeated identical lines collapse into "(repeated N times)".
//! - Control: `MLCDE_LOG=info,compositor=debug`, `de.config{ log = {...} }`,
//!   and `de.log.*` from Lua / `mlcde msg` at runtime.
//!
//! Usage: `log::info!("compositor", "on ({})", renderer);`

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Level {
    Off = 0,
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Level::Off,
            "error" => Level::Error,
            "warn" | "warning" => Level::Warn,
            "info" => Level::Info,
            "debug" => Level::Debug,
            "trace" => Level::Trace,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Level::Off => "OFF",
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }
}

/// Lines kept in memory for crash reports.
const RING: usize = 2000;
/// Rotate the file when it grows past this.
const MAX_FILE: u64 = 2 << 20;
/// Rotated files kept (mlcde.log.1 .. mlcde.log.N).
const KEEP: usize = 3;

struct Filters {
    default: Level,
    targets: Vec<(String, Level)>,
}

impl Filters {
    fn level(&self, target: &str) -> Level {
        self.targets.iter().find(|(t, _)| t == target).map_or(self.default, |&(_, l)| l)
    }
}

struct Sink {
    file: Option<File>,
    path: Option<PathBuf>,
    written: u64,
    /// Last line's (target, message) and how often it repeated since.
    last: Option<(Level, String, String)>,
    repeats: u32,
    ring: VecDeque<String>,
}

struct Logger {
    filters: RwLock<Filters>,
    stderr: AtomicU8,
    sink: Mutex<Sink>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();
/// The crash file path, prepared up front for the signal handler.
static CRASH_PATH: OnceLock<CString> = OnceLock::new();
/// Set once a panic has written the crash file (the abort that follows
/// shouldn't overwrite it).
static CRASHED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Set while the main loop runs a step inside [`catch`]: a panic there is
    /// recovered, so it is logged but doesn't write the crash report.
    static CATCHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `f`, turning a panic into an `Err` with its message (issue #5).
/// The panic and its backtrace go to the log at error level.
pub fn catch<R>(f: impl FnOnce() -> R) -> Result<R, String> {
    let outer = CATCHING.replace(true);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    CATCHING.set(outer);
    r.map_err(|e| {
        e.downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| e.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".into())
    })
}

fn logger() -> &'static Logger {
    LOGGER.get_or_init(|| Logger {
        filters: RwLock::new(Filters { default: Level::Info, targets: vec![] }),
        stderr: AtomicU8::new(Level::Warn as u8),
        sink: Mutex::new(Sink {
            file: None,
            path: None,
            written: 0,
            last: None,
            repeats: 0,
            ring: VecDeque::with_capacity(RING),
        }),
    })
}

/// `$XDG_STATE_HOME/mlcde` (default `~/.local/state/mlcde`).
pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"));
            home.join(".local/state")
        })
        .join("mlcde")
}

fn rotate(path: &Path) {
    let name = |i: usize| PathBuf::from(format!("{}.{i}", path.display()));
    let _ = std::fs::remove_file(name(KEEP));
    for i in (1..KEEP).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
    let _ = std::fs::rename(path, name(1));
}

/// Starts logging for the window manager: the file, `MLCDE_LOG`, the panic
/// hook and the fatal-signal handler. `fresh` is false for an in-place
/// restart, which keeps appending to the current file.
pub fn init(fresh: bool) {
    let l = logger();
    if let Ok(spec) = std::env::var("MLCDE_LOG")
        && let Err(e) = set_spec(&spec)
    {
        eprintln!("mlcde: MLCDE_LOG: {e}");
    }
    let dir = state_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("mlcde.log");
    if fresh {
        rotate(&path);
    }
    match OpenOptions::new().create(true).append(true).open(&path) {
        Ok(f) => {
            let mut s = l.sink.lock().unwrap_or_else(|e| e.into_inner());
            s.written = f.metadata().map(|m| m.len()).unwrap_or(0);
            s.file = Some(f);
            s.path = Some(path);
        }
        Err(e) => eprintln!("mlcde: can't open the log file {}: {e}", path.display()),
    }
    if let Ok(c) = CString::new(dir.join("crash.log").into_os_string().into_encoded_bytes()) {
        let _ = CRASH_PATH.set(c);
    }
    install_panic_hook();
    install_signal_handlers();
}

/// Logging for the compositor child process (#38): the same log file, but
/// its fatal-signal report goes to `compositor-crash.log`, which the WM
/// points at when it reports the crash.
pub fn init_compositor_child() {
    let dir = state_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(c) = CString::new(dir.join("compositor-crash.log").into_os_string().into_encoded_bytes()) {
        let _ = CRASH_PATH.set(c);
    }
    init(false);
}

/// Where the log file is (None if it couldn't be opened).
pub fn file_path() -> Option<PathBuf> {
    logger().sink.lock().ok()?.path.clone()
}

/// The crash file written by the last crash, if one hasn't been seen yet.
/// Renames it to `crash.log.seen` so it's reported once.
pub fn take_crash_report() -> Option<PathBuf> {
    let dir = state_dir();
    let p = dir.join("crash.log");
    if !p.exists() {
        return None;
    }
    let seen = dir.join("crash.log.seen");
    std::fs::rename(&p, &seen).ok()?;
    Some(seen)
}

/// Would a message at `level` for `target` go anywhere? Debug always does
/// (the crash ring buffer keeps it), trace only when enabled.
pub fn enabled(level: Level, target: &str) -> bool {
    if level <= Level::Debug {
        return true;
    }
    let l = logger();
    level <= l.filters.read().map_or(Level::Info, |f| f.level(target))
        || level as u8 <= l.stderr.load(Ordering::Relaxed)
}

/// Sets the level for one target, or the default when `target` is None.
pub fn set_level(target: Option<&str>, level: Level) {
    let mut f = logger().filters.write().unwrap_or_else(|e| e.into_inner());
    match target {
        None => f.default = level,
        Some(t) => {
            f.targets.retain(|(x, _)| x != t);
            f.targets.push((t.to_string(), level));
        }
    }
}

pub fn level(target: Option<&str>) -> Level {
    let f = logger().filters.read().unwrap_or_else(|e| e.into_inner());
    match target {
        None => f.default,
        Some(t) => f.level(t),
    }
}

pub fn set_stderr_level(level: Level) {
    logger().stderr.store(level as u8, Ordering::Relaxed);
}

/// `info,compositor=debug,ipc=trace` (RUST_LOG style).
pub fn set_spec(spec: &str) -> Result<(), String> {
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        match part.split_once('=') {
            Some((t, l)) => {
                let lv = Level::parse(l).ok_or_else(|| format!("unknown level '{l}'"))?;
                set_level(Some(t.trim()), lv);
            }
            None => set_level(None, Level::parse(part).ok_or_else(|| format!("unknown level '{part}'"))?),
        }
    }
    Ok(())
}

/// The last `n` lines of the ring buffer.
pub fn tail(n: usize) -> Vec<String> {
    let s = logger().sink.lock().unwrap_or_else(|e| e.into_inner());
    s.ring.iter().skip(s.ring.len().saturating_sub(n)).cloned().collect()
}

fn timestamp() -> String {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain libc calls writing into our own structs.
    let tm = unsafe {
        libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts);
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&ts.tv_sec, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        ts.tv_nsec / 1_000_000
    )
}

fn format_line(level: Level, target: &str, msg: &str) -> String {
    let th = std::thread::current();
    let thread = match th.name() {
        Some("main") | None => String::new(),
        Some(n) => format!("[{n}]"),
    };
    format!("{} {:<5} {target}{thread}: {msg}", timestamp(), level.name())
}

/// Writes one message (use the macros).
pub fn write(level: Level, target: &str, args: std::fmt::Arguments) {
    let l = logger();
    let msg = args.to_string();
    let file_ok = level <= l.filters.read().map_or(Level::Info, |f| f.level(target));
    let err_ok = level as u8 <= l.stderr.load(Ordering::Relaxed);
    let Ok(mut s) = l.sink.lock() else { return };
    // collapse repeats
    if s.last.as_ref().is_some_and(|(lv, t, m)| *lv == level && t == target && *m == msg) {
        s.repeats += 1;
        return;
    }
    if s.repeats > 0 {
        let (lv, t) = s.last.as_ref().map(|(lv, t, _)| (*lv, t.clone())).unwrap_or((level, String::new()));
        let n = s.repeats;
        s.repeats = 0;
        let line = format_line(lv, &t, &format!("(last message repeated {n} times)"));
        emit(&mut s, &line, true, false);
    }
    s.last = Some((level, target.to_string(), msg.clone()));
    let line = format_line(level, target, &msg);
    emit(&mut s, &line, file_ok, err_ok);
}

fn emit(s: &mut Sink, line: &str, to_file: bool, to_stderr: bool) {
    if s.ring.len() == RING {
        s.ring.pop_front();
    }
    s.ring.push_back(line.to_string());
    if to_stderr {
        eprintln!("mlcde: {line}");
    }
    if !to_file {
        return;
    }
    if s.written > MAX_FILE
        && let Some(p) = s.path.clone()
    {
        s.file = None;
        rotate(&p);
        s.file = OpenOptions::new().create(true).append(true).open(&p).ok();
        s.written = 0;
    }
    if let Some(f) = s.file.as_mut() {
        let _ = writeln!(f, "{line}");
        s.written += line.len() as u64 + 1;
    }
}

#[macro_export]
macro_rules! log_at {
    ($lvl:expr, $target:expr, $($arg:tt)*) => {
        if $crate::log::enabled($lvl, $target) {
            $crate::log::write($lvl, $target, format_args!($($arg)*))
        }
    };
}
#[macro_export]
macro_rules! error { ($t:expr, $($a:tt)*) => { $crate::log_at!($crate::log::Level::Error, $t, $($a)*) }; }
#[macro_export]
macro_rules! warn { ($t:expr, $($a:tt)*) => { $crate::log_at!($crate::log::Level::Warn, $t, $($a)*) }; }
#[macro_export]
macro_rules! info { ($t:expr, $($a:tt)*) => { $crate::log_at!($crate::log::Level::Info, $t, $($a)*) }; }
#[macro_export]
macro_rules! debug { ($t:expr, $($a:tt)*) => { $crate::log_at!($crate::log::Level::Debug, $t, $($a)*) }; }
#[macro_export]
macro_rules! trace { ($t:expr, $($a:tt)*) => { $crate::log_at!($crate::log::Level::Trace, $t, $($a)*) }; }
#[allow(unused_imports)]
pub use crate::{debug, error, info, log_at, trace, warn};

// ----------------------------------------------------------------------
// Crashes

/// Writes the header and the ring buffer to crash.log. Only `try_lock`s, so a
/// crash while the logger itself holds the lock still writes the header.
fn write_crash(header: &str) {
    let Some(path) = CRASH_PATH.get() else { return };
    // SAFETY: open/write/close on a path prepared at init.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o644);
        if fd < 0 {
            return;
        }
        let put = |b: &[u8]| {
            libc::write(fd, b.as_ptr() as *const libc::c_void, b.len());
        };
        put(header.as_bytes());
        put(b"\n--- last log lines (newest last) ---\n");
        if let Some(l) = LOGGER.get()
            && let Ok(s) = l.sink.try_lock()
        {
            for line in &s.ring {
                put(line.as_bytes());
                put(b"\n");
            }
        } else {
            put(b"(log buffer busy)\n");
        }
        libc::close(fd);
    }
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let th = std::thread::current().name().unwrap_or("?").to_string();
        let bt = std::backtrace::Backtrace::force_capture();
        let header =
            format!("mlcde {} panicked on thread '{th}': {info}\n\nbacktrace:\n{bt}", env!("CARGO_PKG_VERSION"));
        if CATCHING.get() {
            // Recovered by the main loop: keep the details in the log only.
            error!("panic", "recovered: thread '{th}': {info}\nbacktrace:\n{bt}");
            return;
        }
        error!("panic", "thread '{th}': {info}");
        write_crash(&header);
        CRASHED.store(true, Ordering::SeqCst);
        default(info);
    }));
}

const FATAL: [c_int; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT];
use std::ffi::c_int;

/// A fixed-size, allocation-free formatter for the signal handler.
struct Buf {
    b: [u8; 512],
    n: usize,
}

impl Buf {
    fn s(&mut self, s: &[u8]) {
        for &c in s {
            if self.n < self.b.len() {
                self.b[self.n] = c;
                self.n += 1;
            }
        }
    }
    fn hex(&mut self, v: usize) {
        self.s(b"0x");
        let mut started = false;
        for i in (0..16).rev() {
            let d = (v >> (i * 4)) & 0xf;
            if d != 0 || started || i == 0 {
                started = true;
                self.s(&[b"0123456789abcdef"[d]]);
            }
        }
    }
}

extern "C" fn on_fatal(sig: c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // Async-signal-safe only: no allocation, no locks (try_lock in write_crash).
    let name: &[u8] = match sig {
        libc::SIGSEGV => b"SIGSEGV",
        libc::SIGBUS => b"SIGBUS",
        libc::SIGILL => b"SIGILL",
        libc::SIGFPE => b"SIGFPE",
        libc::SIGABRT => b"SIGABRT",
        _ => b"signal",
    };
    let mut thread = [0u8; 16];
    // SAFETY: prctl(PR_GET_NAME) writes at most 16 bytes; si_addr read from the
    // kernel-provided siginfo.
    let addr = unsafe {
        libc::prctl(libc::PR_GET_NAME, thread.as_mut_ptr());
        if info.is_null() { 0 } else { (*info).si_addr() as usize }
    };
    let tlen = thread.iter().position(|&c| c == 0).unwrap_or(16);
    let mut b = Buf { b: [0; 512], n: 0 };
    b.s(b"mlcde: fatal ");
    b.s(name);
    b.s(b" on thread '");
    b.s(&thread[..tlen]);
    b.s(b"' at address ");
    b.hex(addr);
    if let Some(p) = CRASH_PATH.get() {
        b.s(b" (log: ");
        b.s(p.as_bytes());
        b.s(b")");
    }
    b.s(b"\n");
    // SAFETY: write(2) is async-signal-safe.
    unsafe { libc::write(2, b.b.as_ptr() as *const libc::c_void, b.n) };
    // A panic already wrote a fuller report before aborting.
    if !(sig == libc::SIGABRT && CRASHED.load(Ordering::SeqCst)) {
        // SAFETY: the header bytes are valid UTF-8 (ASCII + thread name bytes
        // from the kernel, lossily shown).
        let header = String::from_utf8_lossy(&b.b[..b.n]);
        write_crash(&header);
    }
    // SA_RESETHAND restored the default action: re-raise so the process dies
    // with the same signal (and dumps core if enabled).
    // SAFETY: raise(3) is async-signal-safe.
    unsafe { libc::raise(sig) };
}

/// An alternate signal stack for the current thread, so a stack overflow
/// still reaches the crash handler. Keep the guard alive for the thread's
/// lifetime; dropping it disables and frees the stack.
pub struct AltStack {
    _mem: Box<[u8]>,
}

impl Drop for AltStack {
    fn drop(&mut self) {
        let ss = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: 0 };
        // SAFETY: disabling this thread's alternate stack before freeing it.
        unsafe { libc::sigaltstack(&ss, std::ptr::null_mut()) };
    }
}

pub fn alt_stack() -> AltStack {
    const SIZE: usize = 64 * 1024;
    let mut mem = vec![0u8; SIZE].into_boxed_slice();
    let ss = libc::stack_t { ss_sp: mem.as_mut_ptr() as *mut libc::c_void, ss_flags: 0, ss_size: SIZE };
    // SAFETY: the memory lives in the returned guard, which disables the
    // stack before it is freed.
    unsafe { libc::sigaltstack(&ss, std::ptr::null_mut()) };
    AltStack { _mem: mem }
}

fn install_signal_handlers() {
    // the main thread's stack lives as long as the process
    std::mem::forget(alt_stack());
    for sig in FATAL {
        // SAFETY: installing a handler with a valid sigaction struct.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_fatal as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_RESETHAND;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_sets_default_and_targets() {
        set_spec("warn,compositor=debug, ipc = trace").unwrap();
        assert_eq!(level(None), Level::Warn);
        assert_eq!(level(Some("compositor")), Level::Debug);
        assert_eq!(level(Some("ipc")), Level::Trace);
        assert_eq!(level(Some("other")), Level::Warn);
        assert!(set_spec("loud").is_err());
        set_spec("info").unwrap();
    }

    #[test]
    fn repeats_collapse() {
        for _ in 0..5 {
            write(Level::Debug, "test-rep", format_args!("same"));
        }
        write(Level::Debug, "test-rep", format_args!("different"));
        let t = tail(3).join("\n");
        assert!(t.contains("repeated 4 times"), "{t}");
        assert!(t.ends_with(": different") && t.contains("test-rep"), "{t}");
    }

    #[test]
    fn hex_formatting() {
        let mut b = Buf { b: [0; 512], n: 0 };
        b.hex(0);
        b.s(b" ");
        b.hex(0xdead_beef);
        assert_eq!(&b.b[..b.n], b"0x0 0xdeadbeef");
    }
}
