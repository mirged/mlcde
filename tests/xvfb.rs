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

/// Sets `_NET_WM_STATE_FULLSCREEN` on a window that is not mapped yet.
fn open_fullscreen(conn: &RustConnection, instance: &str, bypass: bool) -> Window {
    let screen = &conn.setup().roots[0];
    let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
    let win = conn.generate_id().unwrap();
    let (w, h) = (screen.width_in_pixels, screen.height_in_pixels);
    conn.create_window(0, win, screen.root, 0, 0, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new())
        .unwrap();
    let class = format!("{instance}\0Xtest\0");
    conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, class.as_bytes()).unwrap();
    let fs = atom("_NET_WM_STATE_FULLSCREEN");
    conn.change_property32(PropMode::REPLACE, win, atom("_NET_WM_STATE"), AtomEnum::ATOM, &[fs]).unwrap();
    if bypass {
        let a = atom("_NET_WM_BYPASS_COMPOSITOR");
        conn.change_property32(PropMode::REPLACE, win, a, AtomEnum::CARDINAL, &[1]).unwrap();
    }
    conn.map_window(win).unwrap();
    conn.flush().unwrap();
    win
}

/// Asks for fullscreen the way applications do once they are open.
fn ask_fullscreen(conn: &RustConnection, win: Window, on: bool) {
    use x11rb::protocol::xproto::ClientMessageEvent;
    let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
    let data = [on as u32, atom("_NET_WM_STATE_FULLSCREEN"), 0, 1, 0];
    let ev = ClientMessageEvent::new(32, win, atom("_NET_WM_STATE"), data);
    let mask = EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY;
    conn.send_event(false, conn.setup().roots[0].root, mask, ev).unwrap();
    conn.flush().unwrap();
}

/// Whether `a` is stacked above `b`.
fn above(conn: &RustConnection, a: Window, b: Window) -> bool {
    let tree = conn.query_tree(conn.setup().roots[0].root).unwrap().reply().unwrap().children;
    let at = |w| tree.iter().position(|&x| x == w).expect("top-level window");
    at(a) > at(b)
}

fn eventually(s: &Session, what: &str, f: impl FnMut() -> bool) {
    assert!(wait_until(Duration::from_secs(5), f), "{what}\n{}", s.log());
}

fn lua_client(instance: &str, code: &str) -> String {
    format!("for _, c in ipairs(de.clients()) do if c.instance == '{instance}' then {code} end end")
}

fn is_fullscreen(instance: &str) -> String {
    lua_client(instance, "return tostring(c.fullscreen)")
}

fn fullscreen_on_opening(mode: &str) {
    let s = Session::start(mode);
    let conn = s.connect();
    let app = open_fullscreen(&conn, "app", false);
    open_fullscreen(&conn, "game", true);
    s.expect("return #de.clients()", "2");
    s.expect(&is_fullscreen("app"), "false");
    s.expect(&is_fullscreen("game"), "true");
    // the refused window is an ordinary one, not one as large as the screen
    let g = conn.get_geometry(app).unwrap().reply().unwrap();
    assert!((g.width, g.height) != (1280, 800), "{}x{}", g.width, g.height);
    // later on, it is the user who asks, in the window in use
    std::thread::sleep(Duration::from_millis(800));
    s.msg(&lua_client("app", "c:focus()"));
    ask_fullscreen(&conn, app, true);
    s.expect(&is_fullscreen("app"), "true");
    ask_fullscreen(&conn, app, false);
    s.expect(&is_fullscreen("app"), "false");
}

#[test]
fn fullscreen_on_opening_classic() {
    fullscreen_on_opening("classic");
}

#[test]
fn fullscreen_on_opening_tectonic() {
    fullscreen_on_opening("tectonic");
}

fn fullscreen_windows_share_a_monitor(mode: &str) {
    let s = Session::start(mode);
    let conn = s.connect();
    let a = open_window(&conn, "a");
    s.expect("return #de.clients()", "1");
    let b = open_window(&conn, "b");
    s.expect("return #de.clients()", "2");
    s.msg(&lua_client("a", "c:set_fullscreen(true)"));
    s.expect(&is_fullscreen("a"), "true");
    let fills = |w: Window| {
        let g = conn.get_geometry(w).unwrap().reply().unwrap();
        (g.x, g.y, g.width, g.height) == (0, 0, 1280, 800)
    };
    std::thread::sleep(Duration::from_millis(800)); // (no longer "just opened")
    // one at a time: the newest takes over, the other goes back to its place
    for (name, front, back) in [("b", b, a), ("a", a, b), ("b", b, a), ("a", a, b)] {
        s.msg(&lua_client(name, "c:focus()"));
        ask_fullscreen(&conn, front, true);
        eventually(&s, &format!("{name} takes over"), || fills(front) && !fills(back) && above(&conn, front, back));
        s.expect(&is_fullscreen(if name == "a" { "b" } else { "a" }), "false");
        s.expect(&lua_client(name, "return tostring(c.focused)"), "true");
    }
    // not from the background, though
    ask_fullscreen(&conn, b, true);
    s.expect(&lua_client("b", "return tostring(c.urgent)"), "true");
    assert!(fills(a) && !fills(b), "{}", s.log());
    s.expect(&is_fullscreen("b"), "false");
    // a key binding or script may: it gets the focus as well
    s.msg(&lua_client("b", "c:set_fullscreen(true)"));
    s.expect(&lua_client("b", "return tostring(c.focused)"), "true");
    s.expect(&is_fullscreen("a"), "false");
    s.msg(&lua_client("a", "c:set_fullscreen(true)"));
    s.expect(&lua_client("a", "return tostring(c.focused)"), "true");
    // a window opening by itself doesn't take the keyboard from it
    let c = open_window(&conn, "c");
    s.expect("return #de.clients()", "3");
    s.expect(&lua_client("a", "return tostring(c.focused)"), "true");
    eventually(&s, "the new window is behind", || above(&conn, a, c));
    // its own dialog is above it, and gets the keyboard
    let d = conn.generate_id().unwrap();
    let root = conn.setup().roots[0].root;
    conn.create_window(0, d, root, 50, 50, 200, 100, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
    conn.change_property32(PropMode::REPLACE, d, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[a]).unwrap();
    conn.change_property8(PropMode::REPLACE, d, AtomEnum::WM_CLASS, AtomEnum::STRING, b"d\0Xtest\0").unwrap();
    conn.map_window(d).unwrap();
    conn.flush().unwrap();
    s.expect(&lua_client("d", "return tostring(c.focused)"), "true");
    eventually(&s, "the dialog is above", || above(&conn, d, a) && above(&conn, a, b));
    // another window can be brought in front, and back
    s.msg(&lua_client("c", "c:focus()"));
    eventually(&s, "c in front", || above(&conn, c, a));
    s.expect(&is_fullscreen("a"), "true");
    s.msg(&lua_client("a", "c:focus()"));
    eventually(&s, "a in front again", || above(&conn, a, c));
}

#[test]
fn fullscreen_windows_share_a_monitor_classic() {
    fullscreen_windows_share_a_monitor("classic");
}

#[test]
fn fullscreen_windows_share_a_monitor_tectonic() {
    fullscreen_windows_share_a_monitor("tectonic");
}

#[test]
fn menu_with_the_mouse() {
    let s = Session::start("classic");
    let conn = s.connect();
    let root = conn.setup().roots[0].root;
    let click = |x: i16, y: i16| {
        conn.xtest_fake_input(6, 0, x11rb::CURRENT_TIME, root, x, y, 0).unwrap();
        conn.xtest_fake_input(4, 1, x11rb::CURRENT_TIME, root, 0, 0, 0).unwrap();
        conn.xtest_fake_input(5, 1, x11rb::CURRENT_TIME, root, 0, 0, 0).unwrap();
        conn.flush().unwrap();
    };
    // the menu's window, by its class
    let menu = || {
        let tree = conn.query_tree(root).unwrap().reply().unwrap().children;
        tree.into_iter().find(|&w| {
            let c = conn.get_property(false, w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 16).unwrap().reply();
            c.is_ok_and(|c| c.value.starts_with(b"mlcde-popup"))
        })
    };
    let open = "de.menu { items = { 'one', 'two', 'three' }, on_select = function(t) _G.picked = t end }";
    s.msg(open);
    eventually(&s, "the menu opens", || menu().is_some());
    let g = conn.get_geometry(menu().unwrap()).unwrap().reply().unwrap();
    click(g.x + 60, g.y + g.height as i16 - 20); // the last row
    s.expect("return tostring(_G.picked)", "three");
    eventually(&s, "the menu closes", || menu().is_none());
    // a click outside cancels
    s.msg("_G.picked = nil");
    s.msg(open);
    eventually(&s, "the menu opens again", || menu().is_some());
    click(5, 700);
    eventually(&s, "the menu closes", || menu().is_none());
    s.expect("return tostring(_G.picked)", "nil");
}

/// Splits the screen in two 640x800 monitors.
fn split_screen(conn: &RustConnection) {
    let root = conn.setup().roots[0].root;
    for (name, x) in [("xtest-left", 0), ("xtest-right", 640)] {
        let name = conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
        // (the left one takes over the real output, or it would still cover both)
        let outputs =
            if x == 0 { conn.randr_get_screen_resources(root).unwrap().reply().unwrap().outputs } else { vec![] };
        let m = MonitorInfo {
            name,
            primary: x == 0,
            automatic: false,
            x,
            y: 0,
            width: 640,
            height: 800,
            width_in_millimeters: 170,
            height_in_millimeters: 212,
            outputs,
        };
        conn.randr_set_monitor(root, m).unwrap();
    }
    conn.flush().unwrap();
}

fn fullscreen_on_two_monitors(mode: &str) {
    let s = Session::start(mode);
    let conn = s.connect();
    split_screen(&conn);
    s.expect("return de.monitor.count()", "2");
    let go_to = |i: u32| {
        // (focus() moves by a number of monitors)
        s.msg(&format!("if de.monitor.current() ~= {i} then de.monitor.focus(1) end"));
        s.expect("return de.monitor.current()", &i.to_string());
    };
    let place = |w: Window| {
        let g = conn.get_geometry(w).unwrap().reply().unwrap();
        (g.x, g.y, g.width, g.height)
    };
    go_to(1);
    let a = open_window(&conn, "a");
    s.expect("return #de.clients()", "1");
    s.msg(&lua_client("a", "c:set_fullscreen(true)"));
    eventually(&s, "a fills the left monitor", || place(a) == (0, 0, 640, 800));
    go_to(2);
    let b = open_window(&conn, "b");
    s.expect("return #de.clients()", "2");
    s.msg(&lua_client("b", "c:focus()"));
    s.msg(&lua_client("b", "c:set_fullscreen(true)"));
    eventually(&s, "b fills the right monitor", || place(b) == (640, 0, 640, 800));
    // neither disturbs the other
    s.msg(&lua_client("a", "c:focus()"));
    s.expect(&is_fullscreen("b"), "true");
    assert_eq!((place(a), place(b)), ((0, 0, 640, 800), (640, 0, 640, 800)), "{}", s.log());
    s.msg(&lua_client("a", "c:set_fullscreen(false)"));
    s.expect(&is_fullscreen("a"), "false");
    s.expect(&is_fullscreen("b"), "true");
    assert_eq!(place(b), (640, 0, 640, 800));
}

#[test]
fn fullscreen_on_two_monitors_classic() {
    fullscreen_on_two_monitors("classic");
}

#[test]
fn fullscreen_on_two_monitors_tectonic() {
    fullscreen_on_two_monitors("tectonic");
}

/// A wallpaper set by feh and the like stays, also when mlcde restarts drawing.
#[test]
fn another_programs_wallpaper_is_kept() {
    let s = Session::start("classic");
    let conn = s.connect();
    let screen = &conn.setup().roots[0];
    let root = screen.root;
    let atom = conn.intern_atom(false, b"_XROOTPMAP_ID").unwrap().reply().unwrap().atom;
    let current = || {
        let r = conn.get_property(false, root, atom, AtomEnum::PIXMAP, 0, 1).unwrap().reply().unwrap();
        r.value32().and_then(|mut v| v.next()).unwrap_or(0)
    };
    eventually(&s, "the default wallpaper is set", || current() != 0);
    // ours is being drawn while the other program sets its own
    let pm = conn.generate_id().unwrap();
    conn.create_pixmap(screen.root_depth, pm, root, 1280, 800).unwrap();
    let gc = conn.generate_id().unwrap();
    let red = x11rb::protocol::xproto::CreateGCAux::new().foreground(0xff0000);
    conn.create_gc(gc, pm, &red).unwrap();
    let all = x11rb::protocol::xproto::Rectangle { x: 0, y: 0, width: 1280, height: 800 };
    conn.poly_fill_rectangle(pm, gc, &[all]).unwrap();
    conn.change_property32(PropMode::REPLACE, root, atom, AtomEnum::PIXMAP, &[pm]).unwrap();
    conn.flush().unwrap();
    // the space between the bar's islands shows it
    let bar_pixel = || {
        let tree = conn.query_tree(root).unwrap().reply().unwrap().children;
        tree.into_iter().find_map(|w| {
            let g = conn.get_geometry(w).unwrap().reply().ok()?;
            if (g.x, g.y, g.width) != (0, 0, 1280) || g.height > 60 {
                return None;
            }
            let f = x11rb::protocol::xproto::ImageFormat::Z_PIXMAP;
            let i = conn.get_image(f, w, 2, 1, 1, 1, !0).unwrap().reply().ok()?;
            Some([i.data[2], i.data[1], i.data[0]])
        })
    };
    eventually(&s, "the bar follows it", || bar_pixel() == Some([255, 0, 0]));
    s.msg("de.config { gap = 12 }");
    s.expect("return de.get_config().gap_inner", "12");
    assert_eq!(current(), pm);
}

/// A wallpaper set by another program (feh) isn't drawn over by the default.
#[test]
fn keeps_a_wallpaper_set_by_another_program() {
    let s = Session::start("classic");
    let conn = s.connect();
    let screen = &conn.setup().roots[0];
    let root = screen.root;
    let atom = conn.intern_atom(false, b"_XROOTPMAP_ID").unwrap().reply().unwrap().atom;
    let shown = || {
        let r = conn.get_property(false, root, atom, AtomEnum::PIXMAP, 0, 1).unwrap().reply().unwrap();
        r.value32().and_then(|mut v| v.next())
    };
    eventually(&s, "the default wallpaper", || shown().is_some());
    let default = shown();
    let pm = conn.generate_id().unwrap();
    conn.create_pixmap(screen.root_depth, pm, root, 1280, 800).unwrap();
    // while another preset is being drawn
    s.msg("de.config { wallpaper = 'preset:nebula' }");
    conn.change_property32(PropMode::REPLACE, root, atom, AtomEnum::PIXMAP, &[pm]).unwrap();
    conn.flush().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let now = shown();
    assert_ne!(now, default);
    // either ours finished first and was replaced, or it gave way
    assert_eq!(now, Some(pm), "{}", s.log());
    s.expect("return 'alive'", "alive");
}

/// Tectonic: switching to a monitor works whether it is empty or not.
#[test]
fn focus_moves_between_monitors_tectonic() {
    let s = Session::start("tectonic");
    let conn = s.connect();
    split_screen(&conn);
    s.expect("return de.monitor.count()", "2");
    s.msg("if de.monitor.current() ~= 1 then de.monitor.focus(1) end");
    open_window(&conn, "a");
    s.expect("return #de.clients()", "1");
    s.expect(&lua_client("a", "return tostring(c.focused)"), "true");
    s.msg("de.monitor.focus(1)");
    s.expect("return de.monitor.current()", "2");
    s.expect(&lua_client("a", "return tostring(c.focused)"), "false");
    // and it stays there
    std::thread::sleep(Duration::from_millis(400));
    s.expect("return de.monitor.current()", "2");
    // a new window opens there
    open_window(&conn, "b");
    s.expect(&lua_client("b", "return tostring(c.focused and c.geometry.x >= 640)"), "true");
    s.msg("de.monitor.focus(1)");
    s.expect(&lua_client("a", "return tostring(c.focused)"), "true");
    s.msg("de.monitor.focus(1)");
    s.expect(&lua_client("b", "return tostring(c.focused)"), "true");
}
