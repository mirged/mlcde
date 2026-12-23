//! `mlcde settings`: one window for sound, mouse & touchpad, monitors,
//! keyboard, appearance and power.
//!
//! It is drawn with mlcde's own software renderer (`draw.rs`), so it is tiny
//! and looks like the bar and menus. It holds no logic of its own: it reads
//! state with `de.settings.state()` and changes things with `de.settings.*`
//! over the IPC socket, so every setting is just as scriptable from init.lua
//! and mlcde stays the single source of truth (and persists the result).

use std::time::{Duration, Instant};

use mlua::{FromLua, Lua, Table, Value};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::config::parse_color;
use crate::draw::{Canvas, Font, mix};
use crate::keys::{self, Keymap};
use crate::layout::Rect;

const PANELS: [(&str, &str); 6] = [
    ("sound", "Sound"),
    ("mouse", "Mouse & touchpad"),
    ("monitors", "Monitors"),
    ("keyboard", "Keyboard"),
    ("appearance", "Appearance"),
    ("power", "Power & screen"),
];
const SIDEBAR: i32 = 200;
const REVERT_SECS: u64 = 15;
const TIMEOUTS: [(u32, &str); 9] = [
    (0, "never"),
    (60, "1 minute"),
    (120, "2 minutes"),
    (300, "5 minutes"),
    (600, "10 minutes"),
    (900, "15 minutes"),
    (1800, "30 minutes"),
    (3600, "1 hour"),
    (7200, "2 hours"),
];
const SWITCH_KEYS: [(&str, &str); 6] = [
    ("", "(none)"),
    ("grp:alt_shift_toggle", "Alt+Shift"),
    ("grp:ctrl_shift_toggle", "Ctrl+Shift"),
    ("grp:win_space_toggle", "Super+Space"),
    ("grp:caps_toggle", "Caps Lock"),
    ("grp:toggle", "Right Alt"),
];
const CAPS: [(&str, &str); 6] = [
    ("", "Caps Lock (default)"),
    ("caps:escape", "Escape"),
    ("ctrl:nocaps", "Control"),
    ("caps:swapescape", "swap with Escape"),
    ("caps:backspace", "Backspace"),
    ("caps:none", "nothing"),
];
const COLORS: [(&str, &str); 6] = [
    ("accent_bg", "Accent"),
    ("border_focus", "Focused border"),
    ("border_normal", "Border"),
    ("bar_bg", "Bar background"),
    ("bar_fg", "Bar text"),
    ("background", "Desktop"),
];

// ----------------------------------------------------------------------
// Small helpers over the Lua state tables

fn get<T: FromLua>(t: &Table, k: &str) -> Option<T> {
    t.get::<Option<T>>(k).ok().flatten()
}

fn seq(t: Option<Table>) -> Vec<Table> {
    t.map(|t| t.sequence_values::<Table>().filter_map(Result::ok).collect()).unwrap_or_default()
}

/// A Lua string literal (Rust's escapes are valid Lua 5.4 escapes).
fn lit(s: &str) -> String {
    format!("{s:?}")
}

fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

// ----------------------------------------------------------------------
// Widgets

enum Ctl {
    Heading,
    Note,
    Slider { v: f64, min: f64, max: f64, step: f64, unit: &'static str },
    Toggle(bool),
    Choice { opts: Vec<String>, sel: Option<usize> },
    Buttons(Vec<String>),
    Text(String),
    Color(String),
    Monitors,
}

struct Row {
    id: String,
    label: String,
    ctl: Ctl,
}

impl Row {
    fn new(id: impl Into<String>, label: impl Into<String>, ctl: Ctl) -> Row {
        Row { id: id.into(), label: label.into(), ctl }
    }
    fn heading(label: impl Into<String>) -> Row {
        Row::new("", label, Ctl::Heading)
    }
    fn note(label: impl Into<String>) -> Row {
        Row::new("", label, Ctl::Note)
    }
    fn focusable(&self) -> bool {
        !matches!(self.ctl, Ctl::Heading | Ctl::Note | Ctl::Monitors)
    }
}

enum Act {
    /// Slider moved while dragging (not saved yet).
    Live(f64),
    Set(f64),
    Toggle(bool),
    Choose(usize),
    Press(usize),
    Text(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Panel(usize),
    Row(usize),
    Button(usize, usize),
    Popup(usize),
    Mon(usize),
}

struct Popup {
    row: usize,
    opts: Vec<String>,
    sel: usize,
    top: usize,
}

enum Drag {
    Slider { row: usize, track: Rect, min: f64, max: f64, step: f64, v: f64 },
    Mon { idx: usize, start: (i32, i32), orig: (i32, i32) },
}

struct Edit {
    row: usize,
    text: String,
}

#[derive(Clone, Debug)]
struct Mon {
    name: String,
    enabled: bool,
    w: u32,
    h: u32,
    rate: f64,
    x: i32,
    y: i32,
    rotation: String,
    primary: bool,
    modes: Vec<(u32, u32, f64)>,
}

impl Mon {
    fn size(&self) -> (i32, i32) {
        let (w, h) = (self.w.max(320) as i32, self.h.max(200) as i32);
        if self.rotation == "left" || self.rotation == "right" { (h, w) } else { (w, h) }
    }
}

struct Pal {
    bg: u32,
    fg: u32,
    dim: u32,
    side: u32,
    accent: u32,
    accent_fg: u32,
    urgent: u32,
    field: u32,
}

pub struct App {
    conn: RustConnection,
    win: Window,
    gc: Gcontext,
    depth: u8,
    wm_delete: Atom,
    keymap: Keymap,
    numlock: u16,
    font: Font,
    title_font: Font,
    font_spec: (Vec<String>, f32),
    pal: Pal,
    size: (i32, i32),
    lua: Lua,
    state: Table,
    panel: usize,
    scroll: i32,
    content_h: i32,
    rows: Vec<Row>,
    hits: Vec<(Rect, Hit)>,
    focus: Option<usize>,
    popup: Option<Popup>,
    popup_rect: Rect,
    drag: Option<Drag>,
    edit: Option<Edit>,
    status: Option<(String, bool)>,
    mons: Vec<Mon>,
    mon_sel: usize,
    mon_map: (f64, f64, f64), // scale, origin x, origin y (area pixels per output pixel)
    mons_dirty: bool,
    pending: Option<Instant>,
    live_at: Instant,
    next_refresh: Instant,
    next_panel: Instant,
    test_text: String,
    running: bool,
}

/// `mlcde settings [panel]`
pub fn run(panel: Option<String>) -> Result<(), String> {
    let first = crate::ipc::request("return de.version").map_err(|e| format!("is mlcde running? {e}"))?;
    if first.starts_with("error: ") {
        return Err(first);
    }
    let (conn, screen_num) = RustConnection::connect(None).map_err(|e| format!("cannot open display: {e}"))?;
    let screen = conn.setup().roots[screen_num].clone();
    let lua = Lua::new();
    let state = lua.create_table().map_err(|e| e.to_string())?;
    let font = Font::load(&["sans".into(), "monospace".into()], 14.0)?;
    let title_font = Font::load(&["sans:bold".into(), "sans".into(), "monospace".into()], 19.0)?;
    let win = conn.generate_id().map_err(|e| e.to_string())?;
    let gc = conn.generate_id().map_err(|e| e.to_string())?;
    let (w, h) = (940, 660);
    conn.create_window(
        screen.root_depth,
        win,
        screen.root,
        0,
        0,
        w as u16,
        h as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new().background_pixel(0x1e1e2e).event_mask(
            EventMask::EXPOSURE
                | EventMask::KEY_PRESS
                | EventMask::BUTTON_PRESS
                | EventMask::BUTTON_RELEASE
                | EventMask::BUTTON_MOTION
                | EventMask::STRUCTURE_NOTIFY,
        ),
    )
    .map_err(|e| e.to_string())?;
    conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0)).map_err(|e| e.to_string())?;
    let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).ok().and_then(|c| c.reply().ok()).map(|r| r.atom);
    let (protocols, delete, net_name, utf8) =
        (atom("WM_PROTOCOLS"), atom("WM_DELETE_WINDOW"), atom("_NET_WM_NAME"), atom("UTF8_STRING"));
    let title = b"mlcde settings";
    let _ = conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, title);
    if let (Some(n), Some(u)) = (net_name, utf8) {
        let _ = conn.change_property8(PropMode::REPLACE, win, n, u, title);
    }
    let _ = conn.change_property8(
        PropMode::REPLACE,
        win,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        b"mlcde-settings\0Mlcde-settings\0",
    );
    if let (Some(p), Some(d)) = (protocols, delete) {
        let _ = conn.change_property32(PropMode::REPLACE, win, p, AtomEnum::ATOM, &[d]);
    }
    // WM_NORMAL_HINTS: minimum size
    let mut hints = [0u32; 18];
    hints[0] = 16;
    hints[5] = 640;
    hints[6] = 420;
    let _ = conn.change_property32(PropMode::REPLACE, win, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints);

    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let keymap = conn
        .get_keyboard_mapping(min, max - min + 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| Keymap { min_keycode: min, per: r.keysyms_per_keycode as usize, syms: r.keysyms })
        .unwrap_or_default();
    let panel = panel
        .and_then(|p| PANELS.iter().position(|(id, name)| p.eq_ignore_ascii_case(id) || p.eq_ignore_ascii_case(name)))
        .unwrap_or(0);
    let mut app = App {
        conn,
        win,
        gc,
        depth: screen.root_depth,
        wm_delete: delete.unwrap_or(0),
        keymap,
        numlock: keys::MOD2,
        font,
        title_font,
        font_spec: (vec![], 0.0),
        pal: Pal {
            bg: 0x1e1e2e,
            fg: 0xcdd6f4,
            dim: 0x6c7086,
            side: 0x181825,
            accent: 0x89b4fa,
            accent_fg: 0x11111b,
            urgent: 0xf38ba8,
            field: 0x313244,
        },
        size: (w, h),
        lua,
        state,
        panel,
        scroll: 0,
        content_h: 0,
        rows: vec![],
        hits: vec![],
        focus: None,
        popup: None,
        popup_rect: Rect::default(),
        drag: None,
        edit: None,
        status: None,
        mons: vec![],
        mon_sel: 0,
        mon_map: (1.0, 0.0, 0.0),
        mons_dirty: false,
        pending: None,
        live_at: Instant::now(),
        next_refresh: Instant::now() + Duration::from_secs(3),
        next_panel: Instant::now() + Duration::from_millis(600),
        test_text: String::new(),
        running: true,
    };
    app.refresh(None);
    let _ = app.conn.map_window(win);
    let _ = app.conn.flush();
    app.event_loop();
    Ok(())
}

impl App {
    // ------------------------------------------------------------------
    // Talking to mlcde

    fn say(&mut self, msg: impl Into<String>, err: bool) {
        self.status = Some((msg.into(), err));
    }

    fn ipc(&mut self, code: &str) -> Option<String> {
        match crate::ipc::request(code) {
            Ok(s) => match s.strip_prefix("error: ") {
                Some(e) => {
                    let e = e.lines().next().unwrap_or(e).to_string();
                    let e = e.split_once("]:").map(|x| x.1.trim().to_string()).unwrap_or(e);
                    self.say(e, true);
                    None
                }
                None => Some(s),
            },
            Err(e) => {
                self.say(format!("lost mlcde: {e}"), true);
                None
            }
        }
    }

    /// Runs a change; on success shows `ok` in the status line and re-reads `section`.
    fn change(&mut self, code: &str, section: &str, ok: &str) {
        if self.ipc(code).is_some() {
            self.say(ok, false);
        }
        self.refresh(Some(section));
    }

    fn refresh(&mut self, section: Option<&str>) {
        let code = match section {
            Some(s) => format!("return de.util.serialize(de.settings.state({}))", lit(s)),
            None => "return de.util.serialize(de.settings.state())".to_string(),
        };
        let Some(text) = self.ipc(&code) else { return };
        let t: mlua::Result<Table> = self.lua.load(format!("return {text}")).eval();
        match t {
            Ok(t) => {
                for (k, v) in t.pairs::<Value, Value>().filter_map(Result::ok) {
                    let _ = self.state.set(k, v);
                }
            }
            Err(e) => self.say(format!("bad reply: {e}"), true),
        }
        if section.is_none() || section == Some("outputs") {
            self.reset_mons();
        }
        if section.is_none() || section == Some("appearance") {
            self.restyle();
        }
    }

    /// Follows mlcde's own colors and font.
    fn restyle(&mut self) {
        let Some(cfg) = get::<Table>(&self.state, "config") else { return };
        if let Some(c) = get::<Table>(&cfg, "colors") {
            let col = |k: &str, d: u32| get::<String>(&c, k).and_then(|s| parse_color(&s).ok()).unwrap_or(d);
            self.pal.side = col("bar_bg", self.pal.side);
            self.pal.fg = col("bar_fg", self.pal.fg);
            self.pal.dim = col("dim_fg", self.pal.dim);
            self.pal.accent = col("accent_bg", self.pal.accent);
            self.pal.accent_fg = col("accent_fg", self.pal.accent_fg);
            self.pal.urgent = col("urgent_bg", self.pal.urgent);
            self.pal.bg = get::<String>(&cfg, "background").and_then(|s| parse_color(&s).ok()).unwrap_or(mix(
                self.pal.side,
                self.pal.fg,
                0.04,
            ));
            self.pal.field = mix(self.pal.bg, self.pal.fg, 0.10);
        }
        let fonts: Vec<String> = get::<Vec<String>>(&cfg, "font").unwrap_or_default();
        let size = get::<f64>(&cfg, "font_size").unwrap_or(14.0) as f32;
        if (fonts.clone(), size) != self.font_spec {
            let titles: Vec<String> = fonts.iter().map(|f| format!("{f}:bold")).chain(fonts.iter().cloned()).collect();
            if let Ok(f) = Font::load(&fonts, size) {
                self.font = f;
            }
            if let Ok(f) = Font::load(&titles, (size + 5.0).max(18.0)) {
                self.title_font = f;
            }
            self.font_spec = (fonts, size);
        }
        let _ = self
            .conn
            .change_window_attributes(self.win, &ChangeWindowAttributesAux::new().background_pixel(self.pal.bg));
    }

    // ------------------------------------------------------------------
    // Panels

    fn build_rows(&self) -> Vec<Row> {
        match PANELS[self.panel].0 {
            "sound" => self.sound_rows(),
            "mouse" => self.mouse_rows(),
            "monitors" => self.monitor_rows(),
            "keyboard" => self.keyboard_rows(),
            "appearance" => self.appearance_rows(),
            _ => self.power_rows(),
        }
    }

    fn sound_rows(&self) -> Vec<Row> {
        let Some(a) = get::<Table>(&self.state, "audio") else { return vec![Row::note("loading…")] };
        if !get::<bool>(&a, "available").unwrap_or(false) {
            return vec![Row::note("Sound settings need pactl (PulseAudio, or PipeWire with pipewire-pulse).")];
        }
        let mut rows = vec![];
        for (kind, list, title) in [("sink", "sinks", "Output"), ("source", "sources", "Input")] {
            rows.push(Row::heading(title));
            let devs = seq(get(&a, list));
            if devs.is_empty() {
                rows.push(Row::note(format!("no {} devices", title.to_lowercase())));
                continue;
            }
            let def: Option<String> = get(&a, kind);
            let names: Vec<String> = devs.iter().map(|d| get(d, "name").unwrap_or_default()).collect();
            let sel = names.iter().position(|n| Some(n) == def.as_ref());
            let opts = devs.iter().map(|d| get(d, "desc").unwrap_or_default()).collect();
            rows.push(Row::new(format!("{kind}.dev"), "Device", Ctl::Choice { opts, sel }));
            if let Some(d) = sel.map(|i| &devs[i]) {
                let v = get::<f64>(d, "volume").unwrap_or(0.0);
                rows.push(Row::new(
                    format!("{kind}.vol"),
                    "Volume",
                    Ctl::Slider { v, min: 0.0, max: 150.0, step: 1.0, unit: "%" },
                ));
                rows.push(Row::new(format!("{kind}.mute"), "Mute", Ctl::Toggle(get(d, "muted").unwrap_or(false))));
            }
        }
        let apps = seq(get(&a, "apps"));
        rows.push(Row::heading("Applications"));
        if apps.is_empty() {
            rows.push(Row::note("nothing is playing"));
        }
        for app in apps {
            let id = get::<i64>(&app, "id").unwrap_or(0);
            let desc: String = get(&app, "desc").unwrap_or_default();
            let v = get::<f64>(&app, "volume").unwrap_or(0.0);
            rows.push(Row::new(
                format!("app.vol:{id}"),
                desc,
                Ctl::Slider { v, min: 0.0, max: 150.0, step: 1.0, unit: "%" },
            ));
            rows.push(Row::new(format!("app.mute:{id}"), "    mute", Ctl::Toggle(get(&app, "muted").unwrap_or(false))));
        }
        rows
    }

    fn mouse_rows(&self) -> Vec<Row> {
        let devs = seq(get(&self.state, "input"));
        let mut rows = vec![];
        let mut plain = vec![];
        for d in devs.iter().filter(|d| get::<String>(d, "type").as_deref() != Some("keyboard")) {
            let name: String = get(d, "name").unwrap_or_default();
            let Some(s) = get::<Table>(d, "settings").filter(|s| s.pairs::<Value, Value>().next().is_some()) else {
                plain.push(name);
                continue;
            };
            let touchpad = get::<String>(d, "type").as_deref() == Some("touchpad");
            rows.push(Row::heading(if touchpad { format!("{name} (touchpad)") } else { name.clone() }));
            let id = |k: &str| format!("in.{k}:{name}");
            if let Some(v) = get::<f64>(&s, "speed") {
                rows.push(Row::new(
                    id("speed"),
                    "Pointer speed",
                    Ctl::Slider { v, min: -1.0, max: 1.0, step: 0.05, unit: "" },
                ));
            }
            if let Some(p) = get::<String>(&s, "accel_profile") {
                let opts = vec!["adaptive".to_string(), "flat (no acceleration)".to_string()];
                rows.push(Row::new(
                    id("accel_profile"),
                    "Acceleration",
                    Ctl::Choice { opts, sel: Some((p == "flat") as usize) },
                ));
            }
            for (k, label) in [
                ("natural_scroll", "Natural scrolling"),
                ("tap", "Tap to click"),
                ("disable_while_typing", "Disable while typing"),
                ("left_handed", "Left-handed"),
                ("middle_emulation", "Middle click with both buttons"),
            ] {
                if let Some(b) = get::<bool>(&s, k) {
                    rows.push(Row::new(id(k), label, Ctl::Toggle(b)));
                }
            }
        }
        if rows.is_empty() {
            rows.push(Row::note("No adjustable mice or touchpads (settings need the xf86-input-libinput driver)."));
        }
        if !plain.is_empty() {
            rows.push(Row::heading("Other devices"));
            for n in plain {
                rows.push(Row::note(format!("{n}: no adjustable settings")));
            }
        }
        rows
    }

    fn monitor_rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::new("mon.area", "", Ctl::Monitors)];
        if let Some(t) = self.pending {
            let left = REVERT_SECS.saturating_sub(t.elapsed().as_secs());
            rows.push(Row::heading(format!("Keep these settings? Reverting in {left} s")));
            rows.push(Row::new("mon.pending", "", Ctl::Buttons(vec!["Keep".into(), "Revert".into()])));
            return rows;
        }
        let Some(m) = self.mons.get(self.mon_sel) else {
            rows.push(Row::note("no monitors"));
            return rows;
        };
        rows.push(Row::heading(m.name.clone()));
        rows.push(Row::new("mon.enabled", "On", Ctl::Toggle(m.enabled)));
        if m.enabled {
            let mut sizes: Vec<(u32, u32)> = vec![];
            for &(w, h, _) in &m.modes {
                if !sizes.contains(&(w, h)) {
                    sizes.push((w, h));
                }
            }
            let sel = sizes.iter().position(|&s| s == (m.w, m.h));
            let opts = sizes
                .iter()
                .enumerate()
                .map(|(i, (w, h))| if i == 0 { format!("{w}×{h} (recommended)") } else { format!("{w}×{h}") });
            rows.push(Row::new("mon.res", "Resolution", Ctl::Choice { opts: opts.collect(), sel }));
            let rates: Vec<f64> = m.modes.iter().filter(|x| (x.0, x.1) == (m.w, m.h)).map(|x| x.2).collect();
            let sel = rates.iter().position(|r| (r - m.rate).abs() < 0.05);
            let opts = rates.iter().map(|r| if *r > 0.0 { format!("{r:.2} Hz") } else { "default".into() }).collect();
            rows.push(Row::new("mon.rate", "Refresh rate", Ctl::Choice { opts, sel }));
            let rots = ["normal", "left", "right", "inverted"];
            let sel = rots.iter().position(|r| *r == m.rotation);
            rows.push(Row::new(
                "mon.rot",
                "Rotation",
                Ctl::Choice { opts: rots.iter().map(|s| s.to_string()).collect(), sel },
            ));
            rows.push(Row::new("mon.primary", "Primary", Ctl::Toggle(m.primary)));
        }
        let label = if self.mons_dirty { "changed — not applied yet" } else { "" };
        rows.push(Row::new("mon.apply", label, Ctl::Buttons(vec!["Apply".into(), "Undo changes".into()])));
        rows.push(Row::note(
            "Drag the monitors to arrange them. Applied layouts are kept per set of connected monitors.",
        ));
        rows
    }

    fn keyboard_rows(&self) -> Vec<Row> {
        let Some(k) = get::<Table>(&self.state, "keyboard") else { return vec![Row::note("loading…")] };
        let opts: String = get(&k, "options").unwrap_or_default();
        let has = |o: &str| opts.split(',').any(|x| x == o);
        let switch = SWITCH_KEYS.iter().position(|s| !s.0.is_empty() && has(s.0)).unwrap_or(0);
        let caps = CAPS.iter().position(|s| !s.0.is_empty() && has(s.0)).unwrap_or(0);
        vec![
            Row::heading("Layout"),
            Row::new("kb.layouts", "Layouts", Ctl::Text(get(&k, "layouts").unwrap_or_default())),
            Row::new("kb.variants", "Variants", Ctl::Text(get(&k, "variants").unwrap_or_default())),
            Row::new(
                "kb.switch",
                "Switch layouts with",
                Ctl::Choice { opts: SWITCH_KEYS.iter().map(|s| s.1.into()).collect(), sel: Some(switch) },
            ),
            Row::new(
                "kb.caps",
                "Caps Lock key",
                Ctl::Choice { opts: CAPS.iter().map(|s| s.1.into()).collect(), sel: Some(caps) },
            ),
            Row::heading("Typing"),
            Row::new(
                "kb.delay",
                "Repeat delay",
                Ctl::Slider {
                    v: get(&k, "repeat_delay").unwrap_or(600.0),
                    min: 150.0,
                    max: 1000.0,
                    step: 10.0,
                    unit: " ms",
                },
            ),
            Row::new(
                "kb.rate",
                "Repeat rate",
                Ctl::Slider { v: get(&k, "repeat_rate").unwrap_or(25.0), min: 5.0, max: 80.0, step: 1.0, unit: "/s" },
            ),
            Row::new("kb.test", "Try it here", Ctl::Text(self.test_text.clone())),
            Row::note("Layouts and variants are comma-separated xkb names, e.g. \"us,ru\"."),
        ]
    }

    fn appearance_rows(&self) -> Vec<Row> {
        let Some(c) = get::<Table>(&self.state, "config") else { return vec![Row::note("loading…")] };
        let colors = get::<Table>(&c, "colors");
        let bar = get::<Table>(&c, "bar");
        let tec = get::<Table>(&c, "tectonic");
        let zoom = get::<Table>(&c, "zoom");
        let comp = get::<Table>(&c, "compositor");
        let n = |t: &Option<Table>, k: &str| t.as_ref().and_then(|t| get::<f64>(t, k)).unwrap_or(0.0);
        let fonts: Vec<String> = get(&c, "font").unwrap_or_default();
        let mut rows = vec![
            Row::heading("Text"),
            Row::new("ap.font", "Font", Ctl::Text(fonts.join(", "))),
            Row::new(
                "ap.font_size",
                "Font size",
                Ctl::Slider { v: get(&c, "font_size").unwrap_or(14.0), min: 8.0, max: 32.0, step: 1.0, unit: " px" },
            ),
            Row::heading("Colors"),
        ];
        for (k, label) in COLORS {
            let v = if k == "background" {
                get::<String>(&c, "background").unwrap_or_default()
            } else {
                colors.as_ref().and_then(|t| get::<String>(t, k)).unwrap_or_default()
            };
            rows.push(Row::new(format!("ap.c.{k}"), label, Ctl::Color(v)));
        }
        let top = bar.as_ref().and_then(|b| get::<String>(b, "position")).as_deref() != Some("bottom");
        rows.extend([
            Row::heading("Windows and bar"),
            Row::new(
                "ap.border",
                "Border width",
                Ctl::Slider { v: get(&c, "border_width").unwrap_or(2.0), min: 0.0, max: 10.0, step: 1.0, unit: " px" },
            ),
            Row::new(
                "ap.gaps",
                "Gaps (classic)",
                Ctl::Slider { v: get(&c, "gap_inner").unwrap_or(6.0), min: 0.0, max: 40.0, step: 1.0, unit: " px" },
            ),
            Row::new(
                "ap.bar",
                "Show the bar",
                Ctl::Toggle(bar.as_ref().and_then(|b| get(b, "enabled")).unwrap_or(true)),
            ),
            Row::new(
                "ap.bar_pos",
                "Bar position",
                Ctl::Choice { opts: vec!["top".into(), "bottom".into()], sel: Some(!top as usize) },
            ),
            Row::heading("Tectonic mode"),
            Row::new(
                "ap.t.gap",
                "Space between windows",
                Ctl::Slider { v: n(&tec, "gap"), min: 0.0, max: 64.0, step: 1.0, unit: " px" },
            ),
            Row::new(
                "ap.t.anim",
                "Animation",
                Ctl::Slider { v: n(&tec, "animation_ms"), min: 0.0, max: 500.0, step: 10.0, unit: " ms" },
            ),
            Row::new(
                "ap.t.spawn",
                "New windows",
                Ctl::Choice {
                    opts: vec!["free spot (nothing moves)".into(), "centre, push neighbours".into()],
                    sel: Some(
                        (tec.as_ref().and_then(|t| get::<String>(t, "spawn")).as_deref() == Some("push")) as usize,
                    ),
                },
            ),
            Row::heading("Zoom view"),
            Row::new(
                "ap.z.thumbs",
                "Window thumbnails",
                Ctl::Toggle(zoom.as_ref().and_then(|z| get(z, "thumbnails")).unwrap_or(true)),
            ),
            Row::new(
                "ap.z.anim",
                "Zoom animation",
                Ctl::Slider { v: n(&zoom, "animation_ms"), min: 0.0, max: 500.0, step: 10.0, unit: " ms" },
            ),
        ]);
        // #27 step 10: the GL compositor (experimental, off by default)
        let flag = |k: &str, d: bool| comp.as_ref().and_then(|t| get::<bool>(t, k)).unwrap_or(d);
        let on = comp.as_ref().and_then(|t| get::<String>(t, "backend")).as_deref() == Some("gl");
        rows.extend([
            Row::heading("Compositor (experimental)"),
            Row::new("ap.comp", "OpenGL compositor", Ctl::Toggle(on)),
            Row::new("ap.comp.vsync", "VSync", Ctl::Toggle(flag("vsync", true))),
            Row::new(
                "ap.comp.unredirect",
                "Step aside for fullscreen windows",
                Ctl::Toggle(flag("unredirect_fullscreen", true)),
            ),
            Row::note("Tear-free output. Games and video players can still ask to bypass it."),
        ]);
        rows
    }

    fn power_rows(&self) -> Vec<Row> {
        let Some(p) = get::<Table>(&self.state, "power") else { return vec![Row::note("loading…")] };
        let pick = |k: &str| {
            let v = get::<f64>(&p, k).unwrap_or(0.0) as u32;
            let mut opts: Vec<String> = TIMEOUTS.iter().map(|t| t.1.to_string()).collect();
            let sel = TIMEOUTS.iter().position(|t| t.0 == v).or_else(|| {
                opts.push(format!("{v} s"));
                Some(opts.len() - 1)
            });
            Ctl::Choice { opts, sel }
        };
        vec![
            Row::heading("Screen"),
            Row::new("pw.blank", "Blank the screen after", pick("blank")),
            Row::new("pw.off", "Turn the screen off after", pick("off")),
            Row::heading("Lock"),
            Row::new("pw.lock", "Lock after", pick("lock")),
            Row::new("pw.lock_cmd", "Lock command", Ctl::Text(get(&p, "lock_cmd").unwrap_or_default())),
            Row::note("What closing the lid does is up to systemd-logind (HandleLidSwitch in logind.conf)."),
        ]
    }

    // ------------------------------------------------------------------
    // Monitors

    fn reset_mons(&mut self) {
        let outs = seq(get(&self.state, "outputs"));
        let sel_name = self.mons.get(self.mon_sel).map(|m| m.name.clone());
        self.mons = outs
            .iter()
            .filter(|o| get::<bool>(o, "connected").unwrap_or(false) || get::<bool>(o, "enabled").unwrap_or(false))
            .map(|o| Mon {
                name: get(o, "name").unwrap_or_default(),
                enabled: get(o, "enabled").unwrap_or(false),
                w: get(o, "w").unwrap_or(0),
                h: get(o, "h").unwrap_or(0),
                rate: get(o, "rate").unwrap_or(0.0),
                x: get(o, "x").unwrap_or(0),
                y: get(o, "y").unwrap_or(0),
                rotation: get(o, "rotation").unwrap_or_else(|| "normal".into()),
                primary: get(o, "primary").unwrap_or(false),
                modes: seq(get(o, "modes"))
                    .iter()
                    .map(|m| (get(m, "w").unwrap_or(0), get(m, "h").unwrap_or(0), get(m, "rate").unwrap_or(0.0)))
                    .collect(),
            })
            .collect();
        self.mon_sel = sel_name.and_then(|n| self.mons.iter().position(|m| m.name == n)).unwrap_or(0);
        self.mons_dirty = false;
    }

    fn normalize_mons(&mut self) {
        let on: Vec<&Mon> = self.mons.iter().filter(|m| m.enabled).collect();
        let (Some(x0), Some(y0)) = (on.iter().map(|m| m.x).min(), on.iter().map(|m| m.y).min()) else { return };
        for m in self.mons.iter_mut().filter(|m| m.enabled) {
            m.x -= x0;
            m.y -= y0;
        }
    }

    /// Snaps monitor `i` against the edges of the others.
    fn snap_mon(&mut self, i: usize) {
        let (w, h) = self.mons[i].size();
        let (mut x, mut y) = (self.mons[i].x, self.mons[i].y);
        let thr = (24.0 / self.mon_map.0.max(0.01)) as i32;
        let (mut bx, mut by) = (thr + 1, thr + 1);
        let (mut sx, mut sy) = (x, y);
        for (j, o) in self.mons.iter().enumerate() {
            if j == i || !o.enabled {
                continue;
            }
            let (ow, oh) = o.size();
            for cx in [o.x - w, o.x + ow, o.x, o.x + ow - w] {
                if (cx - x).abs() < bx {
                    bx = (cx - x).abs();
                    sx = cx;
                }
            }
            for cy in [o.y - h, o.y + oh, o.y, o.y + oh - h] {
                if (cy - y).abs() < by {
                    by = (cy - y).abs();
                    sy = cy;
                }
            }
        }
        if bx <= thr {
            x = sx;
        }
        if by <= thr {
            y = sy;
        }
        self.mons[i].x = x;
        self.mons[i].y = y;
    }

    fn layout_literal(&self) -> String {
        let items: Vec<String> = self
            .mons
            .iter()
            .map(|m| {
                if m.enabled {
                    format!(
                        "{{ name = {}, enabled = true, w = {}, h = {}, rate = {}, x = {}, y = {}, rotation = {}, primary = {} }}",
                        lit(&m.name),
                        m.w,
                        m.h,
                        num(m.rate),
                        m.x,
                        m.y,
                        lit(&m.rotation),
                        m.primary
                    )
                } else {
                    format!("{{ name = {}, enabled = false }}", lit(&m.name))
                }
            })
            .collect();
        format!("{{ {} }}", items.join(", "))
    }

    fn mon_act(&mut self, id: &str, act: Act) {
        let i = self.mon_sel;
        match (id, act) {
            ("mon.pending", Act::Press(0)) => {
                if self.ipc("return de.settings.confirm_outputs()").is_some() {
                    self.say("monitor layout saved", false);
                }
                self.pending = None;
                self.refresh(Some("outputs"));
            }
            ("mon.pending", Act::Press(_)) => {
                let _ = self.ipc("return de.settings.revert_outputs()");
                self.pending = None;
                self.say("reverted", false);
                self.refresh(Some("outputs"));
            }
            ("mon.apply", Act::Press(0)) => {
                let code = format!("return de.settings.try_outputs({}, {REVERT_SECS})", self.layout_literal());
                if self.ipc(&code).is_some() {
                    self.pending = Some(Instant::now());
                    self.say("applied — keep or revert", false);
                }
                self.refresh(Some("outputs"));
            }
            ("mon.apply", Act::Press(_)) => self.reset_mons(),
            (_, act) if i < self.mons.len() => {
                let m = &mut self.mons[i];
                match (id, act) {
                    ("mon.enabled", Act::Toggle(b)) => {
                        if b && m.w == 0
                            && let Some(&(w, h, r)) = m.modes.first()
                        {
                            (m.w, m.h, m.rate) = (w, h, r);
                        }
                        m.enabled = b;
                        if b {
                            // put it to the right of the others
                            let right = self
                                .mons
                                .iter()
                                .enumerate()
                                .filter(|(j, o)| *j != i && o.enabled)
                                .map(|(_, o)| o.x + o.size().0)
                                .max()
                                .unwrap_or(0);
                            self.mons[i].x = right;
                            self.mons[i].y = 0;
                        }
                    }
                    ("mon.res", Act::Choose(k)) => {
                        let mut sizes: Vec<(u32, u32)> = vec![];
                        for &(w, h, _) in &m.modes {
                            if !sizes.contains(&(w, h)) {
                                sizes.push((w, h));
                            }
                        }
                        if let Some(&(w, h)) = sizes.get(k) {
                            let best = m.modes.iter().filter(|x| (x.0, x.1) == (w, h)).map(|x| x.2).fold(0.0, f64::max);
                            (m.w, m.h, m.rate) = (w, h, best);
                        }
                    }
                    ("mon.rate", Act::Choose(k)) => {
                        let rates: Vec<f64> =
                            m.modes.iter().filter(|x| (x.0, x.1) == (m.w, m.h)).map(|x| x.2).collect();
                        if let Some(&r) = rates.get(k) {
                            m.rate = r;
                        }
                    }
                    ("mon.rot", Act::Choose(k)) => {
                        m.rotation = ["normal", "left", "right", "inverted"][k.min(3)].to_string();
                    }
                    ("mon.primary", Act::Toggle(b)) => {
                        for (j, o) in self.mons.iter_mut().enumerate() {
                            o.primary = b && j == i;
                        }
                    }
                    _ => return,
                }
                self.mons_dirty = true;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------------
    // Applying changes

    fn act(&mut self, idx: usize, act: Act) {
        let Some(row) = self.rows.get(idx) else { return };
        let id = row.id.clone();
        if id.starts_with("mon.") {
            return self.mon_act(&id, act);
        }
        let (key, arg) =
            id.split_once(':').map(|(a, b)| (a.to_string(), b.to_string())).unwrap_or((id.clone(), String::new()));
        match (key.as_str(), act) {
            // sound
            (k @ ("sink.dev" | "source.dev"), Act::Choose(i)) => {
                let kind = &k[..k.len() - 4];
                let list = if kind == "sink" { "sinks" } else { "sources" };
                let Some(a) = get::<Table>(&self.state, "audio") else { return };
                let Some(name) = seq(get(&a, list)).get(i).and_then(|d| get::<String>(d, "name")) else { return };
                let code = format!("return de.settings.set('audio', nil, {{ {kind} = {} }})", lit(&name));
                self.change(&code, "audio", "default device changed");
            }
            (k @ ("sink.vol" | "source.vol"), Act::Live(v) | Act::Set(v)) => {
                let _ = self.ipc(&format!("de.audio.set_volume({}, nil, {})", lit(&k[..k.len() - 4]), num(v)));
            }
            (k @ ("sink.mute" | "source.mute"), Act::Toggle(b)) => {
                self.change(
                    &format!("de.audio.set_mute({}, nil, {b})", lit(&k[..k.len() - 5])),
                    "audio",
                    if b { "muted" } else { "unmuted" },
                );
            }
            ("app.vol", Act::Live(v) | Act::Set(v)) => {
                let _ = self.ipc(&format!("de.audio.set_volume('app', {arg}, {})", num(v)));
            }
            ("app.mute", Act::Toggle(b)) => self.change(&format!("de.audio.set_mute('app', {arg}, {b})"), "audio", ""),
            // mouse & touchpad
            ("in.speed", Act::Live(v)) => {
                let _ = self.ipc(&format!("de.input.set{{ device = {}, speed = {} }}", lit(&arg), num(v)));
            }
            (k, a) if k.starts_with("in.") => {
                let v = match (k, a) {
                    ("in.speed", Act::Set(v)) => num(v),
                    ("in.accel_profile", Act::Choose(i)) => lit(if i == 1 { "flat" } else { "adaptive" }),
                    (_, Act::Toggle(b)) => b.to_string(),
                    _ => return,
                };
                let code = format!("return de.settings.set('input', {}, {{ {} = {v} }})", lit(&arg), &k[3..]);
                self.change(&code, "input", "saved");
            }
            // keyboard
            ("kb.layouts", Act::Text(s)) => self.kb(&format!("layouts = {}", lit(s.trim()))),
            ("kb.variants", Act::Text(s)) => self.kb(&format!("variants = {}", lit(s.trim()))),
            (k @ ("kb.switch" | "kb.caps"), Act::Choose(i)) => {
                let table: &[(&str, &str)] = if k == "kb.switch" { &SWITCH_KEYS } else { &CAPS };
                let Some(kbd) = get::<Table>(&self.state, "keyboard") else { return };
                let cur: String = get(&kbd, "options").unwrap_or_default();
                let mut opts: Vec<String> = cur
                    .split(',')
                    .filter(|o| !o.is_empty() && !table.iter().any(|t| !t.0.is_empty() && t.0 == *o))
                    .map(str::to_string)
                    .collect();
                if let Some(t) = table.get(i).filter(|t| !t.0.is_empty()) {
                    opts.push(t.0.to_string());
                }
                self.kb(&format!("options = {}", lit(&opts.join(","))));
            }
            ("kb.delay", Act::Set(v)) => self.kb(&format!("repeat_delay = {}", num(v))),
            ("kb.rate", Act::Set(v)) => self.kb(&format!("repeat_rate = {}", num(v))),
            ("kb.test", Act::Text(s)) => self.test_text = s,
            // appearance
            (k, a) if k.starts_with("ap.") => {
                let v = match (k, a) {
                    ("ap.font", Act::Text(s)) => {
                        let list: Vec<String> = s.split(',').map(|f| lit(f.trim())).filter(|f| f != "\"\"").collect();
                        format!("font = {{ {} }}", list.join(", "))
                    }
                    ("ap.font_size", Act::Set(v)) => format!("font_size = {}", num(v)),
                    ("ap.border", Act::Set(v)) => format!("border_width = {}", num(v)),
                    ("ap.gaps", Act::Set(v)) => format!("gap_inner = {0}, gap_outer = {0}", num(v)),
                    ("ap.bar", Act::Toggle(b)) => format!("bar = {{ enabled = {b} }}"),
                    ("ap.bar_pos", Act::Choose(i)) => {
                        format!("bar = {{ position = {} }}", lit(if i == 1 { "bottom" } else { "top" }))
                    }
                    ("ap.t.gap", Act::Set(v)) => format!("tectonic = {{ gap = {} }}", num(v)),
                    ("ap.t.anim", Act::Set(v)) => format!("tectonic = {{ animation_ms = {} }}", num(v)),
                    ("ap.t.spawn", Act::Choose(i)) => {
                        format!("tectonic = {{ spawn = {} }}", lit(if i == 1 { "push" } else { "free" }))
                    }
                    ("ap.z.thumbs", Act::Toggle(b)) => format!("zoom = {{ thumbnails = {b} }}"),
                    ("ap.z.anim", Act::Set(v)) => format!("zoom = {{ animation_ms = {} }}", num(v)),
                    ("ap.comp", Act::Toggle(b)) => {
                        format!("compositor = {{ backend = {} }}", lit(if b { "gl" } else { "none" }))
                    }
                    ("ap.comp.vsync", Act::Toggle(b)) => format!("compositor = {{ vsync = {b} }}"),
                    ("ap.comp.unredirect", Act::Toggle(b)) => format!("compositor = {{ unredirect_fullscreen = {b} }}"),
                    (c, Act::Text(s)) if c.starts_with("ap.c.") => {
                        let s = s.trim().to_string();
                        if parse_color(&s).is_err() {
                            return self.say(format!("'{s}' is not a color (#rrggbb)"), true);
                        }
                        let name = &c[5..];
                        if name == "background" {
                            format!("background = {}", lit(&s))
                        } else {
                            format!("colors = {{ {name} = {} }}", lit(&s))
                        }
                    }
                    _ => return,
                };
                self.change(
                    &format!("return de.settings.set('appearance', nil, {{ {v} }})"),
                    "appearance",
                    "applied and saved",
                );
            }
            // power
            (k @ ("pw.blank" | "pw.off" | "pw.lock"), Act::Choose(i)) => {
                let Some(&(secs, _)) = TIMEOUTS.get(i) else { return };
                let code = format!("return de.settings.set('power', nil, {{ {} = {secs} }})", &k[3..]);
                self.change(&code, "power", "saved");
            }
            ("pw.lock_cmd", Act::Text(s)) => {
                self.change(
                    &format!("return de.settings.set('power', nil, {{ lock_cmd = {} }})", lit(s.trim())),
                    "power",
                    "saved",
                );
            }
            _ => {}
        }
    }

    fn kb(&mut self, field: &str) {
        self.change(&format!("return de.settings.set('keyboard', nil, {{ {field} }})"), "keyboard", "saved");
    }

    // ------------------------------------------------------------------
    // Drawing

    fn row_h(&self, r: &Row) -> i32 {
        let base = self.font.height + 18;
        match r.ctl {
            Ctl::Monitors => 260,
            Ctl::Heading => base + 8,
            _ => base,
        }
    }

    fn content_rect(&self) -> Rect {
        let sh = self.font.height + 14;
        Rect::new(SIDEBAR, 0, (self.size.0 - SIDEBAR).max(1), (self.size.1 - sh).max(1))
    }

    fn draw(&mut self) {
        self.rows = self.build_rows();
        let (w, h) = self.size;
        let p = &self.pal;
        let (bg, fg, dim, side, accent, accent_fg, urgent, field) =
            (p.bg, p.fg, p.dim, p.side, p.accent, p.accent_fg, p.urgent, p.field);
        let accent_top = mix(accent, 0xffffff, 0.22);
        let accent_bot = mix(accent, 0x000000, 0.12);
        let mut cv = Canvas::new(w.max(1) as usize, h.max(1) as usize, bg);
        // soft vertical wash across the content
        cv.round_rect_v(0, 0, w, h, 0, mix(bg, fg, 0.045), mix(bg, 0x000000, 0.10));
        let mut hits: Vec<(Rect, Hit)> = vec![];
        let fh = self.font.height;
        let area = self.content_rect();

        // rows
        let x0 = area.x + 28;
        let cw = area.w - 56;
        let label_w = (cw * 2 / 5).clamp(140, 320);
        let mut y = 20 - self.scroll;
        let t = PANELS[self.panel].1;
        let th = self.title_font.height;
        cv.round_rect_v(x0 - 14, y + 2, 4, (th - 4).max(4), 2, accent_top, accent);
        cv.text_at(&mut self.title_font, x0, y, t, fg);
        y += th + 16;
        let mut mon_area = None;
        for i in 0..self.rows.len() {
            let rh = self.row_h(&self.rows[i]);
            let row = &self.rows[i];
            let ty = y + (rh - fh) / 2;
            let ctl = Rect::new(x0 + label_w, y + 5, cw - label_w, rh - 10);
            let focused = self.focus == Some(i);
            if focused {
                cv.round_rect(x0 - 10, y + 1, cw + 20, rh - 2, 10, mix(bg, accent, 0.09));
            }
            match &row.ctl {
                Ctl::Heading => {
                    cv.text_at(&mut self.font, x0, y + rh - fh - 6, &row.label, accent);
                    cv.round_rect(x0, y + rh - 3, cw, 1, 0, mix(bg, dim, 0.5));
                }
                Ctl::Note => {
                    let t = self.font.truncate(&row.label, cw);
                    cv.text_at(&mut self.font, x0, ty, &t, dim);
                }
                Ctl::Monitors => mon_area = Some(Rect::new(x0, y + 6, cw, rh - 12)),
                _ => {
                    let t = self.font.truncate(&row.label, label_w - 12);
                    cv.text_at(&mut self.font, x0, ty, &t, fg);
                }
            }
            match &row.ctl {
                Ctl::Slider { v, min, max, step, unit } => {
                    let v = match &self.drag {
                        Some(Drag::Slider { row, v, .. }) if *row == i => *v,
                        _ => *v,
                    };
                    let vw = self.font.text_width("-0.00 ms") + 12;
                    let track = Rect::new(ctl.x, ctl.y + ctl.h / 2 - 3, (ctl.w - vw).max(40), 6);
                    let k = ((v - min) / (max - min)).clamp(0.0, 1.0);
                    cv.round_rect(track.x, track.y, track.w, track.h, 3, mix(field, 0x000000, 0.18));
                    let fillw = (track.w as f64 * k).round() as i32;
                    if fillw > 0 {
                        cv.round_glow(track.x - 2, track.y - 2, fillw + 4, track.h + 4, 4, accent, 45, 6.0);
                        cv.round_rect_v(track.x, track.y, fillw, track.h, 3, accent_top, accent_bot);
                    }
                    let d = 18;
                    let kx = track.x + fillw - d / 2;
                    let ky = ctl.y + (ctl.h - d) / 2;
                    if focused {
                        cv.round_glow(kx - 2, ky - 2, d + 4, d + 4, d / 2 + 2, accent, 110, 10.0);
                        cv.round_rect_v(kx, ky, d, d, d / 2, mix(accent, 0xffffff, 0.45), accent);
                    } else {
                        cv.round_rect_v(kx, ky, d, d, d / 2, mix(fg, 0xffffff, 0.35), mix(fg, 0x000000, 0.08));
                    }
                    let text = if *step < 1.0 { format!("{v:+.2}{unit}") } else { format!("{v:.0}{unit}") };
                    cv.text_at(&mut self.font, track.x + track.w + 12, ty, &text, fg);
                    hits.push((Rect::new(track.x - 8, ctl.y, track.w + 16, ctl.h), Hit::Row(i)));
                }
                Ctl::Toggle(on) => {
                    let r = Rect::new(ctl.x, ctl.y + (ctl.h - 24) / 2, 46, 24);
                    if *on {
                        cv.round_glow(r.x - 2, r.y - 2, r.w + 4, r.h + 4, 14, accent, 70, 8.0);
                        cv.round_rect_v(r.x, r.y, r.w, r.h, 12, accent_top, accent_bot);
                    } else {
                        cv.round_rect(r.x, r.y, r.w, r.h, 12, mix(field, 0x000000, 0.15));
                        cv.round_outline(r.x, r.y, r.w, r.h, 12, 1, mix(field, fg, 0.18));
                    }
                    let d = 18;
                    let kx = if *on { r.x + r.w - d - 3 } else { r.x + 3 };
                    cv.round_rect_v(kx, r.y + 3, d, d, d / 2, 0xffffff, mix(0xffffff, fg, 0.18));
                    if focused {
                        cv.round_outline(r.x - 3, r.y - 3, r.w + 6, r.h + 6, 15, 1, accent);
                    }
                    cv.text_at(&mut self.font, r.x + r.w + 12, ty, if *on { "on" } else { "off" }, dim);
                    hits.push((Rect::new(r.x, ctl.y, r.w + 60, ctl.h), Hit::Row(i)));
                }
                Ctl::Choice { opts, sel } => {
                    let r = Rect::new(ctl.x, ctl.y, ctl.w.min(420), ctl.h);
                    cv.round_rect(r.x, r.y, r.w, r.h, 8, field);
                    cv.fill(r.x + 8, r.y + 1, r.w - 16, 1, mix(field, 0xffffff, 0.08));
                    cv.round_outline(r.x, r.y, r.w, r.h, 8, 1, if focused { accent } else { mix(field, fg, 0.15) });
                    let text = sel.and_then(|s| opts.get(s)).cloned().unwrap_or_else(|| "—".into());
                    let t = self.font.truncate(&text, r.w - 40);
                    cv.text_at(&mut self.font, r.x + 10, ty, &t, fg);
                    cv.text_at(&mut self.font, r.x + r.w - 22, ty, "▾", dim);
                    hits.push((r, Hit::Row(i)));
                }
                Ctl::Buttons(labels) => {
                    let mut bx = ctl.x;
                    for (k, l) in labels.iter().enumerate() {
                        let bw = self.font.text_width(l) + 32;
                        let primary = k == 0;
                        if primary {
                            if focused {
                                cv.round_glow(bx, ctl.y, bw, ctl.h, 8, accent, 60, 7.0);
                            }
                            cv.round_rect_v(bx, ctl.y, bw, ctl.h, 8, accent_top, accent_bot);
                        } else {
                            cv.round_rect(bx, ctl.y, bw, ctl.h, 8, field);
                            cv.round_outline(bx, ctl.y, bw, ctl.h, 8, 1, mix(field, fg, 0.18));
                        }
                        if focused && k == 0 {
                            cv.round_outline(bx - 3, ctl.y - 3, bw + 6, ctl.h + 6, 11, 1, accent);
                        }
                        cv.text_at(&mut self.font, bx + 16, ty, l, if primary { accent_fg } else { fg });
                        hits.push((Rect::new(bx, ctl.y, bw, ctl.h), Hit::Button(i, k)));
                        bx += bw + 10;
                    }
                    if !row.label.is_empty() {
                        cv.text_at(&mut self.font, bx + 8, ty, &row.label, urgent);
                    }
                }
                Ctl::Text(v) | Ctl::Color(v) => {
                    let swatch = matches!(row.ctl, Ctl::Color(_));
                    let r = Rect::new(ctl.x, ctl.y, if swatch { 180 } else { ctl.w.min(420) }, ctl.h);
                    let editing = self.edit.as_ref().filter(|e| e.row == i);
                    cv.round_rect(r.x, r.y, r.w, r.h, 8, field);
                    cv.fill(r.x + 8, r.y + 1, r.w - 16, 1, mix(field, 0xffffff, 0.08));
                    cv.round_outline(
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        8,
                        1,
                        if editing.is_some() || focused { accent } else { mix(field, fg, 0.15) },
                    );
                    let text = editing.map(|e| e.text.as_str()).unwrap_or(v);
                    let t = self.font.truncate(text, r.w - 20);
                    let tw = cv.text_at(&mut self.font, r.x + 8, ty, &t, fg);
                    if editing.is_some() {
                        cv.fill(r.x + 9 + tw, ty, 2, fh, accent);
                    }
                    if swatch && let Ok(c) = parse_color(editing.map(|e| e.text.as_str()).unwrap_or(v)) {
                        cv.round_rect(r.x + r.w + 10, r.y, r.h * 2, r.h, 5, c);
                        cv.round_outline(r.x + r.w + 10, r.y, r.h * 2, r.h, 5, 1, mix(bg, fg, 0.3));
                    }
                    hits.push((r, Hit::Row(i)));
                }
                _ => {}
            }
            y += rh;
        }
        self.content_h = y + self.scroll + 24;

        // monitor arrangement
        if let Some(a) = mon_area {
            cv.round_rect(a.x, a.y, a.w, a.h, 10, mix(bg, side, 0.6));
            cv.round_outline(a.x, a.y, a.w, a.h, 10, 1, mix(bg, fg, 0.12));
            let on: Vec<usize> = (0..self.mons.len()).filter(|&i| self.mons[i].enabled).collect();
            let off: Vec<usize> = (0..self.mons.len()).filter(|&i| !self.mons[i].enabled).collect();
            let (mut bx0, mut by0, mut bx1, mut by1) = (0, 0, 1, 1);
            for &i in &on {
                let m = &self.mons[i];
                let (mw, mh) = m.size();
                bx0 = bx0.min(m.x);
                by0 = by0.min(m.y);
                bx1 = bx1.max(m.x + mw);
                by1 = by1.max(m.y + mh);
            }
            // disabled monitors queue up to the right
            let extra: i32 = off.iter().map(|&i| self.mons[i].size().0 + 200).sum();
            let (tw, th) = ((bx1 - bx0 + extra) as f64, (by1 - by0) as f64);
            let pad = 24.0;
            let s = ((a.w as f64 - 2.0 * pad) / tw.max(1.0)).min((a.h as f64 - 2.0 * pad) / th.max(1.0)).min(0.25);
            let ox = a.x as f64 + (a.w as f64 - tw * s) / 2.0 - bx0 as f64 * s;
            let oy = a.y as f64 + (a.h as f64 - th * s) / 2.0 - by0 as f64 * s;
            self.mon_map = (s, ox, oy);
            let mut qx = bx1 + 200;
            for i in 0..self.mons.len() {
                let m = self.mons[i].clone();
                let (mw, mh) = m.size();
                let (wx, wy) = if m.enabled {
                    (m.x, m.y)
                } else {
                    let p = (qx, by0);
                    qx += mw + 200;
                    p
                };
                let r = Rect::new(
                    (ox + wx as f64 * s).round() as i32,
                    (oy + wy as f64 * s).round() as i32,
                    ((mw as f64 * s).round() as i32).max(20),
                    ((mh as f64 * s).round() as i32).max(14),
                );
                let sel = i == self.mon_sel;
                let (fill, fill_bot) = if !m.enabled {
                    (mix(bg, fg, 0.05), mix(bg, fg, 0.02))
                } else if sel {
                    (mix(field, accent, 0.40), mix(field, accent, 0.25))
                } else {
                    (mix(field, 0xffffff, 0.05), mix(field, 0x000000, 0.12))
                };
                if sel {
                    cv.round_glow(r.x - 2, r.y - 2, r.w + 4, r.h + 4, 7, accent, 60, 7.0);
                }
                cv.round_rect_v(r.x, r.y, r.w, r.h, 6, fill, fill_bot);
                cv.round_outline(r.x, r.y, r.w, r.h, 6, if sel { 2 } else { 1 }, if sel { accent } else { dim });
                let name = self.font.truncate(&m.name, r.w - 12);
                cv.text_at(&mut self.font, r.x + 6, r.y + 6, &name, fg);
                let detail = if m.enabled {
                    let rate = if m.rate > 0.0 { format!(" {:.0} Hz", m.rate) } else { String::new() };
                    format!("{}×{}{rate}{}", m.w, m.h, if m.primary { " ★" } else { "" })
                } else {
                    "off".into()
                };
                let d = self.font.truncate(&detail, r.w - 12);
                if r.h > 2 * fh + 14 {
                    cv.text_at(&mut self.font, r.x + 6, r.y + 10 + fh, &d, dim);
                }
                hits.push((r, Hit::Mon(i)));
            }
        }

        // sidebar (over the rows, which may scroll under it)
        cv.round_rect_v(0, 0, SIDEBAR, h, 0, mix(side, accent, 0.06), mix(side, 0x000000, 0.16));
        cv.fill(SIDEBAR - 1, 0, 1, h, mix(side, fg, 0.10));
        cv.text_at(&mut self.title_font, 20, 18, "Settings", fg);
        cv.round_rect_v(20, 18 + self.title_font.height + 4, 36, 3, 2, accent_top, accent);
        for (i, (_, name)) in PANELS.iter().enumerate() {
            let r = Rect::new(10, 76 + i as i32 * (fh + 22), SIDEBAR - 20, fh + 16);
            if i == self.panel {
                cv.round_glow(r.x, r.y, r.w, r.h, 10, accent, 60, 6.0);
                cv.round_rect_v(r.x, r.y, r.w, r.h, 10, accent_top, accent_bot);
            }
            let ty = r.y + (r.h - fh) / 2;
            cv.text_at(
                &mut self.font,
                r.x + 14,
                ty,
                name,
                if i == self.panel { accent_fg } else { mix(fg, dim, 0.25) },
            );
            hits.push((r, Hit::Panel(i)));
        }

        // status line
        let sh = fh + 14;
        cv.round_rect_v(0, h - sh, w, sh, 0, mix(side, fg, 0.04), mix(side, 0x000000, 0.12));
        cv.fill(0, h - sh, w, 1, mix(side, fg, 0.12));
        let (msg, err) = match &self.status {
            Some((m, e)) => (m.clone(), *e),
            None => {
                let path = get::<String>(&self.state, "path").unwrap_or_default();
                let home = std::env::var("HOME").unwrap_or_default();
                let path = if !home.is_empty() && path.starts_with(&home) {
                    format!("~{}", &path[home.len()..])
                } else {
                    path
                };
                (format!("Changes apply right away and are saved to {path}"), false)
            }
        };
        let t = self.font.truncate(&msg, w - 24);
        cv.text_at(&mut self.font, 12, h - sh + 7, &t, if err { urgent } else { dim });

        // popup
        if let Some(pp) = &self.popup {
            let anchor = hits.iter().find(|(_, x)| *x == Hit::Row(pp.row)).map(|h| h.0).unwrap_or(Rect::new(
                x0 + label_w,
                100,
                300,
                fh + 8,
            ));
            let ih = fh + 12;
            let n = pp.opts.len().min(12);
            let pw = anchor.w.max(220);
            let mut py = anchor.y + anchor.h + 2;
            if py + n as i32 * ih > h - sh {
                py = (anchor.y - 2 - n as i32 * ih).max(4);
            }
            let r = Rect::new(anchor.x, py, pw, n as i32 * ih);
            cv.round_glow(r.x - 1, r.y - 1, r.w + 2, r.h + 2, 10, mix(side, 0x000000, 0.7), 130, 10.0);
            cv.round_rect(r.x - 1, r.y - 1, r.w + 2, r.h + 2, 10, accent);
            cv.round_rect_v(r.x, r.y, r.w, r.h, 9, mix(side, 0xffffff, 0.07), mix(side, 0x000000, 0.05));
            for (k, o) in pp.opts.iter().enumerate().skip(pp.top).take(n) {
                let iy = r.y + (k - pp.top) as i32 * ih;
                if k == pp.sel {
                    cv.round_rect_v(r.x + 2, iy + 1, r.w - 4, ih - 2, 6, accent_top, accent_bot);
                }
                let t = self.font.truncate(o, r.w - 20);
                cv.text_at(&mut self.font, r.x + 10, iy + 6, &t, if k == pp.sel { accent_fg } else { fg });
                hits.push((Rect::new(r.x, iy, r.w, ih), Hit::Popup(k)));
            }
            self.popup_rect = r;
        }

        self.hits = hits;
        cv.put(&self.conn, self.win, self.gc, self.depth);
        let _ = self.conn.flush();
    }

    // ------------------------------------------------------------------
    // Input

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    fn slider_value(track: Rect, x: i32, min: f64, max: f64, step: f64) -> f64 {
        let k = ((x - track.x) as f64 / track.w.max(1) as f64).clamp(0.0, 1.0);
        let v = min + (max - min) * k;
        ((v / step).round() * step).clamp(min, max)
    }

    fn commit_edit(&mut self) {
        if let Some(e) = self.edit.take() {
            let cur = match self.rows.get(e.row).map(|r| &r.ctl) {
                Some(Ctl::Text(v) | Ctl::Color(v)) => v.clone(),
                _ => return,
            };
            if e.text != cur {
                self.act(e.row, Act::Text(e.text));
            }
        }
    }

    fn set_panel(&mut self, i: usize) {
        self.commit_edit();
        self.panel = i % PANELS.len();
        self.scroll = 0;
        self.focus = None;
        self.popup = None;
        self.status = None;
        let section = match PANELS[self.panel].0 {
            "sound" => "audio",
            "mouse" => "input",
            "monitors" => "outputs",
            s => s,
        };
        if !(section == "outputs" && (self.mons_dirty || self.pending.is_some())) {
            self.refresh(Some(section));
        }
    }

    fn open_popup(&mut self, row: usize) {
        if let Some(Ctl::Choice { opts, sel }) = self.rows.get(row).map(|r| &r.ctl) {
            let sel = sel.unwrap_or(0);
            self.popup = Some(Popup { row, opts: opts.clone(), sel, top: sel.saturating_sub(11) });
        }
    }

    fn press(&mut self, x: i32, y: i32, button: u8) {
        if let Some(pp) = self.popup.take() {
            match (button, self.hit(x, y)) {
                (1, Some(Hit::Popup(k))) => self.act(pp.row, Act::Choose(k)),
                (4 | 5, _) if self.popup_rect.contains(x, y) => {
                    let mut pp = pp;
                    let max_top = pp.opts.len().saturating_sub(12);
                    pp.top = if button == 4 { pp.top.saturating_sub(1) } else { (pp.top + 1).min(max_top) };
                    self.popup = Some(pp);
                }
                _ => {}
            }
            return;
        }
        let hit = self.hit(x, y);
        if button == 4 || button == 5 {
            let d = if button == 4 { 1.0 } else { -1.0 };
            if let Some(Hit::Row(i)) = hit
                && let Some(Ctl::Slider { v, min, max, step, .. }) = self.rows.get(i).map(|r| &r.ctl)
            {
                let nv = (v + d * step).clamp(*min, *max);
                return self.act(i, Act::Set(nv));
            }
            let max = (self.content_h - self.content_rect().h).max(0);
            self.scroll = (self.scroll - d as i32 * 48).clamp(0, max);
            return;
        }
        if button != 1 {
            return;
        }
        if !matches!(hit, Some(Hit::Row(i)) if self.edit.as_ref().is_some_and(|e| e.row == i)) {
            self.commit_edit();
        }
        match hit {
            Some(Hit::Panel(i)) => self.set_panel(i),
            Some(Hit::Button(i, k)) => {
                self.focus = Some(i);
                self.act(i, Act::Press(k));
            }
            Some(Hit::Mon(i)) => {
                self.mon_sel = i;
                if self.pending.is_none() && self.mons[i].enabled {
                    self.drag = Some(Drag::Mon { idx: i, start: (x, y), orig: (self.mons[i].x, self.mons[i].y) });
                }
            }
            Some(Hit::Row(i)) => {
                self.focus = Some(i);
                match &self.rows[i].ctl {
                    Ctl::Slider { min, max, step, .. } => {
                        let r = self.hits.iter().find(|h| h.1 == Hit::Row(i)).map(|h| h.0).unwrap_or_default();
                        let track = Rect::new(r.x + 8, r.y, r.w - 16, r.h);
                        let v = Self::slider_value(track, x, *min, *max, *step);
                        self.drag = Some(Drag::Slider { row: i, track, min: *min, max: *max, step: *step, v });
                        self.act(i, Act::Live(v));
                        self.live_at = Instant::now();
                    }
                    Ctl::Toggle(on) => {
                        let on = !*on;
                        self.act(i, Act::Toggle(on));
                    }
                    Ctl::Choice { .. } => self.open_popup(i),
                    Ctl::Text(v) | Ctl::Color(v) if self.edit.as_ref().is_none_or(|e| e.row != i) => {
                        self.edit = Some(Edit { row: i, text: v.clone() });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn motion(&mut self, x: i32, y: i32) {
        match &mut self.drag {
            Some(Drag::Slider { row: _, track, min, max, step, v }) => {
                let nv = Self::slider_value(*track, x, *min, *max, *step);
                if nv != *v {
                    *v = nv;
                    // Apply on release (Act::Set) instead of every drag step,
                    // so pactl/xinput aren't flooded while dragging.
                }
            }
            Some(Drag::Mon { idx, start, orig }) => {
                let s = self.mon_map.0.max(0.0001);
                let m = &mut self.mons[*idx];
                m.x = orig.0 + ((x - start.0) as f64 / s).round() as i32;
                m.y = orig.1 + ((y - start.1) as f64 / s).round() as i32;
                self.mons_dirty = true;
            }
            None => {}
        }
    }

    fn release(&mut self) {
        match self.drag.take() {
            Some(Drag::Slider { row, v, .. }) => self.act(row, Act::Set(v)),
            Some(Drag::Mon { idx, orig, .. }) if (self.mons[idx].x, self.mons[idx].y) != orig => {
                self.snap_mon(idx);
                self.normalize_mons();
            }
            Some(Drag::Mon { .. }) | None => {}
        }
    }

    fn key(&mut self, code: u8, state: KeyButMask) {
        let st = keys::clean_state(state, self.numlock);
        let shift = st & keys::SHIFT != 0;
        let ctrl = st & keys::CONTROL != 0;
        let base = self.keymap.keysym(code, 0);
        let sym = self.keymap.keysym(code, if shift { 1 } else { 0 });
        // popup list
        if let Some(pp) = self.popup.as_mut() {
            match base {
                0xff1b => self.popup = None,
                0xff52 => pp.sel = pp.sel.saturating_sub(1),
                0xff54 => pp.sel = (pp.sel + 1).min(pp.opts.len().saturating_sub(1)),
                0xff0d | 0xff8d | 0x20 => {
                    let (row, k) = (pp.row, pp.sel);
                    self.popup = None;
                    self.act(row, Act::Choose(k));
                }
                _ => {}
            }
            if let Some(pp) = self.popup.as_mut() {
                if pp.sel < pp.top {
                    pp.top = pp.sel;
                } else if pp.sel >= pp.top + 12 {
                    pp.top = pp.sel - 11;
                }
            }
            return;
        }
        // text editing
        if let Some(e) = self.edit.as_mut() {
            match base {
                0xff1b => self.edit = None,
                0xff0d | 0xff8d | 0xff09 => self.commit_edit(),
                0xff08 => {
                    e.text.pop();
                }
                0x75 if ctrl => e.text.clear(),
                _ => {
                    if !ctrl && let Some(c) = keys::keysym_to_char(sym) {
                        e.text.push(c);
                    }
                }
            }
            return;
        }
        let focusable: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].focusable()).collect();
        match base {
            0xff1b | 0x71 if base == 0xff1b || ctrl => self.running = false, // Esc, Ctrl+q
            0x77 if ctrl => self.running = false,
            0xff55 => self.set_panel(self.panel + PANELS.len() - 1),
            0xff56 => self.set_panel(self.panel + 1),
            0xff09 | 0xfe20 | 0xff52 | 0xff54 => {
                let back = (base == 0xff09 && shift) || base == 0xfe20 || base == 0xff52;
                if ctrl && (base == 0xff52 || base == 0xff54 || base == 0xff09) {
                    return self.set_panel(if back { self.panel + PANELS.len() - 1 } else { self.panel + 1 });
                }
                if focusable.is_empty() {
                    return;
                }
                let pos = self.focus.and_then(|f| focusable.iter().position(|&i| i == f));
                let next = match (pos, back) {
                    (None, false) => 0,
                    (None, true) => focusable.len() - 1,
                    (Some(p), false) => (p + 1) % focusable.len(),
                    (Some(p), true) => (p + focusable.len() - 1) % focusable.len(),
                };
                self.focus = Some(focusable[next]);
                self.ensure_visible(focusable[next]);
            }
            0xff51 | 0xff53 => {
                let d = if base == 0xff51 { -1.0 } else { 1.0 };
                let Some(i) = self.focus else { return };
                match &self.rows[i].ctl {
                    Ctl::Slider { v, min, max, step, .. } => {
                        let nv = (v + d * step * if shift { 10.0 } else { 1.0 }).clamp(*min, *max);
                        self.act(i, Act::Set(nv));
                    }
                    Ctl::Choice { opts, sel } => {
                        let n = opts.len() as i32;
                        if n > 0 {
                            let k = (sel.unwrap_or(0) as i32 + d as i32).clamp(0, n - 1) as usize;
                            if Some(k) != *sel {
                                self.act(i, Act::Choose(k));
                            }
                        }
                    }
                    Ctl::Toggle(on) if *on != (d > 0.0) => {
                        self.act(i, Act::Toggle(d > 0.0));
                    }
                    _ => {}
                }
            }
            0x20 | 0xff0d | 0xff8d => {
                let Some(i) = self.focus else { return };
                match &self.rows[i].ctl {
                    Ctl::Toggle(on) => {
                        let on = !*on;
                        self.act(i, Act::Toggle(on));
                    }
                    Ctl::Choice { .. } => self.open_popup(i),
                    Ctl::Buttons(_) => self.act(i, Act::Press(0)),
                    Ctl::Text(v) | Ctl::Color(v) => self.edit = Some(Edit { row: i, text: v.clone() }),
                    _ => {}
                }
            }
            0x31..=0x36 if st & (keys::MOD1 | keys::CONTROL) != 0 => self.set_panel((base - 0x31) as usize),
            _ => {}
        }
    }

    fn ensure_visible(&mut self, row: usize) {
        let mut y = 24 + self.font.height + 22;
        for i in 0..row {
            y += self.row_h(&self.rows[i]);
        }
        let rh = self.row_h(&self.rows[row]);
        let view = self.content_rect().h;
        if y - self.scroll < 0 {
            self.scroll = y - 12;
        } else if y + rh - self.scroll > view {
            self.scroll = y + rh - view + 12;
        }
        self.scroll = self.scroll.max(0);
    }

    // ------------------------------------------------------------------

    fn event_loop(&mut self) {
        use std::os::fd::AsRawFd;
        let fd = self.conn.stream().as_raw_fd();
        let mut dirty = true;
        while self.running {
            while let Ok(Some(ev)) = self.conn.poll_for_event() {
                dirty = true;
                match ev {
                    Event::Expose(_) => {}
                    Event::ConfigureNotify(e) if e.window == self.win => {
                        self.size = (e.width as i32, e.height as i32);
                    }
                    Event::ButtonPress(e) => self.press(e.event_x as i32, e.event_y as i32, e.detail),
                    Event::MotionNotify(e) => self.motion(e.event_x as i32, e.event_y as i32),
                    Event::ButtonRelease(e) if e.detail == 1 => self.release(),
                    Event::KeyPress(e) => self.key(e.detail, e.state),
                    Event::MappingNotify(_) => {
                        let setup = self.conn.setup();
                        let (min, max) = (setup.min_keycode, setup.max_keycode);
                        if let Ok(Ok(r)) = self.conn.get_keyboard_mapping(min, max - min + 1).map(|c| c.reply()) {
                            self.keymap =
                                Keymap { min_keycode: min, per: r.keysyms_per_keycode as usize, syms: r.keysyms };
                        }
                    }
                    Event::ClientMessage(e) if e.data.as_data32()[0] == self.wm_delete => self.running = false,
                    _ => {}
                }
            }
            if !self.running {
                break;
            }
            // the revert countdown, and sound levels that change behind our back
            if let Some(t) = self.pending {
                if t.elapsed() >= Duration::from_secs(REVERT_SECS) {
                    self.pending = None;
                    self.say("monitor settings reverted", false);
                    self.refresh(Some("outputs"));
                }
                dirty = true;
            }
            if Instant::now() >= self.next_panel {
                self.next_panel = Instant::now() + Duration::from_millis(600);
                if let Ok(p) = crate::ipc::request("return de.settings.take_panel() or ''")
                    && let Some(i) = PANELS.iter().position(|(id, _)| *id == p.trim())
                    && i != self.panel
                {
                    self.set_panel(i);
                    dirty = true;
                }
            }
            if Instant::now() >= self.next_refresh {
                self.next_refresh = Instant::now() + Duration::from_secs(3);
                if PANELS[self.panel].0 == "sound" && self.drag.is_none() && self.popup.is_none() {
                    self.refresh(Some("audio"));
                    dirty = true;
                }
            }
            if dirty {
                self.draw();
                dirty = false;
            }
            let wait = if self.pending.is_some() { 250 } else { 1000 };
            let mut fds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }];
            unsafe {
                libc::poll(fds.as_mut_ptr(), 1, wait);
            }
        }
        let _ = self.conn.destroy_window(self.win);
        let _ = self.conn.flush();
    }
}
