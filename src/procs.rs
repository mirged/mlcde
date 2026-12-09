//! Commands whose output is read without blocking the main loop (issue #4):
//! `de.spawn_read(cmd, function(stdout, status) ... end)`.
//!
//! The child's stdout is a non-blocking pipe in the main `poll` set. When it
//! reaches EOF and the child has exited, the callback is queued as a signal.

use std::io::Read;
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use mlua::Function;

/// Output beyond this is dropped (the callback still gets the first part).
const MAX_OUTPUT: usize = 4 << 20;

struct Proc {
    child: Child,
    buf: Vec<u8>,
    eof: bool,
    callback: Function,
    /// Killed (SIGTERM, then SIGKILL) if still running after this.
    deadline: Option<Instant>,
    termed: bool,
    /// When the child exited while its stdout was still open (a background
    /// grandchild holds it): give up on the rest shortly after.
    exited_at: Option<Instant>,
}

#[derive(Default)]
pub struct Procs {
    list: Vec<Proc>,
}

/// A finished command: (callback, stdout, exit status or -signal).
pub type Done = (Function, String, i64);

impl Procs {
    pub fn spawn(&mut self, cmd: &str, callback: Function, timeout: Option<Duration>) -> std::io::Result<u32> {
        use std::os::unix::process::CommandExt;
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(cmd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // Its own process group, so a timeout can kill the whole pipeline.
        c.process_group(0);
        let child = c.spawn()?;
        if let Some(out) = &child.stdout {
            let fd = out.as_raw_fd();
            unsafe {
                let fl = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
            }
        }
        let pid = child.id();
        self.list.push(Proc {
            child,
            buf: vec![],
            eof: false,
            callback,
            deadline: timeout.map(|t| Instant::now() + t),
            termed: false,
            exited_at: None,
        });
        Ok(pid)
    }

    pub fn fds(&self) -> Vec<RawFd> {
        self.list.iter().filter(|p| !p.eof).filter_map(|p| p.child.stdout.as_ref().map(|o| o.as_raw_fd())).collect()
    }

    /// When the loop must wake up even without output: a child that closed
    /// its stdout but hasn't exited yet is checked again shortly, and
    /// timeouts must fire.
    pub fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        self.list
            .iter()
            .filter_map(|p| {
                if p.eof || p.exited_at.is_some() {
                    Some(Duration::from_millis(20))
                } else {
                    p.deadline.map(|d| d.saturating_duration_since(now))
                }
            })
            .min()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Reads what is available and collects the finished commands.
    pub fn poll(&mut self) -> Vec<Done> {
        let now = Instant::now();
        let mut done = vec![];
        let mut i = 0;
        while i < self.list.len() {
            let p = &mut self.list[i];
            if !p.eof {
                match p.child.stdout.as_mut() {
                    Some(out) => {
                        let mut chunk = [0u8; 8192];
                        loop {
                            match out.read(&mut chunk) {
                                Ok(0) => {
                                    p.eof = true;
                                    break;
                                }
                                Ok(n) => {
                                    let room = MAX_OUTPUT.saturating_sub(p.buf.len());
                                    p.buf.extend_from_slice(&chunk[..n.min(room)]);
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    p.eof = true;
                                    break;
                                }
                            }
                        }
                    }
                    None => p.eof = true,
                }
            }
            if let Some(d) = p.deadline
                && now >= d
            {
                // Kill the process group: SIGTERM first, SIGKILL a second later.
                let pgid = p.child.id() as i32;
                let sig = if p.termed { libc::SIGKILL } else { libc::SIGTERM };
                unsafe { libc::kill(-pgid, sig) };
                p.termed = true;
                p.deadline = Some(now + Duration::from_secs(1));
            }
            let status = match p.child.try_wait() {
                Ok(Some(s)) if p.eof || p.termed => Some(s),
                Ok(Some(s)) => {
                    let at = *p.exited_at.get_or_insert(now);
                    (now - at > Duration::from_millis(500)).then_some(s)
                }
                Ok(None) => None,
                Err(_) => None,
            };
            match status {
                Some(s) => {
                    use std::os::unix::process::ExitStatusExt;
                    let p = self.list.swap_remove(i);
                    let code = s.code().map(i64::from).or(s.signal().map(|sig| -(sig as i64))).unwrap_or(-1);
                    done.push((p.callback, String::from_utf8_lossy(&p.buf).into_owned(), code));
                }
                None => i += 1,
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_all(p: &mut Procs) -> Vec<Done> {
        let mut out = vec![];
        let until = Instant::now() + Duration::from_secs(5);
        while !p.is_empty() && Instant::now() < until {
            out.extend(p.poll());
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    #[test]
    fn reads_output_and_status() {
        let lua = mlua::Lua::new();
        let f = lua.create_function(|_, ()| Ok(())).unwrap();
        let mut p = Procs::default();
        p.spawn("echo hello; exit 3", f.clone(), None).unwrap();
        let d = wait_all(&mut p);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].1, "hello\n");
        assert_eq!(d[0].2, 3);
    }

    #[test]
    fn timeout_kills_the_pipeline() {
        let lua = mlua::Lua::new();
        let f = lua.create_function(|_, ()| Ok(())).unwrap();
        let mut p = Procs::default();
        let t0 = Instant::now();
        p.spawn("echo part; sleep 30 | cat", f, Some(Duration::from_millis(100))).unwrap();
        let d = wait_all(&mut p);
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert_eq!(d[0].1, "part\n");
        assert_eq!(d[0].2, -(libc::SIGTERM as i64));
    }

    #[test]
    fn background_grandchild_does_not_hold_it() {
        let lua = mlua::Lua::new();
        let f = lua.create_function(|_, ()| Ok(())).unwrap();
        let mut p = Procs::default();
        let t0 = Instant::now();
        p.spawn("echo x; sleep 3 &", f, None).unwrap();
        let d = wait_all(&mut p);
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!((d[0].1.as_str(), d[0].2), ("x\n", 0));
    }
}
