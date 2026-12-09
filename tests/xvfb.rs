//! Integration tests of the window manager against a real X server (issue
//! #20). Each test starts its own `Xvfb`, runs the built `mlcde` in a private
//! HOME and XDG_RUNTIME_DIR, makes windows with x11rb, presses keys with
//! XTEST, and checks the results through `mlcde msg`.
//!
//! They need `Xvfb` on PATH and run only with the `xtest` feature:
//!
//! ```sh
//! cargo test --features xtest --test xvfb
//! ```
#![cfg(feature = "xtest")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::randr::{ConnectionExt as _, MonitorInfo};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

const BIN: &str = env!("CARGO_BIN_EXE_mlcde");
static NEXT: AtomicU32 = AtomicU32::new(0);

struct Session {
    display: u32,
    dir: PathBuf,
    xvfb: Child,
    wm: Option<Child>,
}

impl Session {
    /// Starts Xvfb and mlcde in `mode` ("classic" or "tectonic").
    fn start(mode: &str) -> Session {
        let base = 200 + (std::process::id() % 100) * 8;
        let display = (0..64)
            .map(|_| base + NEXT.fetch_add(1, Ordering::SeqCst))
            .find(|n| !Path::new(&format!("/tmp/.X{n}-lock")).exists())
            .expect("no free display number");
        let dir = std::env::temp_dir().join(format!("mlcde-xtest-{}-{display}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["home", "run"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let xvfb = Command::new("Xvfb")
            .args([
                format!(":{display}"),
                "-screen".into(),
                "0".into(),
                "1280x800x24".into(),
                "-nolisten".into(),
                "tcp".into(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb not found: install it (e.g. apt install xvfb) to run these tests");
        let sock = format!("/tmp/.X11-unix/X{display}");
        wait_until(Duration::from_secs(10), || Path::new(&sock).exists());
        let config = dir.join("init.lua");
        std::fs::write(&config, "de.load_defaults()\nde.config { focus_follows_mouse = false, telemetry = false }\n")
            .unwrap();
        let mut s = Session { display, dir, xvfb, wm: None };
        s.wm = Some(s.command(BIN).args(["-c", config.to_str().unwrap()]).env("MLCDE_MODE", mode).spawn().unwrap());
        s.wait_ready();
        s
    }

    fn command(&self, prog: &str) -> Command {
        let mut c = Command::new(prog);
        c.env("DISPLAY", format!(":{}", self.display))
            .env("HOME", self.dir.join("home"))
            .env("XDG_RUNTIME_DIR", self.dir.join("run"))
            .env_remove("MLCDE_SOCKET")
            // never the developer's real session bus (notifications, #24)
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", self.dir.join("no-bus").display()))
            .env_remove("WAYLAND_DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    }

    /// Runs Lua in the WM and returns what it printed.
    fn msg(&self, code: &str) -> String {
        let out = self
            .command(BIN)
            .args(["msg", code])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("mlcde msg");
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if text.is_empty() { err } else { text }
    }

    fn wait_ready(&self) {
        let ok = wait_until(Duration::from_secs(15), || self.msg("return 'ready'") == "ready");
        assert!(ok, "mlcde did not answer: {}", self.log());
    }

    /// Waits until `code` returns `want`; fails the test after 10 s.
    fn expect(&self, code: &str, want: &str) {
        let mut last = String::new();
        let ok = wait_until(Duration::from_secs(10), || {
            last = self.msg(code);
            last == want
        });
        assert!(ok, "{code}\n  wanted {want:?}\n  got    {last:?}\n{}", self.log());
    }

    fn log(&self) -> String {
        let p = self.dir.join("home/.local/state/mlcde/mlcde.log");
        let text = std::fs::read_to_string(p).unwrap_or_default();
        let tail: Vec<&str> = text.lines().rev().take(30).collect();
        format!("--- mlcde.log (last lines) ---\n{}", tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
    }

    fn connect(&self) -> RustConnection {
        let (conn, _) = x11rb::connect(Some(&format!(":{}", self.display))).expect("connect to Xvfb");
        conn
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(wm) = &mut self.wm {
            let _ = wm.kill();
            let _ = wm.wait();
        }
        let _ = self.xvfb.kill();
        let _ = self.xvfb.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_until(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// A plain top-level window with WM_CLASS `instance`.
fn open_window(conn: &RustConnection, instance: &str) -> Window {
    let screen = &conn.setup().roots[0];
    let win = conn.generate_id().unwrap();
    let aux = CreateWindowAux::new().background_pixel(screen.white_pixel).event_mask(EventMask::STRUCTURE_NOTIFY);
    conn.create_window(0, win, screen.root, 10, 10, 300, 200, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
    let class = format!("{instance}\0Xtest\0");
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, class.as_bytes()).unwrap();
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, instance.as_bytes()).unwrap();
    conn.map_window(win).unwrap();
    conn.flush().unwrap();
    win
}

/// Presses and releases the key for `keysym` with XTEST.
fn press(conn: &RustConnection, keysym: u32) {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let map = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
    let per = map.keysyms_per_keycode as usize;
    let i = map.keysyms.iter().position(|&s| s == keysym).expect("keysym not in the keymap");
    let code = min + (i / per) as u8;
    let root = setup.roots[0].root;
    for t in [x11rb::protocol::xproto::KEY_PRESS_EVENT, x11rb::protocol::xproto::KEY_RELEASE_EVENT] {
        conn.xtest_fake_input(t, code, x11rb::CURRENT_TIME, root, 0, 0, 0).unwrap();
    }
    conn.flush().unwrap();
}

const CLIENTS_BY_INSTANCE: &str = "local o = {} for _, c in ipairs(de.clients()) do o[#o + 1] = c.instance .. '=' .. \
    c.workspace end table.sort(o) return table.concat(o, ' ')";

#[test]
fn many_windows_open_and_close() {
    let s = Session::start("classic");
    let conn = s.connect();
    let wins: Vec<Window> = (0..40).map(|i| open_window(&conn, &format!("w{i}"))).collect();
    s.expect("return #de.clients()", "40");
    for w in &wins[..20] {
        conn.destroy_window(*w).unwrap();
    }
    for w in &wins[20..] {
        conn.unmap_window(*w).unwrap();
    }
    conn.flush().unwrap();
    s.expect("return #de.clients()", "0");
    // and it still manages new ones
    open_window(&conn, "again");
    s.expect("return #de.clients()", "1");
}

#[test]
fn empty_menu_and_launcher_with_no_match() {
    let s = Session::start("classic");
    let conn = s.connect();
    s.msg("de.menu { items = {}, on_select = function() _G.picked = true end }");
    s.expect("return tostring(_G.picked)", "nil");
    press(&conn, 0xff0d); // Return on an empty list
    // the menu is gone and nothing was picked
    s.expect("return tostring(_G.picked) .. ' ' .. tostring(de.monitor.count())", "nil 1");
    s.msg("de.launcher()");
    for k in "zzqx".chars() {
        press(&conn, k as u32);
    }
    press(&conn, 0xff0d);
    s.expect("return 'alive'", "alive");
    press(&conn, 0xff1b); // Escape, in case it stayed open
    s.expect("return 'still alive'", "still alive");
}

#[test]
fn mode_switch_round_trip_keeps_workspaces() {
    let s = Session::start("classic");
    let conn = s.connect();
    for n in ["one", "two", "three"] {
        open_window(&conn, n);
    }
    s.expect("return #de.clients()", "3");
    s.msg("local m = { one = 1, two = 2, three = 3 } for _, c in ipairs(de.clients()) do c:move_to(m[c.instance]) end");
    s.expect(CLIENTS_BY_INSTANCE, "one=1 three=3 two=2");
    s.msg("de.config { mode = 'tectonic' }");
    s.expect("return de.mode()", "tectonic");
    s.msg("de.config { mode = 'classic' }");
    s.expect("return de.mode()", "classic");
    s.expect(CLIENTS_BY_INSTANCE, "one=1 three=3 two=2");
}

#[test]
fn restart_in_place_keeps_world_positions() {
    let s = Session::start("tectonic");
    let conn = s.connect();
    for n in ["a", "b"] {
        open_window(&conn, n);
    }
    s.expect("return #de.clients()", "2");
    let q = "local o = {} for _, c in ipairs(de.clients()) do local g = c.world_geometry \
             o[#o + 1] = c.instance .. '@' .. g.x .. ',' .. g.y end table.sort(o) return table.concat(o, ' ')";
    // let placement settle
    let mut before = String::new();
    wait_until(Duration::from_secs(5), || {
        let now = s.msg(q);
        let same = now == before;
        before = now;
        same && before.contains('@')
    });
    s.msg("de.restart()");
    std::thread::sleep(Duration::from_millis(300));
    s.wait_ready();
    s.expect("return #de.clients()", "2");
    s.expect(q, &before);
}

#[test]
fn monitors_come_and_go() {
    let s = Session::start("classic");
    let conn = s.connect();
    let root = conn.setup().roots[0].root;
    s.expect("return de.monitor.count()", "1");
    let name = conn.intern_atom(false, b"xtest-right").unwrap().reply().unwrap().atom;
    let m = MonitorInfo {
        name,
        primary: false,
        automatic: false,
        x: 640,
        y: 0,
        width: 640,
        height: 800,
        width_in_millimeters: 170,
        height_in_millimeters: 212,
        outputs: vec![],
    };
    conn.randr_set_monitor(root, m).unwrap();
    conn.flush().unwrap();
    s.expect("return de.monitor.count()", "2");
    s.expect("local g = de.monitor.geometry(2) return g and (g.x .. ',' .. g.w) or 'none'", "640,640");
    conn.randr_delete_monitor(root, name).unwrap();
    conn.flush().unwrap();
    s.expect("return de.monitor.count()", "1");
    // windows still get managed afterwards
    open_window(&conn, "after");
    s.expect("return #de.clients()", "1");
}

/// Every function and field of the live `de` API is in the LuaLS stubs
/// (`mlcde lua-stubs`), so they don't fall behind.
#[test]
fn lua_stubs_cover_the_api() {
    let s = Session::start("tectonic");
    let names = s.msg(
        "local out = {} local function walk(t, p, d) for k, v in pairs(t) do \
         if type(k) == 'string' and not k:match('^_') then \
         if type(v) == 'table' then if d == 0 then walk(v, p .. k .. '.', 1) end \
         else out[#out + 1] = p .. k end end end end \
         walk(de, 'de.', 0) table.sort(out) return #out .. ' ' .. table.concat(out, ' ')",
    );
    let stubs = include_str!("../lua/types/de.lua");
    assert!(names.split(' ').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(0) > 150, "{names}");
    let missing: Vec<&str> = names
        .split(' ')
        .skip(1)
        .filter(|n| !n.is_empty())
        .filter(|n| !stubs.contains(&format!("function {n}(")) && !stubs.contains(&format!("{n} = ")))
        .collect();
    assert!(!names.is_empty() && missing.is_empty(), "not in lua/types/de.lua: {missing:?}");
}
