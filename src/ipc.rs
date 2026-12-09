//! Unix socket IPC: `mlcde msg '<lua>'` evaluates Lua inside the running WM.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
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

pub fn socket_path() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os("MLCDE_SOCKET") {
        return Ok(PathBuf::from(p));
    }
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()).replace('/', "_");
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => {
            let dir = PathBuf::from(format!("/tmp/mlcde-{}", unsafe { libc::getuid() }));
            private_dir(&dir)?;
            dir
        }
    };
    Ok(dir.join(format!("mlcde{display}.sock")))
}

/// Creates `dir` with mode 0700, or checks that an existing one is a real
/// directory (not a symlink) owned by us that nobody else can enter. In a
/// shared /tmp, another user could create it first and then control the
/// socket that evaluates Lua as us (issue #3).
fn private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("cannot create {}: {e}", dir.display())),
    }
    let md = std::fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let uid = unsafe { libc::getuid() };
    if !md.file_type().is_dir() || md.uid() != uid || md.mode() & 0o077 != 0 {
        return Err(format!(
            "refusing to use {}: it must be a directory owned by uid {uid} with mode 0700 \
             (set XDG_RUNTIME_DIR, or remove it if it isn't yours)",
            dir.display()
        ));
    }
    Ok(())
}

/// The uid of the process at the other end of a Unix socket.
fn peer_uid(s: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    (r == 0).then_some(cred.uid)
}

impl Ipc {
    pub fn bind() -> std::io::Result<Ipc> {
        // Ignore an inherited MLCDE_SOCKET (e.g. nested sessions): compute fresh.
        unsafe { std::env::remove_var("MLCDE_SOCKET") };
        let path = socket_path().map_err(std::io::Error::other)?;
        if UnixStream::connect(&path).is_ok() {
            return Err(std::io::Error::other(format!("{} is in use by another instance", path.display())));
        }
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        // Only we may connect: the socket runs arbitrary Lua (and so shell commands).
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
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
        let uid = unsafe { libc::getuid() };
        while let Ok((s, _)) = self.listener.accept() {
            if peer_uid(&s) != Some(uid) {
                crate::log::warn!("ipc", "refused a connection from uid {:?}", peer_uid(&s));
                continue;
            }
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
                        break (now >= c.deadline)
                            .then_some(Err("error: timeout (the client never closed its write side)"));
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
                        let out = crate::log::catch(|| crate::app::eval_lua(lua, code))
                            .unwrap_or_else(|msg| format!("error: internal error: {msg} (details in the log)"));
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
    let path = socket_path()?;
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

#[cfg(test)]
mod tests {
    use super::private_dir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn private_dir_checks() {
        let base = std::env::temp_dir().join(format!("mlcde-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // created fresh with 0700
        let d = base.join("fresh");
        private_dir(&d).unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        // existing and private: accepted
        private_dir(&d).unwrap();
        // group/other access: refused
        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(&open).is_err());
        // a symlink to a private dir: refused
        let link = base.join("link");
        std::os::unix::fs::symlink(&d, &link).unwrap();
        assert!(private_dir(&link).is_err());
        // a file: refused
        let file = base.join("file");
        std::fs::write(&file, "").unwrap();
        assert!(private_dir(&file).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
