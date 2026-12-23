//! The `de` Lua module: everything user configs and scripts can touch.

use std::cell::RefCell;
use std::rc::Rc;

use mlua::{
    AnyUserData, FromLuaMulti, Function, IntoLuaMulti, Lua, MetaMethod, Table, UserData, UserDataFields,
    UserDataMethods, Value, Variadic,
};
use x11rb::protocol::xproto::Window;

use crate::config::parse_color;
use crate::keys;
use crate::layout::Rect;
use crate::wm::{
    Arg, ButtonAction, ButtonBinding, Core, KeyBinding, LayoutDef, LayoutKind, Segment, Signal, TimerAction, Widget,
};

pub type Shared = Rc<RefCell<Core>>;

/// The events `de.on` accepts (and `de.emit` can raise).
const EVENTS: &[&str] = &[
    "startup",
    "manage",
    "unmanage",
    "focus",
    "workspace",
    "layout",
    "title",
    "urgent",
    "bar_click",
    "monitors",
    "camera_move",
    "geometry_change",
    "zoom",
    "output",
    "input_device",
    "idle",
    "notification",
    "screenshot",
    "gamemode",
];

fn rt(msg: impl Into<String>) -> mlua::Error {
    mlua::Error::runtime(msg.into())
}

/// Wraps a closure operating on `&mut Core` as a Lua function.
fn func<A, R, F>(lua: &Lua, core: &Shared, f: F) -> mlua::Result<Function>
where
    A: FromLuaMulti,
    R: IntoLuaMulti,
    F: Fn(&Lua, &mut Core, A) -> mlua::Result<R> + 'static,
{
    let core = core.clone();
    lua.create_function(move |lua, a: A| {
        let mut c = core.try_borrow_mut().map_err(|_| rt("de API called re-entrantly"))?;
        f(lua, &mut c, a)
    })
}

// ----------------------------------------------------------------------
// Clients

#[derive(Clone)]
pub struct LuaClient {
    pub win: Window,
    pub core: Shared,
}

impl LuaClient {
    fn read<R>(&self, f: impl FnOnce(&Core, &crate::wm::Client) -> R) -> Option<R> {
        let core = self.core.borrow();
        core.clients.get(&self.win).map(|c| f(&core, c))
    }
    fn write(&self, f: impl FnOnce(&mut Core, Window)) -> mlua::Result<()> {
        let mut core = self.core.try_borrow_mut().map_err(|_| rt("de API called re-entrantly"))?;
        if core.clients.contains_key(&self.win) {
            f(&mut core, self.win);
        }
        Ok(())
    }
}

impl UserData for LuaClient {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("id", |_, this| Ok(this.win));
        fields.add_field_method_get("valid", |_, this| Ok(this.read(|_, _| ()).is_some()));
        fields.add_field_method_get("class", |_, this| Ok(this.read(|_, c| c.class.clone())));
        fields.add_field_method_get("instance", |_, this| Ok(this.read(|_, c| c.instance.clone())));
        fields.add_field_method_get("title", |_, this| Ok(this.read(|_, c| c.title.clone())));
        fields.add_field_method_get("workspace", |_, this| Ok(this.read(|_, c| c.ws + 1)));
        fields.add_field_method_get("floating", |_, this| Ok(this.read(|_, c| c.floating)));
        fields.add_field_method_get("fullscreen", |_, this| Ok(this.read(|_, c| c.fullscreen)));
        fields.add_field_method_get("urgent", |_, this| Ok(this.read(|_, c| c.urgent)));
        fields.add_field_method_get("fixed", |_, this| Ok(this.read(|_, c| c.fixed)));
        fields.add_field_method_get("transient", |_, this| Ok(this.read(|_, c| c.transient_for.is_some())));
        fields.add_field_method_get("focused", |_, this| Ok(this.read(|core, c| core.focused == Some(c.win))));
        fields.add_field_method_get("visible", |_, this| Ok(this.read(|core, c| core.ws_monitor(c.ws).is_some())));
        fields.add_field_method_get("geometry", |lua, this| match this.read(|_, c| c.geom) {
            Some(g) => rect_table(lua, g).map(Value::Table),
            None => Ok(Value::Nil),
        });
        fields.add_field_method_get("pinned", |_, this| Ok(this.read(|_, c| c.pinned)));
        fields.add_field_method_get("pid", |_, this| Ok(this.read(|_, c| c.pid).flatten()));
        fields.add_field_method_get("bypass_compositor", |_, this| Ok(this.read(|_, c| c.bypass)));
        fields.add_field_method_get("responding", |_, this| Ok(this.read(|core, c| core.responding(c.win))));
        fields.add_field_method_get("sticky", |_, this| Ok(this.read(|core, c| core.is_sticky(c.win))));
        fields.add_field_method_get("hidden", |_, this| Ok(this.read(|_, c| c.hidden)));
        // _NET_WM_STATE atom names without the prefix, e.g. { "fullscreen", "above" }
        fields.add_field_method_get("states", |_, this| {
            Ok(this.read(|core, c| {
                c.net_state
                    .iter()
                    .filter_map(|&a| {
                        use x11rb::protocol::xproto::ConnectionExt;
                        let r = core.conn.get_atom_name(a).ok()?.reply().ok()?;
                        let n = String::from_utf8_lossy(&r.name).to_string();
                        n.strip_prefix("_NET_WM_STATE_").map(|s| s.to_lowercase())
                    })
                    .collect::<Vec<_>>()
            }))
        });
        fields.add_field_method_get("on_screen", |_, this| Ok(this.read(|core, c| core.on_screen(c.win))));
        // World position of the outer corner, and the client (inner) size, like `geometry`.
        fields.add_field_method_get("world_geometry", |lua, this| {
            match this.read(|core, c| (core.tectonic() && c.world.w > 0).then(|| world_to_api(core, c.world))) {
                Some(Some(g)) => rect_table(lua, g).map(Value::Table),
                _ => Ok(Value::Nil),
            }
        });
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("close", |_, this, ()| this.write(|c, w| c.close(w)));
        methods.add_method("kill", |_, this, ()| this.write(|c, w| c.kill(w)));
        methods.add_method("focus", |_, this, ()| {
            this.write(|c, w| {
                let ws = c.clients[&w].ws;
                if c.ws_monitor(ws).is_none() {
                    c.view(ws);
                }
                c.focus_and_reveal(w);
                c.dirty_layout = true;
            })
        });
        methods.add_method("reveal", |_, this, ()| {
            let mut r = false;
            this.write(|c, w| r = c.reveal(w, true))?;
            Ok(r)
        });
        methods.add_method("set_world_geometry", |_, this, (t, opts): (Table, Option<Table>)| {
            let settle = match &opts {
                Some(o) => o.get::<Option<bool>>("settle")?.unwrap_or(true),
                None => true,
            };
            let (x, y, w_, h): (Option<i32>, Option<i32>, Option<i32>, Option<i32>) =
                (t.get("x")?, t.get("y")?, t.get("w")?, t.get("h")?);
            this.write(|c, w| {
                if !c.tectonic() {
                    return;
                }
                let cur = world_to_api(c, c.clients[&w].world);
                let g = Rect::new(x.unwrap_or(cur.x), y.unwrap_or(cur.y), w_.unwrap_or(cur.w), h.unwrap_or(cur.h));
                let r = api_to_world(c, g);
                c.set_world_rect(w, r, settle);
            })
        });
        methods.add_method("nudge", |_, this, (dx, dy): (i32, i32)| {
            this.write(|c, w| {
                if !c.tectonic() {
                    return;
                }
                let mut r = c.clients[&w].world;
                r.x += dx;
                r.y += dy;
                c.telemetry.tax("move");
                c.telemetry.rescue_check(w);
                c.set_world_rect(w, r, true);
                c.reveal(w, false);
            })
        });
        methods.add_method("resize_by", |_, this, (dw, dh): (i32, i32)| {
            this.write(|c, w| {
                if !c.tectonic() {
                    return;
                }
                let mut r = c.clients[&w].world;
                r.w = (r.w + dw).max(60);
                r.h = (r.h + dh).max(40);
                c.telemetry.tax("resize");
                c.set_world_rect(w, r, true);
                c.reveal(w, false);
            })
        });
        methods.add_method("set_pinned", |_, this, b: bool| this.write(|c, w| c.set_pinned(w, b)));
        methods.add_method("set_sticky", |_, this, b: bool| this.write(|c, w| c.set_sticky(w, b)));
        methods.add_method("toggle_pinned", |_, this, ()| {
            this.write(|c, w| {
                let p = c.clients[&w].pinned;
                c.set_pinned(w, !p)
            })
        });
        methods.add_method("move_to", |_, this, ws: usize| this.write(|c, w| c.move_to_ws(w, ws.saturating_sub(1))));
        methods.add_method("set_floating", |_, this, b: bool| this.write(|c, w| c.set_floating(w, b)));
        methods.add_method("toggle_floating", |_, this, ()| {
            this.write(|c, w| {
                let f = c.clients[&w].floating;
                c.set_floating(w, !f)
            })
        });
        methods.add_method("set_fullscreen", |_, this, b: bool| this.write(|c, w| c.set_fullscreen(w, b)));
        methods.add_method("toggle_fullscreen", |_, this, ()| {
            this.write(|c, w| {
                let f = c.clients[&w].fullscreen;
                c.set_fullscreen(w, !f)
            })
        });
        methods.add_method("set_geometry", |_, this, t: Table| {
            let x: Option<i32> = t.get("x")?;
            let y: Option<i32> = t.get("y")?;
            let w_: Option<i32> = t.get("w")?;
            let h: Option<i32> = t.get("h")?;
            this.write(|c, w| {
                if c.tectonic() && !c.clients[&w].pinned {
                    // screen coordinates, like `geometry`; the window stays in the world
                    let (cx, cy) = c.world.camera.target_i();
                    let cur = world_to_api(c, c.clients[&w].world);
                    let g = Rect::new(
                        x.map(|v| v + cx).unwrap_or(cur.x),
                        y.map(|v| v + cy).unwrap_or(cur.y),
                        w_.unwrap_or(cur.w),
                        h.unwrap_or(cur.h),
                    );
                    let r = api_to_world(c, g);
                    c.set_world_rect(w, r, true);
                    return;
                }
                let Some(cl) = c.clients.get_mut(&w) else { return };
                cl.floating = true;
                let g = &mut cl.float_geom;
                g.x = x.unwrap_or(g.x);
                g.y = y.unwrap_or(g.y);
                g.w = w_.unwrap_or(g.w).max(1);
                g.h = h.unwrap_or(g.h).max(1);
                c.dirty_layout = true;
            })
        });
        methods.add_method("center", |_, this, ()| {
            this.write(|c, w| {
                if c.tectonic() && !c.clients[&w].pinned {
                    let vp = c.viewport(c.mon);
                    let mut r = c.clients[&w].world;
                    r.x = vp.x + (vp.w - r.w) / 2;
                    r.y = vp.y + (vp.h - r.h) / 2;
                    c.set_world_rect(w, r, true);
                    return;
                }
                let mi = c.monitor_for_rect(&c.clients[&w].float_geom);
                let a = c.work_area(mi);
                let Some(cl) = c.clients.get_mut(&w) else { return };
                let g = &mut cl.float_geom;
                g.x = a.x + (a.w - g.w) / 2;
                g.y = a.y + (a.h - g.h) / 2;
                c.dirty_layout = true;
            })
        });
        methods.add_method("zoom", |_, this, ()| {
            this.write(|c, w| {
                c.focus(Some(w));
                c.zoom()
            })
        });
        methods.add_method("raise", |_, this, ()| {
            this.write(|c, w| {
                use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt, StackMode};
                let _ = c.conn.configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            })
        });
        methods.add_method("set_border_color", |_, this, col: String| {
            let col = parse_color(&col).map_err(rt)?;
            this.write(|c, w| {
                use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt};
                let _ = c
                    .conn
                    .change_window_attributes(w, &ChangeWindowAttributesAux::new().border_pixel(col | 0xff00_0000));
            })
        });
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
            Ok(other.borrow::<LuaClient>().map(|o| o.win == this.win).unwrap_or(false))
        });
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(match this.read(|_, c| (c.class.clone(), c.title.clone())) {
                Some((class, title)) => format!("client<{:#x} {class} \"{title}\">", this.win),
                None => format!("client<{:#x} (gone)>", this.win),
            })
        });
    }
}

pub fn client_value(lua: &Lua, core: &Shared, win: Window) -> mlua::Result<Value> {
    if core.borrow().clients.contains_key(&win) {
        Ok(Value::UserData(lua.create_userdata(LuaClient { win, core: core.clone() })?))
    } else {
        Ok(Value::Nil)
    }
}

/// World rects are stored as outer boxes; the API speaks like `geometry`
/// (outer corner, client size).
fn world_to_api(core: &Core, r: Rect) -> Rect {
    let b = 2 * core.cfg.border_width as i32;
    Rect::new(r.x, r.y, r.w - b, r.h - b)
}

fn api_to_world(core: &Core, r: Rect) -> Rect {
    let b = 2 * core.cfg.border_width as i32;
    Rect::new(r.x, r.y, r.w.max(1) + b, r.h.max(1) + b)
}

fn client_arg(v: &Value) -> Option<Window> {
    match v {
        Value::UserData(ud) => ud.borrow::<LuaClient>().ok().map(|c| c.win),
        Value::Integer(i) => Some(*i as Window),
        _ => None,
    }
}

fn rect_table(lua: &Lua, r: Rect) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("x", r.x)?;
    t.set("y", r.y)?;
    t.set("w", r.w)?;
    t.set("h", r.h)?;
    Ok(t)
}

pub fn parse_rect(v: Value) -> mlua::Result<Rect> {
    let t = match v {
        Value::Table(t) => t,
        o => return Err(rt(format!("layout must return rects, got {}", o.type_name()))),
    };
    let get = |k: &str, i: i64| -> mlua::Result<i32> {
        let v: Option<f64> = t.get(k)?;
        match v {
            Some(v) => Ok(v.round() as i32),
            None => Ok(t.get::<Option<f64>>(i)?.ok_or_else(|| rt(format!("rect missing '{k}'")))?.round() as i32),
        }
    };
    Ok(Rect::new(get("x", 1)?, get("y", 2)?, get("w", 3)?, get("h", 4)?))
}

/// Converts a widget's Lua value into bar segments.
pub fn parse_segments(v: Value) -> mlua::Result<Vec<Segment>> {
    fn one(t: &Table) -> mlua::Result<Segment> {
        let col = |k: &str| -> mlua::Result<Option<u32>> {
            match t.get::<Option<String>>(k)? {
                Some(s) => parse_color(&s).map(Some).map_err(rt),
                None => Ok(None),
            }
        };
        let icon = t.get::<Option<String>>("icon")?.filter(|i| crate::icons::exists(i));
        Ok(Segment { icon, text: t.get::<Option<String>>("text")?.unwrap_or_default(), fg: col("fg")?, bg: col("bg")? })
    }
    Ok(match v {
        Value::Nil | Value::Boolean(false) => vec![],
        Value::String(s) => vec![Segment { text: s.to_str()?.to_string(), ..Default::default() }],
        Value::Integer(_) | Value::Number(_) => {
            vec![Segment { text: v.to_string()?, ..Default::default() }]
        }
        Value::Table(t) => {
            if t.contains_key("text")? || t.contains_key("icon")? {
                vec![one(&t)?]
            } else {
                let mut out = vec![];
                for item in t.sequence_values::<Value>() {
                    match item? {
                        Value::Table(s) => out.push(one(&s)?),
                        Value::String(s) => out.push(Segment { text: s.to_str()?.to_string(), ..Default::default() }),
                        o => return Err(rt(format!("bad widget segment: {}", o.type_name()))),
                    }
                }
                out
            }
        }
        o => return Err(rt(format!("widget must return string or table, got {}", o.type_name()))),
    })
}

// ----------------------------------------------------------------------
// Process helpers

pub fn spawn(cmd: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    // Double fork through sh so children are re-parented to init (no zombies).
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg("/bin/sh -c \"$0\" >/dev/null 2>&1 </dev/null &").arg(cmd).stdin(Stdio::null());
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    c.status().map(|_| ())
}

// ----------------------------------------------------------------------
// Installation

fn animate_opt(opts: &Option<Table>) -> mlua::Result<bool> {
    Ok(match opts {
        Some(o) => o.get::<Option<bool>>("animate")?.unwrap_or(true),
        None => true,
    })
}

fn need_tectonic(c: &Core, what: &str) -> mlua::Result<()> {
    if c.tectonic() { Ok(()) } else { Err(rt(format!("{what}: only available with mode = \"tectonic\""))) }
}

/// `de.camera`, `de.bookmark`, `de.tectonic`, `de.overview`, `de.mode`.
fn install_world(lua: &Lua, core: &Shared, de: &Table) -> mlua::Result<()> {
    de.set("mode", func(lua, core, |_, c, ()| Ok(c.cfg.mode.name()))?)?;
    de.set("overview", func(lua, core, |_, c, ()| c.zoom_toggle().map_err(rt))?)?;

    let zoom = lua.create_table()?;
    zoom.set("get", func(lua, core, |_, c, ()| Ok(c.zoom_scale()))?)?;
    zoom.set("is_open", func(lua, core, |_, c, ()| Ok(c.zoom.is_some()))?)?;
    zoom.set(
        "set",
        func(lua, core, |_, c, (s, opts): (f64, Option<Table>)| {
            if s.is_nan() || s <= 0.0 {
                return Err(rt("zoom.set: scale must be > 0"));
            }
            c.zoom_to(crate::zoom::ZoomTo::Scale(s, None), animate_opt(&opts)?).map_err(rt)
        })?,
    )?;
    zoom.set(
        "fit",
        func(lua, core, |_, c, opts: Option<Table>| {
            c.zoom_to(crate::zoom::ZoomTo::Fit, animate_opt(&opts)?).map_err(rt)
        })?,
    )?;
    zoom.set("toggle", func(lua, core, |_, c, ()| c.zoom_toggle().map_err(rt))?)?;
    zoom.set("step", func(lua, core, |_, c, n: Option<i32>| c.zoom_step(n.unwrap_or(1), None).map_err(rt))?)?;
    // `de.zoom()` (classic: swap with master) predates the zoom view: keep it callable.
    let swap: Function = de.get("zoom")?;
    zoom.set("swap_master", swap.clone())?;
    let mt = lua.create_table()?;
    mt.set("__call", lua.create_function(move |_, (_, args): (Value, mlua::MultiValue)| swap.call::<()>(args))?)?;
    zoom.set_metatable(Some(mt))?;
    de.set("zoom", zoom)?;

    let cam = lua.create_table()?;
    cam.set(
        "get",
        func(lua, core, |_, c, ()| {
            let (x, y) = c.world.camera.target_i();
            Ok((x, y))
        })?,
    )?;
    fn go(c: &mut Core, x: f64, y: f64, animate: bool) {
        if animate {
            c.move_camera(x, y, true);
        } else {
            c.world.camera.go((x, y), std::time::Duration::ZERO, std::time::Instant::now());
            c.world.at_bookmark = None;
            c.pan_user = true;
            c.pan_pending = true;
            c.dirty_layout = true;
            c.dirty_bar = true;
        }
    }
    cam.set(
        "set",
        func(lua, core, |_, c, (x, y, opts): (f64, f64, Option<Table>)| {
            need_tectonic(c, "camera.set")?;
            c.telemetry.tax("pan");
            go(c, x, y, animate_opt(&opts)?);
            Ok(())
        })?,
    )?;
    cam.set(
        "pan",
        func(lua, core, |_, c, (dx, dy, opts): (f64, f64, Option<Table>)| {
            need_tectonic(c, "camera.pan")?;
            c.telemetry.tax("pan");
            let (x, y) = c.world.camera.target;
            go(c, x + dx, y + dy, animate_opt(&opts)?);
            Ok(())
        })?,
    )?;
    cam.set(
        "pan_dir",
        func(lua, core, |_, c, dir: String| {
            need_tectonic(c, "camera.pan_dir")?;
            let a = c.work_area(c.mon);
            let k = c.cfg.tectonic.pan_step;
            let (sx, sy) = ((a.w as f64 * k).round(), (a.h as f64 * k).round());
            let (dx, dy) = match dir.as_str() {
                "left" | "h" => (-sx, 0.0),
                "right" | "l" => (sx, 0.0),
                "up" | "k" => (0.0, -sy),
                "down" | "j" => (0.0, sy),
                o => return Err(rt(format!("camera.pan_dir: unknown direction '{o}'"))),
            };
            c.telemetry.tax("pan");
            c.pan_by(dx, dy);
            Ok(())
        })?,
    )?;
    cam.set(
        "viewport",
        func(lua, core, |lua, c, i: Option<usize>| {
            let i = i.map(|i| i.saturating_sub(1)).unwrap_or(c.mon);
            if i < c.monitors.len() { Some(rect_table(lua, c.viewport(i))).transpose() } else { Ok(None) }
        })?,
    )?;
    cam.set(
        "reveal",
        func(lua, core, |_, c, v: Value| {
            let w = client_arg(&v).ok_or_else(|| rt("camera.reveal: expected client"))?;
            Ok(c.reveal(w, true))
        })?,
    )?;
    de.set("camera", cam)?;

    let bm = lua.create_table()?;
    bm.set(
        "save",
        func(lua, core, |_, c, (n, name): (u32, Option<String>)| {
            need_tectonic(c, "bookmark.save")?;
            c.bookmark_save(n, name);
            Ok(())
        })?,
    )?;
    bm.set(
        "jump",
        func(lua, core, |_, c, n: u32| {
            need_tectonic(c, "bookmark.jump")?;
            Ok(c.bookmark_jump(n))
        })?,
    )?;
    bm.set(
        "clear",
        func(lua, core, |_, c, n: u32| {
            c.world.bookmarks.remove(&n);
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;
    bm.set(
        "get",
        func(lua, core, |lua, c, n: u32| match c.world.bookmarks.get(&n) {
            Some(b) => {
                let t = lua.create_table()?;
                t.set("x", b.x)?;
                t.set("y", b.y)?;
                t.set("name", b.name.clone())?;
                Ok(Some(t))
            }
            None => Ok(None),
        })?,
    )?;
    bm.set(
        "list",
        func(lua, core, |lua, c, ()| {
            let t = lua.create_table()?;
            for (n, b) in &c.world.bookmarks {
                let e = lua.create_table()?;
                e.set("n", *n)?;
                e.set("x", b.x)?;
                e.set("y", b.y)?;
                e.set("name", b.name.clone())?;
                t.push(e)?;
            }
            Ok(t)
        })?,
    )?;
    bm.set("current", func(lua, core, |_, c, ()| Ok(c.world.at_bookmark))?)?;
    de.set("bookmark", bm)?;

    let tec = lua.create_table()?;
    tec.set(
        "settle",
        func(lua, core, |_, c, v: Option<Value>| {
            need_tectonic(c, "tectonic.settle")?;
            let anchors: Vec<Window> = v.as_ref().and_then(client_arg).into_iter().collect();
            c.telemetry.tax("tectonic_settle");
            Ok(c.settle(&anchors))
        })?,
    )?;
    de.set("tectonic", tec)?;
    Ok(())
}

fn output_table(lua: &Lua, o: &crate::outputs::OutputState) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("name", o.name.clone())?;
    t.set("connected", o.connected)?;
    t.set("enabled", o.enabled())?;
    t.set("primary", o.primary)?;
    t.set("x", o.x)?;
    t.set("y", o.y)?;
    if let Some(m) = o.mode_desc() {
        t.set("w", m.w)?;
        t.set("h", m.h)?;
        t.set("rate", (m.rate * 100.0).round() / 100.0)?;
    }
    t.set("rotation", crate::outputs::rotation_name(o.rotation))?;
    t.set("mm_w", o.mm_w)?;
    t.set("mm_h", o.mm_h)?;
    let modes = lua.create_table()?;
    for m in &o.modes {
        let e = lua.create_table()?;
        e.set("w", m.w)?;
        e.set("h", m.h)?;
        e.set("rate", (m.rate * 100.0).round() / 100.0)?;
        e.set("preferred", Some(m.id) == o.preferred)?;
        modes.push(e)?;
    }
    t.set("modes", modes)?;
    Ok(t)
}

pub fn parse_want(t: &Table) -> mlua::Result<crate::outputs::Want> {
    let name: String = t.get("name").map_err(|_| rt("output: 'name' is required"))?;
    let mut size: Option<(u32, u32)> = match (t.get::<Option<u32>>("w")?, t.get::<Option<u32>>("h")?) {
        (Some(w), Some(h)) => Some((w, h)),
        _ => None,
    };
    if let Some(m) = t.get::<Option<String>>("mode")? {
        let (w, h) = m.split_once('x').ok_or_else(|| rt(format!("output.mode: '{m}' (expected WxH)")))?;
        size = Some((
            w.trim().parse().map_err(|_| rt("bad mode width"))?,
            h.trim().parse().map_err(|_| rt("bad mode height"))?,
        ));
    }
    let pos = match (t.get::<Option<i32>>("x")?, t.get::<Option<i32>>("y")?) {
        (Some(x), Some(y)) => Some((x, y)),
        (None, None) => None,
        _ => return Err(rt("output: give both x and y")),
    };
    let rotation = match t.get::<Option<String>>("rotation")? {
        Some(r) => Some(
            crate::outputs::rotation_from_name(&r)
                .ok_or_else(|| rt(format!("output.rotation: '{r}' (normal|left|right|inverted)")))?,
        ),
        None => None,
    };
    Ok(crate::outputs::Want {
        name,
        enabled: t.get("enabled")?,
        size,
        rate: t.get("rate")?,
        pos,
        rotation,
        primary: t.get("primary")?,
    })
}

/// `de.output` (RandR), `de.input` (XInput2), `de.get_config`.
fn install_system(lua: &Lua, core: &Shared, de: &Table) -> mlua::Result<()> {
    // Notifications (#24). de.on("notification", fn(app, summary, body, urgency, id))
    // runs before a popup is shown; de.notifications.dismiss(id) there suppresses it.
    let nt = lua.create_table()?;
    nt.set(
        "dismiss",
        func(lua, core, |_, c, id: Option<u32>| {
            c.notify_dismiss(id);
            Ok(())
        })?,
    )?;
    let note_table = |lua: &Lua, n: &crate::notify::Note| -> mlua::Result<Table> {
        let t = lua.create_table()?;
        t.set("id", n.id)?;
        t.set("app", n.app.as_str())?;
        t.set("summary", n.summary.as_str())?;
        t.set("body", n.body.as_str())?;
        t.set("urgency", ["low", "normal", "critical"][n.urgency as usize])?;
        let secs = n.at.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        t.set("time", secs)?;
        Ok(t)
    };
    nt.set(
        "history",
        func(lua, core, move |lua, c, ()| {
            let t = lua.create_table()?;
            for n in &c.notes.history {
                t.push(note_table(lua, n)?)?;
            }
            Ok(t)
        })?,
    )?;
    nt.set(
        "shown",
        func(lua, core, move |lua, c, ()| {
            let t = lua.create_table()?;
            for p in &c.notes.popups {
                t.push(note_table(lua, &p.note)?)?;
            }
            Ok(t)
        })?,
    )?;
    nt.set("serving", func(lua, core, |_, c, ()| Ok(c.notify_serving()))?)?;
    de.set("notifications", nt)?;

    de.set("get_config", func(lua, core, |lua, c, ()| c.cfg.to_lua(lua))?)?;

    let out = lua.create_table()?;
    out.set(
        "list",
        func(lua, core, |lua, c, ()| {
            let s = crate::outputs::query(&c.conn, c.root).map_err(rt)?;
            let t = lua.create_table()?;
            for o in &s.outputs {
                t.push(output_table(lua, o)?)?;
            }
            Ok(t)
        })?,
    )?;
    fn apply(c: &mut Core, wants: Vec<crate::outputs::Want>) -> mlua::Result<bool> {
        let s = crate::outputs::query(&c.conn, c.root).map_err(rt)?;
        let p = crate::outputs::plan(&s, &wants).map_err(rt)?;
        if p.is_empty() {
            return Ok(false);
        }
        crate::outputs::apply(&c.conn, c.root, &s, &p).map_err(rt)?;
        c.update_monitors();
        Ok(true)
    }
    out.set(
        "apply",
        func(lua, core, |_, c, list: Table| {
            let wants = list.sequence_values::<Table>().map(|t| parse_want(&t?)).collect::<mlua::Result<Vec<_>>>()?;
            apply(c, wants)
        })?,
    )?;
    out.set("set", func(lua, core, |_, c, t: Table| apply(c, vec![parse_want(&t)?]))?)?;
    de.set("output", out)?;

    let inp = lua.create_table()?;
    inp.set(
        "list",
        func(lua, core, |lua, c, ()| {
            let t = lua.create_table()?;
            for d in c.xi.list(&c.conn) {
                let e = lua.create_table()?;
                e.set("id", d.id)?;
                e.set("name", d.name)?;
                e.set("type", d.kind)?;
                e.set("enabled", d.enabled)?;
                let s = lua.create_table()?;
                for (k, v) in d.settings {
                    match v {
                        crate::input::Val::Bool(b) => s.set(k, b)?,
                        crate::input::Val::Num(n) => s.set(k, (n * 1000.0).round() / 1000.0)?,
                        crate::input::Val::Str(x) => s.set(k, x)?,
                    }
                }
                e.set("settings", s)?;
                t.push(e)?;
            }
            Ok(t)
        })?,
    )?;
    inp.set(
        "set",
        func(lua, core, |_, c, t: Table| {
            let device: Value = t.get("device")?;
            let device = match device {
                Value::String(s) => s.to_str()?.to_string(),
                Value::Integer(i) => i.to_string(),
                _ => return Err(rt("input.set: 'device' (name or id) is required")),
            };
            let mut n = 0;
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                if k == "device" {
                    continue;
                }
                let v = match v {
                    Value::Boolean(b) => crate::input::Val::Bool(b),
                    Value::Integer(i) => crate::input::Val::Num(i as f64),
                    Value::Number(x) => crate::input::Val::Num(x),
                    Value::String(s) => crate::input::Val::Str(s.to_str()?.to_string()),
                    o => return Err(rt(format!("input.{k}: unexpected {}", o.type_name()))),
                };
                n += c.xi.set(&c.conn, &device, &k, &v).map_err(rt)?;
            }
            Ok(n)
        })?,
    )?;
    de.set("input", inp)?;
    Ok(())
}

pub fn install(lua: &Lua, core: &Shared, is_restart: bool) -> mlua::Result<()> {
    let de = lua.create_table()?;
    de.set("version", env!("CARGO_PKG_VERSION"))?;
    de.set("is_restart", is_restart)?;

    de.set(
        "config",
        func(lua, core, |lua, c, t: Table| {
            let ch = c.cfg.apply(&t)?;
            if t.contains_key("wallpaper")? || t.contains_key("background")? {
                c.wallpaper_configured();
            }
            if ch.workspaces {
                c.sync_workspaces();
            }
            if ch.font {
                c.reload_font();
            }
            if ch.regrab {
                c.dirty_grabs = true;
            }
            if c.started && ch.mode {
                c.switch_mode();
            }
            if ch.idle {
                // de.power lives in Lua (lua/settings.lua): run it after this call.
                let f = lua
                    .globals()
                    .get::<Table>("de")
                    .and_then(|de| de.get::<Table>("power"))
                    .and_then(|p| p.get::<Function>("_apply_idle"));
                if let Ok(f) = f {
                    c.signals.push_back(Signal::Call(f, vec![]));
                }
            }
            if c.started && ch.outputs {
                c.apply_output_rules(None);
            }
            if c.started {
                c.sync_telemetry();
                c.notify_sync();
                // live reconfiguration
                c.update_monitors();
                c.redraw_surfaces();
                let f = c.focused;
                c.focused = None;
                c.focus(f);
                c.dirty_grabs = true;
            }
            c.dirty_layout = true;
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;

    // --- bindings
    de.set(
        "key",
        func(lua, core, |_, c, (spec, f, desc): (String, Function, Option<String>)| {
            let (mods, sym) = keys::parse_key_spec(&spec, c.cfg.modkey).map_err(rt)?;
            c.keys.retain(|k| !(k.mods == mods && k.sym == sym));
            c.keys.push(KeyBinding { spec, mods, sym, func: f, desc: desc.unwrap_or_default() });
            c.dirty_grabs = true;
            Ok(())
        })?,
    )?;
    de.set(
        "unkey",
        func(lua, core, |_, c, spec: String| {
            let (mods, sym) = keys::parse_key_spec(&spec, c.cfg.modkey).map_err(rt)?;
            c.keys.retain(|k| !(k.mods == mods && k.sym == sym));
            c.dirty_grabs = true;
            Ok(())
        })?,
    )?;
    de.set(
        "keys",
        func(lua, core, |lua, c, ()| {
            let t = lua.create_table()?;
            for k in &c.keys {
                let e = lua.create_table()?;
                e.set("key", k.spec.clone())?;
                e.set("desc", k.desc.clone())?;
                e.set("fn", k.func.clone())?;
                t.push(e)?;
            }
            Ok(t)
        })?,
    )?;
    de.set(
        "button",
        func(lua, core, |_, c, (spec, action, opts): (String, Value, Option<Table>)| {
            let (mods, button) = keys::parse_button_spec(&spec, c.cfg.modkey).map_err(rt)?;
            let on_root = match &opts {
                Some(t) => t.get::<Option<bool>>("root")?.unwrap_or(false),
                None => false,
            };
            let action = match action {
                Value::String(s) => match &*s.to_str()? {
                    "move" => ButtonAction::Move,
                    "resize" => ButtonAction::Resize,
                    "pan" => ButtonAction::Pan,
                    o => return Err(rt(format!("unknown button action '{o}' (move|resize|pan|function)"))),
                },
                Value::Function(f) => ButtonAction::Lua(f),
                o => return Err(rt(format!("button action must be string or function, got {}", o.type_name()))),
            };
            c.buttons.retain(|b| !(b.mods == mods && b.button == button && b.on_root == on_root));
            c.buttons.push(ButtonBinding { mods, button, action, on_root });
            c.dirty_grabs = true;
            Ok(())
        })?,
    )?;

    // --- hooks & timers
    de.set(
        "on",
        func(lua, core, |_, c, (name, f): (String, Function)| {
            if !EVENTS.contains(&name.as_str()) {
                return Err(rt(format!("unknown event '{name}' (known: {})", EVENTS.join(", "))));
            }
            c.hooks.entry(name).or_default().push(f);
            Ok(())
        })?,
    )?;
    // de.emit(event, ...): runs the event's hooks (after the current call),
    // for events raised from Lua such as "idle".
    de.set(
        "emit",
        func(lua, core, |_, c, (name, args): (String, Variadic<Value>)| {
            let Some(&name) = EVENTS.iter().find(|e| **e == name) else {
                return Err(rt(format!("de.emit: unknown event '{name}'")));
            };
            let args = args
                .iter()
                .map(|v| match v {
                    Value::Nil => Ok(Arg::Nil),
                    Value::Boolean(b) => Ok(Arg::Bool(*b)),
                    Value::Integer(i) => Ok(Arg::Int(*i)),
                    Value::Number(n) => Ok(Arg::Num(*n)),
                    Value::String(s) => Ok(Arg::Str(s.to_str()?.to_string())),
                    v => client_arg(v)
                        .map(Arg::Client)
                        .ok_or_else(|| rt(format!("de.emit: can't pass a {}", v.type_name()))),
                })
                .collect::<mlua::Result<Vec<_>>>()?;
            c.emit(name, args);
            Ok(())
        })?,
    )?;
    de.set(
        "timer",
        func(lua, core, |_, c, (secs, f, repeat): (f64, Function, Option<bool>)| {
            Ok(c.add_timer(secs, repeat.unwrap_or(false), TimerAction::Call(f)))
        })?,
    )?;
    de.set(
        "cancel",
        func(lua, core, |_, c, id: u64| {
            c.timers.retain(|t| t.id != id);
            Ok(())
        })?,
    )?;

    // --- game mode (#41): de.gamemode() -> active, client; de.gamemode(true|false|"auto")
    let core2 = core.clone();
    de.set(
        "gamemode",
        lua.create_function(move |lua, arg: Value| {
            let active = {
                let mut c = core2.try_borrow_mut().map_err(|_| rt("de API called re-entrantly"))?;
                match arg {
                    Value::Nil => {}
                    Value::Boolean(b) => c.game.forced = Some(b),
                    Value::String(s) if &*s.to_str()? == "auto" => c.game.forced = None,
                    _ => return Err(rt("gamemode: expected true, false or \"auto\"")),
                }
                c.game_update();
                c.game.active
            };
            let client = match active {
                Some((Some(w), _)) => client_value(lua, &core2, w)?,
                _ => Value::Nil,
            };
            Ok((active.is_some(), client))
        })?,
    )?;

    // --- compositor (opt-in: de.config{ compositor = { backend = "gl" } })
    let comp = lua.create_table()?;
    comp.set("active", func(lua, core, |_, c, ()| Ok(c.comp.active.is_some()))?)?;
    comp.set(
        "info",
        func(lua, core, |lua, c, ()| {
            let (active, renderer, frames, error) = c.comp_info();
            let t = lua.create_table()?;
            t.set("active", active)?;
            t.set("suspended", c.comp.suspended)?;
            t.set("renderer", renderer)?;
            t.set("frames", frames)?;
            t.set("error", error)?;
            Ok(t)
        })?,
    )?;
    de.set("compositor", comp)?;

    // --- screenshots
    // de.screenshot()              -- pick a region or window
    // de.screenshot("screen")      -- "screen" | "monitor" | "window" | "region"
    // de.screenshot{ mode = "window", file = "/tmp/x.png", save = true, clipboard = false }
    de.set(
        "screenshot",
        func(lua, core, |_, c, arg: Value| {
            let cfg = &c.cfg.screenshot;
            let mut opts = crate::shot::Opts {
                mode: crate::shot::Mode::Region,
                file: None,
                save: cfg.save,
                clipboard: cfg.clipboard,
                delay: 0.0,
            };
            let mode =
                |s: &str| crate::shot::Mode::parse(s).ok_or_else(|| rt(format!("screenshot: unknown mode '{s}'")));
            match arg {
                Value::Nil => {}
                Value::String(s) => opts.mode = mode(&s.to_str()?)?,
                Value::Table(t) => {
                    if let Some(m) = t.get::<Option<String>>("mode")? {
                        opts.mode = mode(&m)?;
                    }
                    if let Some(f) = t.get::<Option<String>>("file")? {
                        opts.file = Some(crate::shot::expand(&f));
                        opts.save = true;
                    }
                    if let Some(b) = t.get::<Option<bool>>("save")? {
                        opts.save = b;
                    }
                    if let Some(b) = t.get::<Option<bool>>("clipboard")? {
                        opts.clipboard = b;
                    }
                    if let Some(d) = t.get::<Option<f64>>("delay")? {
                        opts.delay = if d.is_finite() { d.max(0.0) } else { 0.0 };
                    }
                }
                _ => return Err(rt("screenshot: expected nil, a mode string or an options table")),
            }
            if !opts.save && !opts.clipboard {
                return Err(rt("screenshot: nothing to do (save and clipboard are both off)"));
            }
            c.screenshot(opts).map_err(|e| rt(format!("screenshot: {e}")))
        })?,
    )?;

    // --- process / session
    de.set(
        "spawn",
        func(lua, core, |_, c, cmd: String| {
            c.note_launch();
            spawn(&cmd).map_err(|e| rt(format!("spawn '{cmd}': {e}")))
        })?,
    )?;
    // de.spawn_read(cmd, function(stdout, status) end, { timeout = secs })
    de.set(
        "spawn_read",
        func(lua, core, |_, c, (cmd, f, opts): (String, Function, Option<Table>)| {
            let timeout = match &opts {
                Some(o) => o.get::<Option<f64>>("timeout")?,
                None => None,
            }
            .filter(|t| *t > 0.0 && t.is_finite())
            .map(std::time::Duration::from_secs_f64);
            c.procs.spawn(&cmd, f, timeout).map_err(|e| rt(format!("spawn_read '{cmd}': {e}")))
        })?,
    )?;
    de.set(
        "quit",
        func(lua, core, |_, c, ()| {
            c.running = false;
            Ok(())
        })?,
    )?;
    de.set(
        "restart",
        func(lua, core, |_, c, ()| {
            c.running = false;
            c.restart = true;
            Ok(())
        })?,
    )?;
    // Logging (issue #43). `de.log(...)` and `print(...)` log at info under
    // the "lua" target; `de.log.warn(...)` etc. pick the level;
    // `de.log.level("compositor", "debug")`, `de.log.level("debug")` (default)
    // and `de.log.tail(50)` control and read it at runtime (`mlcde msg`).
    {
        use crate::log::Level;
        let join = |args: &Variadic<Value>| {
            args.iter().map(|v| v.to_string().unwrap_or_else(|_| format!("{v:?}"))).collect::<Vec<_>>().join(" ")
        };
        let log = lua.create_table()?;
        for (name, lv) in [
            ("error", Level::Error),
            ("warn", Level::Warn),
            ("info", Level::Info),
            ("debug", Level::Debug),
            ("trace", Level::Trace),
        ] {
            log.set(
                name,
                lua.create_function(move |_, args: Variadic<Value>| {
                    crate::log::log_at!(lv, "lua", "{}", join(&args));
                    Ok(())
                })?,
            )?;
        }
        log.set(
            "level",
            lua.create_function(|_, (a, b): (Option<String>, Option<String>)| {
                let parse = |s: &str| Level::parse(s).ok_or_else(|| rt(format!("log.level: unknown level '{s}'")));
                match (a, b) {
                    (Some(t), Some(l)) => crate::log::set_level(Some(&t), parse(&l)?),
                    (Some(l), None) if Level::parse(&l).is_some() => crate::log::set_level(None, parse(&l)?),
                    (Some(t), None) => return Ok(crate::log::level(Some(&t)).name().to_lowercase()),
                    (None, _) => return Ok(crate::log::level(None).name().to_lowercase()),
                }
                Ok(String::new())
            })?,
        )?;
        log.set("tail", lua.create_function(|_, n: Option<usize>| Ok(crate::log::tail(n.unwrap_or(50)).join("\n")))?)?;
        log.set("file", lua.create_function(|_, ()| Ok(crate::log::file_path().map(|p| p.display().to_string())))?)?;
        let meta = lua.create_table()?;
        meta.set(
            "__call",
            lua.create_function(move |_, (_, args): (Value, Variadic<Value>)| {
                crate::log::info!("lua", "{}", join(&args));
                Ok(())
            })?,
        )?;
        log.set_metatable(Some(meta))?;
        de.set("log", log)?;
        lua.globals().set(
            "print",
            lua.create_function(move |_, args: Variadic<Value>| {
                crate::log::info!("lua", "{}", join(&args));
                Ok(())
            })?,
        )?;
    }
    de.set(
        "notify",
        func(lua, core, |_, c, msg: String| {
            c.error = Some((msg, std::time::Instant::now()));
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;
    de.set("status", func(lua, core, |_, c, ()| Ok(c.status_text.clone()))?)?;
    de.set(
        "load_defaults",
        lua.create_function(|lua, ()| lua.load(crate::app::DEFAULT_CONFIG).set_name("@default.lua").exec())?,
    )?;

    // --- clients
    {
        let core2 = core.clone();
        de.set(
            "focused",
            lua.create_function(move |lua, ()| {
                let f = core2.borrow().focused;
                match f {
                    Some(w) => client_value(lua, &core2, w),
                    None => Ok(Value::Nil),
                }
            })?,
        )?;
        let core2 = core.clone();
        de.set("client", lua.create_function(move |lua, id: Window| client_value(lua, &core2, id))?)?;
        let core2 = core.clone();
        de.set(
            "clients",
            lua.create_function(move |lua, ws: Option<usize>| {
                let wins: Vec<Window> = {
                    let c = core2.borrow();
                    match ws {
                        Some(n) => c.workspaces.get(n.wrapping_sub(1)).map(|w| w.clients.clone()).unwrap_or_default(),
                        None => c.workspaces.iter().flat_map(|w| w.clients.iter().copied()).collect(),
                    }
                };
                let t = lua.create_table()?;
                for w in wins {
                    t.push(client_value(lua, &core2, w)?)?;
                }
                Ok(t)
            })?,
        )?;
    }
    de.set(
        "focus",
        func(lua, core, |_, c, v: Value| {
            match &v {
                Value::String(s) => match &*s.to_str()? {
                    "next" | "down" | "right" => c.focus_step(1),
                    "prev" | "up" | "left" => c.focus_step(-1),
                    o => return Err(rt(format!("de.focus: unknown direction '{o}'"))),
                },
                Value::Integer(d) => c.focus_step(*d as i32),
                other => {
                    let w = client_arg(other).ok_or_else(|| rt("de.focus: expected direction or client"))?;
                    c.focus_and_reveal(w);
                    c.dirty_layout = true;
                }
            }
            Ok(())
        })?,
    )?;
    de.set(
        "swap",
        func(lua, core, |_, c, dir: Value| {
            let d = match dir {
                Value::String(s) if &*s.to_str()? == "prev" => -1,
                Value::Integer(i) => i as i32,
                _ => 1,
            };
            c.swap_step(d);
            Ok(())
        })?,
    )?;
    de.set(
        "zoom",
        func(lua, core, |_, c, ()| {
            c.zoom();
            Ok(())
        })?,
    )?;

    // --- workspaces
    let ws = lua.create_table()?;
    ws.set(
        "view",
        func(lua, core, |_, c, n: usize| {
            c.view(n.saturating_sub(1));
            Ok(())
        })?,
    )?;
    ws.set("current", func(lua, core, |_, c, ()| Ok(c.cur_ws() + 1))?)?;
    ws.set("count", func(lua, core, |_, c, ()| Ok(c.workspaces.len()))?)?;
    ws.set("name", func(lua, core, |_, c, n: usize| Ok(c.workspaces.get(n.wrapping_sub(1)).map(|w| w.name.clone())))?)?;
    ws.set(
        "rename",
        func(lua, core, |_, c, (n, name): (usize, String)| {
            if let Some(i) = n.checked_sub(1).filter(|&i| i < c.cfg.workspaces.len()) {
                c.cfg.workspaces[i] = name;
                c.sync_workspaces();
            }
            Ok(())
        })?,
    )?;
    ws.set(
        "previous",
        func(lua, core, |_, c, ()| {
            let p = c.monitors[c.mon].prev_ws;
            c.view(p);
            Ok(())
        })?,
    )?;
    ws.set(
        "move_focused",
        func(lua, core, |_, c, n: usize| {
            if let Some(f) = c.focused {
                c.move_to_ws(f, n.saturating_sub(1));
            }
            Ok(())
        })?,
    )?;
    de.set("workspace", ws)?;

    // --- layouts
    let lay = lua.create_table()?;
    lay.set(
        "set",
        func(lua, core, |_, c, name: String| {
            let i = c.layout_index(&name).ok_or_else(|| rt(format!("unknown layout '{name}'")))?;
            c.set_layout(i);
            Ok(())
        })?,
    )?;
    lay.set(
        "cycle",
        func(lua, core, |_, c, d: Option<i32>| {
            let ws = c.cur_ws();
            let n = c.layouts.len() as i32;
            let i = (c.workspaces[ws].layout as i32 + d.unwrap_or(1)).rem_euclid(n) as usize;
            c.set_layout(i);
            Ok(())
        })?,
    )?;
    lay.set("current", func(lua, core, |_, c, ()| Ok(c.layouts[c.workspaces[c.cur_ws()].layout].name.clone()))?)?;
    lay.set("list", func(lua, core, |_, c, ()| Ok(c.layouts.iter().map(|l| l.name.clone()).collect::<Vec<_>>()))?)?;
    lay.set(
        "register",
        func(lua, core, |_, c, (name, symbol, f): (String, String, Function)| {
            let def = LayoutDef { name: name.clone(), symbol, kind: LayoutKind::Lua(f) };
            match c.layout_index(&name) {
                Some(i) => c.layouts[i] = def,
                None => c.layouts.push(def),
            }
            c.dirty_layout = true;
            Ok(())
        })?,
    )?;
    lay.set(
        "inc_ratio",
        func(lua, core, |_, c, d: f32| {
            let ws = c.cur_ws();
            let r = &mut c.workspaces[ws].ratio;
            *r = (*r + d).clamp(0.05, 0.95);
            c.dirty_layout = true;
            Ok(())
        })?,
    )?;
    lay.set(
        "inc_master",
        func(lua, core, |_, c, d: i32| {
            let ws = c.cur_ws();
            let m = &mut c.workspaces[ws].nmaster;
            *m = (*m as i32 + d).max(0) as usize;
            c.dirty_layout = true;
            Ok(())
        })?,
    )?;
    de.set("layout", lay)?;

    // --- monitors
    let mon = lua.create_table()?;
    mon.set(
        "focus",
        func(lua, core, |_, c, d: Option<i32>| {
            c.focus_monitor(d.unwrap_or(1));
            Ok(())
        })?,
    )?;
    mon.set("count", func(lua, core, |_, c, ()| Ok(c.monitors.len()))?)?;
    mon.set("current", func(lua, core, |_, c, ()| Ok(c.mon + 1))?)?;
    mon.set(
        "geometry",
        func(lua, core, |lua, c, i: Option<usize>| {
            let i = i.map(|i| i.saturating_sub(1)).unwrap_or(c.mon);
            c.monitors.get(i).map(|m| rect_table(lua, m.rect)).transpose()
        })?,
    )?;
    mon.set(
        "workarea",
        func(lua, core, |lua, c, i: Option<usize>| {
            let i = i.map(|i| i.saturating_sub(1)).unwrap_or(c.mon);
            if i < c.monitors.len() { Some(rect_table(lua, c.work_area(i))).transpose() } else { Ok(None) }
        })?,
    )?;
    mon.set(
        "send_focused",
        func(lua, core, |_, c, d: Option<i32>| {
            let n = c.monitors.len() as i32;
            if let (Some(f), true) = (c.focused, n > 1) {
                let target = (c.mon as i32 + d.unwrap_or(1)).rem_euclid(n) as usize;
                let ws = c.monitors[target].ws;
                c.move_to_ws(f, ws);
            }
            Ok(())
        })?,
    )?;
    de.set("monitor", mon)?;

    // --- bar
    let bar = lua.create_table()?;
    bar.set(
        "widget",
        func(lua, core, |_, c, t: Table| {
            let name: String = t.get("name").map_err(|_| rt("bar.widget: 'name' is required"))?;
            if ["workspaces", "layout", "title", "status", "radar", "tray"].contains(&name.as_str()) {
                return Err(rt(format!("bar.widget: '{name}' is a built-in widget name")));
            }
            let update: Option<Function> = t.get("update")?;
            let on_click: Option<Function> = t.get("on_click")?;
            let interval: Option<f64> = t.get("interval")?;
            let content = parse_segments(t.get::<Value>("text")?)?;
            if let Some(old) = c.widgets.iter().position(|w| w.name == name) {
                if let Some(id) = c.widgets[old].timer {
                    c.timers.retain(|t| t.id != id);
                }
                c.widgets.remove(old);
            }
            let timer = match (&update, interval) {
                (Some(_), Some(iv)) => Some(c.add_timer(iv, true, TimerAction::Widget(name.clone()))),
                _ => None,
            };
            if update.is_some() {
                c.signals.push_back(Signal::WidgetUpdate(name.clone()));
            }
            c.widgets.push(Widget { name, content, update, on_click, timer });
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;
    bar.set(
        "set",
        func(lua, core, |_, c, (name, v): (String, Value)| {
            let segs = parse_segments(v)?;
            let w = c.widgets.iter_mut().find(|w| w.name == name).ok_or_else(|| rt(format!("no widget '{name}'")))?;
            w.content = segs;
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;
    bar.set(
        "update",
        func(lua, core, |_, c, name: String| {
            c.signals.push_back(Signal::WidgetUpdate(name));
            Ok(())
        })?,
    )?;
    bar.set(
        "toggle",
        func(lua, core, |_, c, ()| {
            c.cfg.bar.enabled = !c.cfg.bar.enabled;
            c.update_monitors();
            Ok(())
        })?,
    )?;
    bar.set(
        "redraw",
        func(lua, core, |_, c, ()| {
            c.dirty_bar = true;
            Ok(())
        })?,
    )?;
    de.set("bar", bar)?;

    // --- menu
    de.set(
        "menu",
        func(lua, core, |_, c, t: Table| {
            let items: Vec<String> = match t.get::<Value>("items")? {
                Value::Table(it) => it.sequence_values::<String>().collect::<mlua::Result<_>>()?,
                Value::Nil => vec![],
                o => return Err(rt(format!("menu.items must be a list, got {}", o.type_name()))),
            };
            let on_select: Function = t.get("on_select").map_err(|_| rt("menu: 'on_select' function is required"))?;
            let on_cancel: Option<Function> = t.get("on_cancel")?;
            let prompt: String = t.get::<Option<String>>("prompt")?.unwrap_or_default();
            let allow_custom: bool = t.get::<Option<bool>>("allow_custom")?.unwrap_or(false);
            c.open_menu(prompt, items, on_select, on_cancel, allow_custom).map_err(rt)
        })?,
    )?;

    install_world(lua, core, &de)?;

    install_system(lua, core, &de)?;

    // --- util
    let util = lua.create_table()?;
    // Launcher data (issue #17): cached, rescanned only when a directory changes.
    util.set("executables", lua.create_function(|_, ()| Ok(crate::apps::executables().to_vec()))?)?;
    util.set(
        "apps",
        lua.create_function(|lua, ()| {
            let out = lua.create_table()?;
            for a in crate::apps::apps().iter() {
                let t = lua.create_table()?;
                t.set("id", a.id.as_str())?;
                t.set("name", a.name.as_str())?;
                t.set("generic", a.generic.as_str())?;
                t.set("comment", a.comment.as_str())?;
                t.set("keywords", a.keywords.clone())?;
                t.set("exec", a.exec.as_str())?;
                t.set("terminal", a.terminal)?;
                t.set("icon", a.icon.as_str())?;
                out.push(t)?;
            }
            Ok(out)
        })?,
    )?;
    util.set("usage", lua.create_function(|_, ()| Ok(crate::apps::usage()))?)?;
    util.set(
        "count_use",
        lua.create_function(|_, key: String| crate::apps::count_use(&key).map_err(|e| rt(format!("count_use: {e}"))))?,
    )?;
    util.set(
        "exe",
        lua.create_function(|_, ()| {
            Ok(std::env::current_exe().ok().map(|p| {
                let s = p.to_string_lossy().to_string();
                s.strip_suffix(" (deleted)").map(str::to_string).unwrap_or(s)
            }))
        })?,
    )?;
    util.set(
        "idle_ms",
        func(lua, core, |_, c, ()| {
            use x11rb::protocol::screensaver::ConnectionExt as _;
            Ok(c.conn.screensaver_query_info(c.root).ok().and_then(|ck| ck.reply().ok()).map(|r| r.ms_since_user_input))
        })?,
    )?;
    de.set("util", util)?;

    // --- debugging
    let debug = lua.create_table()?;
    // Exercises panic recovery (#5): the session must survive this.
    debug.set(
        "panic",
        lua.create_function(|_, msg: Option<String>| -> mlua::Result<()> {
            panic!("de.debug.panic: {}", msg.unwrap_or_else(|| "test".into()))
        })?,
    )?;
    // Main-loop latency (#42): de.debug.stats() / stats_text() / stats_reset()
    debug.set(
        "stats",
        lua.create_function(|lua, ()| {
            let p = crate::latency::snapshot();
            let now = std::time::Instant::now();
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
            let t = lua.create_table()?;
            t.set("turns", p.turns)?;
            t.set("busy_ms", ms(p.busy))?;
            t.set("uptime", now.duration_since(p.since).as_secs_f64())?;
            let hist = lua.create_table()?;
            for (i, n) in p.hist.iter().enumerate() {
                hist.set(crate::latency::bucket_name(i), *n)?;
            }
            t.set("histogram", hist)?;
            let slow = |s: &crate::latency::Slow| -> mlua::Result<Table> {
                let r = lua.create_table()?;
                r.set("ms", ms(s.took))?;
                r.set("what", s.what.as_str())?;
                r.set("step_ms", ms(s.step))?;
                r.set("ago", now.duration_since(s.at).as_secs_f64())?;
                Ok(r)
            };
            if let Some(w) = &p.worst {
                t.set("worst", slow(w)?)?;
            }
            let mins = lua.create_table()?;
            for m in p.minutes.iter().rev() {
                let r = lua.create_table()?;
                r.set("ago", now.duration_since(m.start).as_secs_f64())?;
                r.set("turns", m.turns)?;
                r.set("busy_ms", ms(m.busy))?;
                r.set("worst_ms", ms(m.worst))?;
                r.set("what", m.what.as_str())?;
                mins.push(r)?;
            }
            t.set("minutes", mins)?;
            let recent = lua.create_table()?;
            for s in p.recent.iter().rev() {
                recent.push(slow(s)?)?;
            }
            t.set("slow", recent)?;
            Ok(t)
        })?,
    )?;
    debug.set("stats_text", lua.create_function(|_, ()| Ok(crate::latency::report()))?)?;
    debug.set(
        "stats_reset",
        lua.create_function(|_, ()| {
            crate::latency::reset();
            Ok(())
        })?,
    )?;
    de.set("debug", debug)?;

    lua.globals().set("de", de)?;
    Ok(())
}
