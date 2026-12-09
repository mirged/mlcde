//! Unix socket IPC: `mlcde msg '<lua>'` evaluates Lua inside the running WM.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mlua::Lua;

use crate::lua_api::Shared;

pub struct Ipc {
    listener: UnixListener,
    pub path: PathBuf,
    /// Accepted connections still sending their code (until EOF).
    conns: Vec<Conn>,
}

struct Conn {
    stream: UnixStream,
    buf: Vec<u8>,
    deadline: Instant,
}

/// How long a client may take to send its code and close its write side.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Code bigger than this is refused (it is meant for one-liners and scripts).
const MAX_CODE: usize = 16 << 20;

pub fn socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("MLCDE_SOCKET") {
        return PathBuf::from(p);
    }
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()).replace('/', "_");
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/tmp/mlcde-{}", unsafe { libc::getuid() })));
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("mlcde{display}.sock"))
}

impl Ipc {
    pub fn bind() -> std::io::Result<Ipc> {
        // Ignore an inherited MLCDE_SOCKET (e.g. nested sessions): compute fresh.
        unsafe { std::env::remove_var("MLCDE_SOCKET") };
        let path = socket_path();
        if UnixStream::connect(&path).is_ok() {
            return Err(std::io::Error::other(format!("{} is in use by another instance", path.display())));
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        Ok(Ipc { listener, path, conns: vec![] })
    }

    /// The fds to poll: the listener first, then each pending connection.
    pub fn poll_fds(&self) -> Vec<RawFd> {
        std::iter::once(self.listener.as_raw_fd()).chain(self.conns.iter().map(|c| c.stream.as_raw_fd())).collect()
    }

    /// When the oldest pending connection times out.
    pub fn deadline(&self) -> Option<Instant> {
        self.conns.iter().map(|c| c.deadline).min()
    }

    /// Accepts new connections and reads what pending ones sent, without
    /// blocking. A connection's code runs once the client closes its write
    /// side (`mlcde msg` does `shutdown(Write)`); one that takes longer than
    /// READ_TIMEOUT gets "error: timeout".
    pub fn handle(&mut self, lua: &Lua, core: &Shared) {
        while let Ok((s, _)) = self.listener.accept() {
            if s.set_nonblocking(true).is_ok() {
                self.conns.push(Conn { stream: s, buf: vec![], deadline: Instant::now() + READ_TIMEOUT });
            }
        }
        let now = Instant::now();
        let mut i = 0;
        while i < self.conns.len() {
            let c = &mut self.conns[i];
            let mut chunk = [0u8; 8192];
            let done = loop {
                match c.stream.read(&mut chunk) {
                    Ok(0) => break Some(Ok(())),
                    Ok(n) if c.buf.len() + n > MAX_CODE => break Some(Err("error: code too large")),
                    Ok(n) => c.buf.extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        break (now >= c.deadline).then_some(Err("error: timeout (the client never closed its write side)"));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break Some(Err("")),
                }
            };
            let Some(result) = done else {
                i += 1;
                continue;
            };
            let mut c = self.conns.swap_remove(i);
            let out = match result {
                Ok(()) => match std::str::from_utf8(&c.buf) {
                    Ok(code) => {
                        let out = crate::app::eval_lua(lua, code);
                        // make the effects of the command visible immediately
                        core.borrow_mut().dirty_bar = true;
                        out
                    }
                    Err(_) => "error: code is not valid UTF-8".into(),
                },
                Err(msg) => msg.into(),
            };
            if !out.is_empty() {
                // Replies are small, but don't let a client that never reads stall us.
                let _ = c.stream.set_nonblocking(false);
                let _ = c.stream.set_write_timeout(Some(Duration::from_millis(500)));
                let _ = c.stream.write_all(out.as_bytes());
            }
        }
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Client side: send code, return the reply (which starts with "error: " on failure).
pub fn request(code: &str) -> Result<String, String> {
    let path = socket_path();
    let mut s = UnixStream::connect(&path).map_err(|e| format!("cannot connect to {}: {e}", path.display()))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    s.write_all(code.as_bytes()).map_err(|e| e.to_string())?;
    s.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
    let mut out = String::new();
    s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Client side: send code, print the reply. Returns false if the reply is an error.
pub fn send(code: &str) -> Result<bool, String> {
    let out = request(code)?;
    if !out.is_empty() {
        println!("{out}");
    }
    Ok(!out.starts_with("error: "))
}
