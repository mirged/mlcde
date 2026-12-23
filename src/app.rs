//! Main loop: X events, timers, IPC, and running queued Lua work.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use mlua::{Function, Lua, MultiValue, Table, Value};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::ipc::Ipc;
use crate::layout::{self, Rect};
use crate::lua_api::{self, Shared};
use crate::wm::{Arg, Core, LayoutKind, Signal};

pub const PRELUDE: &str = include_str!("../lua/prelude.lua");
pub const DEFAULT_CONFIG: &str = include_str!("../lua/default.lua");
pub const SETTINGS: &str = include_str!("../lua/settings.lua");

fn load_prelude(lua: &Lua, core: &Shared) {
    if let Err(e) = lua.load(PRELUDE).set_name("@prelude.lua").exec() {
        report(core, "prelude", e);
    }
    if let Err(e) = lua.load(SETTINGS).set_name("@settings.lua").exec() {
        report(core, "settings", e);
    }
}

pub fn config_path(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(p) = explicit {
        return p;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
    base.join("mlcde").join("init.lua")
}

fn args_to_lua(lua: &Lua, core: &Shared, args: Vec<Arg>) -> mlua::Result<MultiValue> {
    let mut out = Vec::with_capacity(args.len());
    for a in args {
        out.push(match a {
            Arg::Client(w) => lua_api::client_value(lua, core, w)?,
            Arg::Int(i) => Value::Integer(i),
            Arg::Num(n) => Value::Number(n),
            Arg::Str(s) => Value::String(lua.create_string(&s)?),
            Arg::Bool(b) => Value::Boolean(b),
            Arg::Nil => Value::Nil,
        });
    }
    Ok(MultiValue::from_vec(out))
}

fn report(core: &Shared, what: &str, e: mlua::Error) {
    // Show only the first line of tracebacks in the bar; full error on stderr.
    let full = e.to_string();
    crate::log::error!("lua", "{what}: {full}");
    let short = full.lines().next().unwrap_or("").to_string();
    core.borrow_mut().report_error(format!("{what}: {short}"));
}

/// Runs one step of the main loop; a panic in it is logged, shown in the bar
/// and survived instead of ending the X session (issue #5). Unwinding
/// releases the `RefCell` borrows the step held.
fn guarded<R>(core: &Shared, what: &str, f: impl FnOnce() -> R) -> Option<R> {
    guarded_as(core, what, || what.to_string(), f)
}

/// [`guarded`], timed for the latency probe (#42) under `label` (built only
/// when this is the slowest step of the turn).
fn guarded_as<R>(core: &Shared, what: &str, label: impl FnOnce() -> String, f: impl FnOnce() -> R) -> Option<R> {
    let t = std::time::Instant::now();
    let r = guarded_inner(core, what, f);
    crate::latency::step(t.elapsed(), label);
    r
}

/// What an X event is, for the latency probe.
fn event_name(ev: &Event) -> &'static str {
    match ev {
        Event::ButtonPress(_) => "X ButtonPress",
        Event::ButtonRelease(_) => "X ButtonRelease",
        Event::KeyPress(_) => "X KeyPress",
        Event::KeyRelease(_) => "X KeyRelease",
        Event::MotionNotify(_) => "X MotionNotify",
        Event::EnterNotify(_) => "X EnterNotify",
        Event::MapRequest(_) => "X MapRequest",
        Event::ConfigureRequest(_) => "X ConfigureRequest",
        Event::ConfigureNotify(_) => "X ConfigureNotify",
        Event::UnmapNotify(_) => "X UnmapNotify",
        Event::DestroyNotify(_) => "X DestroyNotify",
        Event::PropertyNotify(_) => "X PropertyNotify",
        Event::ClientMessage(_) => "X ClientMessage",
        Event::Expose(_) => "X Expose",
        Event::FocusIn(_) => "X FocusIn",
        Event::SelectionRequest(_) => "X SelectionRequest",
        Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => "X RandR",
        Event::DamageNotify(_) => "X DamageNotify",
        _ => "X event",
    }
}

fn guarded_inner<R>(core: &Shared, what: &str, f: impl FnOnce() -> R) -> Option<R> {
    match crate::log::catch(f) {
        Ok(r) => Some(r),
        Err(msg) => {
            if let Ok(mut c) = core.try_borrow_mut() {
                c.report_error(format!("internal error in {what}: {msg} (details in the log)"));
            }
            None
        }
    }
}

fn run_signal(lua: &Lua, core: &Shared, sig: Signal) {
    let _watchdog = crate::watchdog::guard();
    match sig {
        Signal::Hook(name, args) => {
            // Hooks are queued: a window can be unmanaged before its hook runs
            // (a popup that closes at once). Its handlers would get `nil` in
            // place of the client, so the event is dropped instead.
            let gone = |a: &Arg| matches!(a, Arg::Client(w) if !core.borrow().clients.contains_key(w));
            if args.iter().any(gone) {
                return;
            }
            let fns: Vec<Function> = core.borrow().hooks.get(name).cloned().unwrap_or_default();
            for f in fns {
                let r = args_to_lua(lua, core, args.clone()).and_then(|a| f.call::<()>(a));
                if let Err(e) = r {
                    report(core, &format!("hook '{name}'"), e);
                }
            }
        }
        Signal::Call(f, args) => {
            if let Err(e) = args_to_lua(lua, core, args).and_then(|a| f.call::<()>(a)) {
                report(core, "lua", e);
            }
        }
        Signal::WidgetUpdate(name) => {
            let update = core.borrow().widgets.iter().find(|w| w.name == name).and_then(|w| w.update.clone());
            let Some(f) = update else { return };
            match f.call::<Value>(()).and_then(lua_api::parse_segments) {
                Ok(segs) => {
                    let mut c = core.borrow_mut();
                    if let Some(w) = c.widgets.iter_mut().find(|w| w.name == name) {
                        w.content = segs;
                        c.dirty_bar = true;
                    }
                }
                Err(e) => report(core, &format!("widget '{name}'"), e),
            }
        }
    }
}

struct Job {
    mi: usize,
    ws: usize,
    area: Rect,
    wins: Vec<x11rb::protocol::xproto::Window>,
    layout: usize,
    nmaster: usize,
    ratio: f32,
}

fn arrange(lua: &Lua, core: &Shared) {
    if core.borrow().tectonic() {
        let mut c = core.borrow_mut();
        c.dirty_layout = false;
        c.apply_world();
        return;
    }
    let jobs: Vec<Job> = {
        let mut c = core.borrow_mut();
        c.dirty_layout = false;
        (0..c.monitors.len())
            .map(|mi| {
                let ws = c.monitors[mi].ws;
                let w = &c.workspaces[ws];
                Job {
                    mi,
                    ws,
                    area: c.work_area(mi),
                    wins: c.tiled_clients(ws),
                    layout: w.layout,
                    nmaster: w.nmaster,
                    ratio: w.ratio,
                }
            })
            .collect()
    };
    let mut results = vec![];
    for job in jobs {
        let kind = {
            let c = core.borrow();
            match &c.layouts.get(job.layout).map(|l| &l.kind) {
                Some(LayoutKind::Builtin(b)) => Ok(*b),
                Some(LayoutKind::Lua(f)) => Err(Some(f.clone())),
                None => Err(None),
            }
        };
        let (gap_out, smart) = {
            let c = core.borrow();
            (c.cfg.gap_outer, c.cfg.smart_gaps && job.wins.len() == 1)
        };
        let inner_area = job.area.inset(if smart { 0 } else { gap_out });
        let params = layout::Params { n: job.wins.len(), nmaster: job.nmaster, ratio: job.ratio };
        let rects = match kind {
            Ok(b) => layout::arrange(b, inner_area, &params),
            Err(Some(f)) => match call_lua_layout(lua, core, &f, &job, inner_area) {
                Ok(r) => Some(r),
                Err(e) => {
                    report(core, "layout", e);
                    layout::arrange(layout::Builtin::Tile, inner_area, &params)
                }
            },
            Err(None) => layout::arrange(layout::Builtin::Tile, inner_area, &params),
        };
        results.push((job.mi, job.area, job.wins, rects));
    }
    core.borrow_mut().apply_arrangement(results);
}

fn call_lua_layout(lua: &Lua, core: &Shared, f: &Function, job: &Job, area: Rect) -> mlua::Result<Vec<Rect>> {
    if job.wins.is_empty() {
        return Ok(vec![]);
    }
    let ctx: Table = lua.create_table()?;
    ctx.set("x", area.x)?;
    ctx.set("y", area.y)?;
    ctx.set("w", area.w)?;
    ctx.set("h", area.h)?;
    ctx.set("n", job.wins.len())?;
    ctx.set("master_count", job.nmaster)?;
    ctx.set("master_ratio", job.ratio)?;
    ctx.set("workspace", job.ws + 1)?;
    ctx.set("monitor", job.mi + 1)?;
    let clients = lua.create_table()?;
    for &w in &job.wins {
        clients.push(lua_api::client_value(lua, core, w)?)?;
    }
    ctx.set("clients", clients)?;
    let _watchdog = crate::watchdog::guard();
    let out: Table = f.call(ctx)?;
    out.sequence_values::<Value>().map(|v| v.and_then(lua_api::parse_rect)).collect()
}

/// Runs everything that has been queued until the state settles.
/// Returns true if windows were rearranged.
fn settle(lua: &Lua, core: &Shared) -> bool {
    let mut arranged = false;
    for _ in 0..32 {
        loop {
            let sig = core.borrow_mut().signals.pop_front();
            match sig {
                Some(s) => {
                    let label = || match &s {
                        Signal::Hook(name, _) => format!("hook {name}"),
                        Signal::Call(f, _) => {
                            let i = f.info();
                            match (i.source, i.line_defined) {
                                (Some(src), Some(l)) => format!("Lua function at {src}:{l}"),
                                _ => "a Lua callback".into(),
                            }
                        }
                        Signal::WidgetUpdate(n) => format!("widget {n}"),
                        #[allow(unreachable_patterns)]
                        _ => "a Lua callback".into(),
                    };
                    let label = label();
                    guarded_as(core, "a Lua callback", || label, || run_signal(lua, core, s));
                }
                None => break,
            }
        }
        guarded(core, "layout", || {
            if core.borrow().dirty_grabs {
                core.borrow_mut().regrab();
            }
            if core.borrow().dirty_layout {
                core.borrow_mut().one_fullscreen_each();
                arrange(lua, core);
                arranged = true;
            }
            core.borrow_mut().map_pending();
        });
        let c = core.borrow();
        if c.signals.is_empty() && !c.dirty_layout && !c.dirty_grabs {
            break;
        }
    }
    guarded(core, "drawing", || {
        let mut c = core.borrow_mut();
        if c.dirty_bar {
            c.draw_bars();
        }
        c.notify_update();
        if c.dirty_wallpaper && c.started {
            c.dirty_wallpaper = false;
            c.apply_wallpaper();
        }
        if c.dirty_zoom {
            c.draw_zoom();
        }
    });
    let _ = core.borrow().conn.flush();
    arranged
}

fn load_config(lua: &Lua, core: &Shared, path: &Path) {
    // Configs may run slow commands at startup (de.util.read): allow more time.
    let _watchdog = crate::watchdog::guard_scaled(10);
    load_prelude(lua, core);
    if let Some(dir) = path.parent() {
        let _ = lua
            .load(format!(
                "package.path = {:?} .. '/?.lua;' .. {:?} .. '/?/init.lua;' .. package.path",
                dir.display().to_string(),
                dir.display().to_string()
            ))
            .exec();
    }
    let user = std::fs::read_to_string(path);
    let result = match &user {
        Ok(src) => lua.load(src.as_str()).set_name(format!("@{}", path.display())).exec(),
        Err(_) => {
            crate::log::info!("wm", "no config at {}, using built-in default", path.display());
            lua.load(DEFAULT_CONFIG).set_name("@default.lua").exec()
        }
    };
    if let Err(e) = result {
        report(core, "config", e);
        if user.is_ok() {
            // Fall back to defaults so the session stays usable.
            {
                let mut c = core.borrow_mut();
                let err = c.error.clone();
                c.keys.clear();
                c.buttons.clear();
                c.hooks.clear();
                c.timers.clear();
                c.widgets.clear();
                c.cfg = Default::default();
                c.error = err;
            }
            load_prelude(lua, core);
            if let Err(e) = lua.load(DEFAULT_CONFIG).set_name("@default.lua").exec() {
                report(core, "default config", e);
            }
        }
    }
}

fn poll_fds(fds: &mut [libc::pollfd], timeout: Option<Duration>) {
    let ms = timeout.map(|d| d.as_millis().min(i32::MAX as u128) as i32 + 1).unwrap_or(-1);
    unsafe {
        libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms);
    }
}

/// On quit, ask every window that supports WM_DELETE_WINDOW to close and give the
/// apps up to `limit` to exit. Without this, ending the session kills them along
/// with the X server, and apps like Chrome lose unsaved cookies and session state.
fn close_clients_gracefully(core: &Shared, limit: Duration) {
    use std::os::fd::AsRawFd;
    let wins: Vec<_> = core.borrow().clients.iter().filter(|(_, c)| c.can_delete).map(|(w, _)| *w).collect();
    if wins.is_empty() {
        return;
    }
    for w in &wins {
        core.borrow_mut().close(*w);
    }
    let _ = core.borrow().conn.flush();
    let xfd = core.borrow().conn.stream().as_raw_fd();
    let deadline = std::time::Instant::now() + limit;
    loop {
        // (the borrow must end before handle_event borrows mutably)
        loop {
            let ev = core.borrow().conn.poll_for_event();
            match ev {
                Ok(Some(ev)) => core.borrow_mut().handle_event(ev),
                _ => break,
            }
        }
        if !core.borrow().clients.values().any(|c| c.can_delete) {
            break;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let mut fds = [libc::pollfd { fd: xfd, events: libc::POLLIN, revents: 0 }];
        poll_fds(&mut fds, Some((deadline - now).min(Duration::from_millis(100))));
    }
}

pub fn run(config: Option<PathBuf>) -> Result<(), String> {
    use std::os::fd::AsRawFd;

    let is_restart = std::env::var_os("MLCDE_RESTART").is_some();
    crate::log::init(!is_restart);
    crate::log::info!(
        "wm",
        "mlcde {} {} (log: {})",
        env!("CARGO_PKG_VERSION"),
        if is_restart { "restarting in place" } else { "starting" },
        crate::log::file_path().map_or("none".into(), |p| p.display().to_string())
    );

    // Retry briefly: when started right after an X server (e.g. `Xephyr :2 & mlcde`),
    // the server may not be accepting connections yet.
    let mut attempt = 0;
    let (conn, screen) = loop {
        match RustConnection::connect(None) {
            Ok(c) => break c,
            Err(e) if attempt < 30 => {
                attempt += 1;
                if attempt == 1 {
                    crate::log::warn!("wm", "waiting for display ({e})");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("cannot open display: {e}")),
        }
    };
    let xfd = conn.stream().as_raw_fd();
    let core: Shared = Rc::new(RefCell::new(Core::new(conn, screen)?));
    if let Some(p) = crate::log::take_crash_report() {
        crate::log::warn!("wm", "the previous session crashed; report: {}", p.display());
        core.borrow_mut().report_error(format!("mlcde crashed last session; see {}", p.display()));
    }
    // SAFETY: single-threaded at this point.
    unsafe { std::env::remove_var("MLCDE_RESTART") };

    // mlcde is an X11 session. When it runs nested (Xephyr) inside a Wayland
    // desktop, it inherits WAYLAND_DISPLAY, and Qt/GTK/winit apps it launches
    // (konsole, alacritty, kitty, ...) would open on the host desktop instead.
    // SAFETY: single-threaded at this point.
    unsafe {
        std::env::remove_var("WAYLAND_DISPLAY");
        std::env::remove_var("WAYLAND_SOCKET");
        std::env::set_var("XDG_SESSION_TYPE", "x11");
    }

    let mut ipc = Ipc::bind().map_err(|e| format!("ipc: {e}"))?;
    unsafe { std::env::set_var("MLCDE_SOCKET", &ipc.path) };

    let lua = Lua::new();
    crate::watchdog::install(&lua).map_err(|e| e.to_string())?;
    lua_api::install(&lua, &core, is_restart).map_err(|e| e.to_string())?;
    let path = config_path(config);
    load_config(&lua, &core, &path);

    core.borrow_mut().start();
    // Machine-managed settings (settings.lua) go on top of init.lua.
    let startup: mlua::Result<()> = (|| {
        let _watchdog = crate::watchdog::guard_scaled(10);
        let s: Table = lua.globals().get::<Table>("de")?.get("settings")?;
        s.get::<Function>("_startup")?.call(())
    })();
    if let Err(e) = startup {
        report(&core, "settings", e);
    }
    if is_restart && let Ok(v) = std::env::var("MLCDE_VIEW") {
        let mut c = core.borrow_mut();
        for (i, ws) in v.split(',').filter_map(|s| s.parse::<usize>().ok()).enumerate() {
            if i < c.monitors.len() && ws < c.workspaces.len() {
                c.monitors[i].ws = ws;
            }
        }
        c.dirty_layout = true;
    }
    {
        let c = core.borrow();
        let mons: Vec<String> =
            c.monitors.iter().map(|m| format!("{}x{}+{}+{}", m.rect.w, m.rect.h, m.rect.x, m.rect.y)).collect();
        crate::log::info!("wm", "screen {}x{}, monitors: {}", c.screen_w, c.screen_h, mons.join(", "));
    }
    core.borrow_mut().emit("startup", vec![]);

    let mut pending: Vec<Event> = vec![];
    // A turn runs from poll returning to the end of drawing (#42): what
    // runs right after poll (IPC, finished screenshots) counts too.
    let mut turn = std::time::Instant::now();
    loop {
        // 1. X events
        loop {
            let ev = if pending.is_empty() { core.borrow().conn.poll_for_event() } else { Ok(Some(pending.remove(0))) };
            match ev {
                Ok(Some(ev)) => {
                    let name = event_name(&ev);
                    guarded_as(&core, "event handling", || name.to_string(), || core.borrow_mut().handle_event(ev));
                }
                Ok(None) => break,
                Err(e) => return Err(format!("X connection lost: {e}")),
            }
        }
        guarded(&core, "timers", || {
            core.borrow_mut().fire_timers();
            core.borrow_mut().procs_poll();
        });

        // 2. Lua work, layout, drawing
        let arranged = settle(&lua, &core);
        if !core.borrow().running {
            break;
        }
        guarded(&core, "game mode", || core.borrow_mut().game_update());
        guarded(&core, "the compositor", || core.borrow_mut().comp_update());
        let took = turn.elapsed();
        turn = std::time::Instant::now();
        if let Some((what, step)) = crate::latency::end_turn(took) {
            crate::log::warn!(
                "wm",
                "slow main-loop turn: {} ms (slowest: {what}, {} ms)",
                took.as_millis(),
                step.as_millis()
            );
            if took >= crate::latency::STALL
                && let Ok(mut c) = core.try_borrow_mut()
            {
                c.telemetry.stall(took.as_millis() as u64, &what);
            }
        }
        if arranged {
            // Drop EnterNotify events caused by our own window moves.
            let c = core.borrow();
            let _ = x11rb::protocol::xproto::ConnectionExt::get_input_focus(&c.conn).map(|ck| ck.reply());
            while let Ok(Some(ev)) = c.conn.poll_for_event() {
                if !matches!(ev, Event::EnterNotify(_)) {
                    pending.push(ev);
                }
            }
            if !pending.is_empty() {
                continue;
            }
        }

        // 3. Wait for X, IPC or the next timer
        if let Ok(Some(ev)) = core.borrow().conn.poll_for_event() {
            pending.push(ev);
            continue;
        }
        let timeout = {
            let t = core.borrow().next_timeout();
            let ipc_t = ipc.deadline().map(|d| d.saturating_duration_since(std::time::Instant::now()));
            match (t, ipc_t) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        };
        let shots_fd = core.borrow().shots.fd();
        let ipc_fds = ipc.poll_fds();
        let proc_fds = core.borrow().procs.fds();
        let n_ipc = ipc_fds.len();
        let mut fds: Vec<libc::pollfd> = [xfd, shots_fd]
            .into_iter()
            .chain(ipc_fds)
            .chain(proc_fds)
            .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 })
            .collect();
        poll_fds(&mut fds, timeout);
        turn = std::time::Instant::now();
        if fds[2..2 + n_ipc].iter().any(|f| f.revents != 0) || ipc.deadline().is_some() {
            guarded(&core, "IPC", || ipc.handle(&lua, &core));
        }
        if fds[1].revents & libc::POLLIN != 0 {
            guarded(&core, "screenshots", || core.borrow_mut().shots_finish());
            guarded(&core, "wallpaper", || core.borrow_mut().wallpaper_finish());
            guarded(&core, "notifications", || core.borrow_mut().notify_poll());
        }
    }

    let restart = core.borrow().restart;
    if restart {
        core.borrow_mut().comp_stop();
        core.borrow().persist_world();
        let view: Vec<String> = core.borrow().monitors.iter().map(|m| m.ws.to_string()).collect();
        drop(ipc);
        core.borrow().sync();
        use std::os::unix::process::CommandExt;
        // After the binary was replaced (rebuilt/reinstalled), /proc/self/exe reads
        // "<path> (deleted)": exec the new file at the original path instead.
        let exe = std::env::current_exe()
            .ok()
            .map(|p| {
                let s = p.to_string_lossy();
                PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s).to_string())
            })
            .filter(|p| p.exists())
            .or_else(|| std::env::args_os().next().map(PathBuf::from))
            .ok_or("restart failed: cannot find own executable")?;
        let err = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .env("MLCDE_RESTART", "1")
            .env("MLCDE_VIEW", view.join(","))
            .env("MLCDE_MODE", core.borrow().cfg.mode.name())
            .exec();
        return Err(format!("restart failed: {err}"));
    }
    close_clients_gracefully(&core, Duration::from_secs(5));
    core.borrow_mut().cleanup();
    Ok(())
}

pub fn eval_lua(lua: &Lua, code: &str) -> String {
    let _watchdog = crate::watchdog::guard();
    // REPL-like: try as an expression first, then as statements.
    let chunk = lua.load(format!("return {code}")).set_name("=ipc");
    let res = match chunk.into_function() {
        Ok(f) => f.call::<MultiValue>(()),
        Err(_) => lua.load(code).set_name("=ipc").eval::<MultiValue>(),
    };
    match res {
        Ok(vals) => {
            let tostring: Option<Function> = lua.globals().get("tostring").ok();
            vals.into_iter()
                .map(|v| match &tostring {
                    Some(ts) => ts.call::<String>(v).unwrap_or_default(),
                    None => format!("{v:?}"),
                })
                .collect::<Vec<_>>()
                .join("\t")
        }
        Err(e) => format!("error: {e}"),
    }
}
