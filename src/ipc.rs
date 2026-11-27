//! Unix socket IPC: `mlcde msg '<lua>'` evaluates Lua inside the running WM.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

use mlua::Lua;

use crate::lua_api::Shared;

pub struct Ipc {
    listener: UnixListener,
    pub path: PathBuf,
}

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
        Ok(Ipc { listener, path })
    }

    pub fn fd(&self) -> RawFd {
        self.listener.as_raw_fd()
    }

    pub fn handle(&self, lua: &Lua, core: &Shared) {
        while let Ok((mut s, _)) = self.listener.accept() {
            let _ = s.set_nonblocking(false);
            let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
            let mut code = String::new();
            if s.read_to_string(&mut code).is_err() {
                continue;
            }
            let out = crate::app::eval_lua(lua, &code);
            let _ = s.write_all(out.as_bytes());
            // make the effects of the command visible immediately
            core.borrow_mut().dirty_bar = true;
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
