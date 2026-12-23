//! Runtime configuration, set from Lua via `de.config{...}`.

use mlua::{Table, Value};

use crate::keys;

#[derive(Clone, Debug)]
pub struct Colors {
    pub border_normal: u32,
    pub border_focus: u32,
    pub border_urgent: u32,
    pub bar_bg: u32,
    pub bar_fg: u32,
    pub accent_bg: u32,
    pub accent_fg: u32,
    pub dim_fg: u32,
    pub urgent_bg: u32,
    pub urgent_fg: u32,
    pub menu_bg: u32,
    pub menu_fg: u32,
    pub menu_sel_bg: u32,
    pub menu_sel_fg: u32,
}

/// `notifications = { enabled = true, timeout = 5, width = 360,
/// position = "top_right", max_visible = 5 }`
#[derive(Clone, Debug, PartialEq)]
pub struct NotifyConfig {
    /// Serve org.freedesktop.Notifications (unless another daemon does).
    pub enabled: bool,
    /// Seconds a popup stays when the app doesn't say (critical ones stay).
    pub timeout: f64,
    pub width: i32,
    /// top_right | top_left | bottom_right | bottom_left
    pub position: String,
    pub max_visible: usize,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        NotifyConfig { enabled: true, timeout: 5.0, width: 360, position: "top_right".into(), max_visible: 5 }
    }
}

/// `wallpaper = { path = "~/wall.jpg", mode = "fill", color = "#1e1e2e" }`
/// (or just a path). The colour defaults to `background`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wallpaper {
    pub path: Option<String>,
    pub mode: crate::wallpaper::Mode,
    pub color: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct BarConfig {
    pub enabled: bool,
    pub top: bool,
    /// Separate rounded islands rather than one strip.
    pub floating: bool,
    pub height: u16, // 0 = derived from font
    pub padding: i32,
    pub left: Vec<String>,
    pub center: Vec<String>,
    pub right: Vec<String>,
    pub hide_empty_workspaces: bool,
    pub separator: String,
    /// 1-based monitor whose bar shows the `tray` widget.
    pub tray_monitor: u16,
    /// Icon size in pixels; 0 = bar height - 4.
    pub tray_icon_size: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Numbered workspaces with tiling layouts.
    Classic,
    /// One unbounded 2D world, a camera, and non-overlapping windows.
    Tectonic,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Classic => "classic",
            Mode::Tectonic => "tectonic",
        }
    }
}

#[derive(Clone, Debug)]
pub struct TectonicConfig {
    /// Empty space kept between windows.
    pub gap: i32,
    /// Solver passes per settle.
    pub iterations: usize,
    /// Camera pan and plate slide duration; 0 disables animation.
    pub animation_ms: u64,
    /// Directional pans move this fraction of the screen.
    pub pan_step: f64,
    /// Only windows within this distance of the moved one get pushed (0 = no limit).
    pub push_radius: i32,
    /// Size given to new windows that ask for something tiny.
    pub min_width: i32,
    pub min_height: i32,
    /// New windows: false = nearest free spot (nothing moves, the camera
    /// follows if it's off-screen); true = centre of the view, pushing neighbours.
    pub spawn_push: bool,
}

#[derive(Clone, Debug)]
pub struct ZoomConfig {
    /// Show window contents (XComposite) instead of wireframes.
    pub thumbnails: bool,
    /// How far the mouse wheel zooms out (the "fit everything" view may go further).
    pub min_scale: f64,
    /// Zoom factor per wheel notch / key press.
    pub step: f64,
    pub animation_ms: u64,
    /// How often thumbnails are refreshed while the view is open.
    pub refresh_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// No compositor: the X server paints the screen (the default).
    None,
    /// OpenGL through GLX (`src/compositor.rs`).
    Gl,
}

#[derive(Clone, Debug)]
pub struct CompositorConfig {
    pub backend: Backend,
    pub vsync: bool,
    /// Rounded window corners, pixels (0: square).
    pub corner_radius: u16,
    pub shadows: bool,
    /// Stop compositing while a fullscreen window covers the whole screen.
    pub unredirect_fullscreen: bool,
}

#[derive(Clone, Debug)]
pub struct ScreenshotConfig {
    /// Where screenshots are saved (default: $XDG_PICTURES_DIR/Screenshots).
    pub dir: Option<String>,
    /// Save to a file by default.
    pub save: bool,
    /// Copy to the clipboard by default.
    pub clipboard: bool,
}

/// `idle = { lock_after = secs, dpms_after = secs, locker = "cmd" }` (issue #10).
/// Applied by `de.power._apply_idle` (lua/settings.lua); 0 = never.
#[derive(Clone, Debug, Default)]
pub struct IdleConfig {
    pub lock_after: u32,
    pub dpms_after: u32,
    /// None: the first installed locker (see `de.power.locker()`).
    pub locker: Option<String>,
}

/// What `_NET_ACTIVE_WINDOW` requests from applications do (issue #13).
/// Requests from pagers and tools (`wmctrl`, `xdotool`) are always honoured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusStealing {
    Allow,
    /// Mark the window urgent instead of switching to it.
    Urgent,
    Deny,
}

impl FocusStealing {
    pub fn name(self) -> &'static str {
        match self {
            FocusStealing::Allow => "allow",
            FocusStealing::Urgent => "urgent",
            FocusStealing::Deny => "deny",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    pub tectonic: TectonicConfig,
    pub zoom: ZoomConfig,
    pub screenshot: ScreenshotConfig,
    pub compositor: CompositorConfig,
    pub idle: IdleConfig,
    pub telemetry: bool,
    pub notifications: NotifyConfig,
    pub telemetry_file: Option<String>,
    pub modkey: u16,
    pub border_width: u16,
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub smart_borders: bool,
    pub smart_gaps: bool,
    pub focus_follows_mouse: bool,
    pub click_to_focus: bool,
    pub focus_stealing: FocusStealing,
    /// Windows that open fullscreen by themselves (see fullscreen.rs).
    pub fullscreen_on_open: crate::fullscreen::OnOpen,
    pub master_ratio: f32,
    pub master_count: usize,
    pub default_layout: String,
    pub workspaces: Vec<String>,
    pub fonts: Vec<String>,
    pub font_size: f32,
    pub background: Option<u32>,
    pub wallpaper: Wallpaper,
    /// How much of a surface's own colour covers the glass, 0..=1 (1: no glass).
    pub glass: f32,
    /// Monitor rules applied at startup and on hotplug (`outputs = {...}`).
    pub outputs: Vec<crate::outputs::Rule>,
    pub colors: Colors,
    pub bar: BarConfig,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            mode: Mode::Classic,
            tectonic: TectonicConfig {
                gap: 16,
                iterations: 16,
                animation_ms: 120,
                pan_step: 0.45,
                push_radius: 0,
                min_width: 320,
                min_height: 200,
                spawn_push: false,
            },
            zoom: ZoomConfig { thumbnails: true, min_scale: 0.05, step: 1.25, animation_ms: 150, refresh_ms: 1000 },
            screenshot: ScreenshotConfig { dir: None, save: true, clipboard: true },
            compositor: CompositorConfig {
                backend: Backend::None,
                vsync: true,
                corner_radius: 12,
                shadows: true,
                unredirect_fullscreen: true,
            },
            idle: IdleConfig::default(),
            telemetry: false,
            notifications: NotifyConfig::default(),
            telemetry_file: None,
            modkey: keys::MOD4,
            border_width: 2,
            gap_inner: 6,
            gap_outer: 6,
            smart_borders: true,
            smart_gaps: false,
            focus_follows_mouse: true,
            click_to_focus: true,
            focus_stealing: FocusStealing::Urgent,
            fullscreen_on_open: crate::fullscreen::OnOpen::Games,
            master_ratio: 0.55,
            master_count: 1,
            default_layout: "tile".into(),
            workspaces: (1..=9).map(|i| i.to_string()).collect(),
            fonts: vec!["sans".into()],
            font_size: 14.0,
            background: Some(0x1e1e2e),
            wallpaper: Wallpaper::default(),
            glass: 0.62,
            outputs: vec![],
            colors: Colors {
                border_normal: 0x45475a,
                border_focus: 0x89b4fa,
                border_urgent: 0xf38ba8,
                bar_bg: 0x181825,
                bar_fg: 0xcdd6f4,
                accent_bg: 0x89b4fa,
                accent_fg: 0x11111b,
                dim_fg: 0x6c7086,
                urgent_bg: 0xf38ba8,
                urgent_fg: 0x11111b,
                menu_bg: 0x181825,
                menu_fg: 0xcdd6f4,
                menu_sel_bg: 0x89b4fa,
                menu_sel_fg: 0x11111b,
            },
            bar: BarConfig {
                enabled: true,
                top: true,
                floating: true,
                height: 0,
                padding: 9,
                left: vec!["workspaces".into(), "layout".into()],
                center: vec!["title".into()],
                right: vec!["status".into()],
                hide_empty_workspaces: false,
                separator: String::new(),
                tray_monitor: 1,
                tray_icon_size: 0,
            },
        }
    }
}

pub fn parse_color(s: &str) -> Result<u32, String> {
    let hex = s.strip_prefix('#').unwrap_or(s);
    let v = u32::from_str_radix(hex, 16).map_err(|_| format!("invalid color '{s}'"))?;
    match hex.len() {
        6 => Ok(v),
        3 => {
            let (r, g, b) = ((v >> 8) & 0xf, (v >> 4) & 0xf, v & 0xf);
            Ok((r * 0x11) << 16 | (g * 0x11) << 8 | (b * 0x11))
        }
        _ => Err(format!("invalid color '{s}' (expected #rrggbb)")),
    }
}

fn color(v: Value) -> mlua::Result<u32> {
    match v {
        Value::String(s) => parse_color(&s.to_str()?).map_err(mlua::Error::runtime),
        Value::Integer(i) => Ok(i as u32),
        other => Err(mlua::Error::runtime(format!("expected color string, got {}", other.type_name()))),
    }
}

fn string_list(v: Value) -> mlua::Result<Vec<String>> {
    match v {
        Value::String(s) => Ok(vec![s.to_str()?.to_string()]),
        Value::Table(t) => t.sequence_values::<String>().collect(),
        Value::Integer(n) => Ok((1..=n).map(|i| i.to_string()).collect()),
        other => Err(mlua::Error::runtime(format!("expected list of strings, got {}", other.type_name()))),
    }
}

/// Which parts of the running WM need refreshing after a config change.
#[derive(Default)]
pub struct Changes {
    pub idle: bool,
    pub outputs: bool,
    pub font: bool,
    pub workspaces: bool,
    pub regrab: bool,
    pub mode: bool,
}

impl Config {
    pub fn apply(&mut self, t: &Table) -> mlua::Result<Changes> {
        let mut ch = Changes::default();
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("config.{k}: {e}"));
            match k.as_str() {
                "mode" => {
                    let m = match string(v).map_err(err)?.as_str() {
                        "classic" => Mode::Classic,
                        "tectonic" => Mode::Tectonic,
                        o => return Err(mlua::Error::runtime(format!("config.mode: '{o}' (classic|tectonic)"))),
                    };
                    ch.mode |= m != self.mode;
                    self.mode = m;
                }
                "tectonic" => self.apply_tectonic(&table(v).map_err(err)?)?,
                "zoom" => self.apply_zoom(&table(v).map_err(err)?)?,
                "screenshot" => self.apply_screenshot(&table(v).map_err(err)?)?,
                "compositor" => self.apply_compositor(&table(v).map_err(err)?)?,
                "log" => apply_log(&table(v).map_err(err)?)?,
                "lua_timeout" => crate::watchdog::set_limit(num(v).map_err(err)?),
                "notifications" => {
                    let t = table(v).map_err(err)?;
                    let n = &mut self.notifications;
                    for pair in t.pairs::<String, Value>() {
                        let (k, v) = pair?;
                        let err = |e: mlua::Error| mlua::Error::runtime(format!("notifications.{k}: {e}"));
                        match k.as_str() {
                            "enabled" => n.enabled = boolean(v).map_err(err)?,
                            "timeout" => n.timeout = num(v).map_err(err)?,
                            "width" => n.width = num(v).map_err(err)? as i32,
                            "max_visible" => n.max_visible = num(v).map_err(err)? as usize,
                            "position" => {
                                let p = string(v).map_err(err)?;
                                if !["top_right", "top_left", "bottom_right", "bottom_left"].contains(&p.as_str()) {
                                    return Err(err(mlua::Error::runtime(format!(
                                        "'{p}' (top_right|top_left|bottom_right|bottom_left)"
                                    ))));
                                }
                                n.position = p;
                            }
                            _ => return Err(mlua::Error::runtime(format!("unknown notifications option '{k}'"))),
                        }
                    }
                }
                "telemetry" => self.telemetry = boolean(v).map_err(err)?,
                "telemetry_file" => self.telemetry_file = Some(string(v).map_err(err)?),
                "modkey" => {
                    let s = string(v).map_err(err)?;
                    self.modkey = keys::parse_modkey(&s).map_err(mlua::Error::runtime)?;
                    ch.regrab = true;
                }
                "border_width" => self.border_width = num(v).map_err(err)? as u16,
                "gap" | "gaps" => {
                    let g = num(v).map_err(err)? as i32;
                    self.gap_inner = g;
                    self.gap_outer = g;
                }
                "gap_inner" => self.gap_inner = num(v).map_err(err)? as i32,
                "gap_outer" => self.gap_outer = num(v).map_err(err)? as i32,
                "smart_borders" => self.smart_borders = boolean(v).map_err(err)?,
                "smart_gaps" => self.smart_gaps = boolean(v).map_err(err)?,
                "focus_follows_mouse" => self.focus_follows_mouse = boolean(v).map_err(err)?,
                "click_to_focus" => self.click_to_focus = boolean(v).map_err(err)?,
                "focus_stealing" => {
                    self.focus_stealing = match string(v).map_err(err)?.as_str() {
                        "allow" => FocusStealing::Allow,
                        "urgent" => FocusStealing::Urgent,
                        "deny" => FocusStealing::Deny,
                        o => {
                            return Err(mlua::Error::runtime(format!(
                                "config.focus_stealing: '{o}' (allow|urgent|deny)"
                            )));
                        }
                    }
                }
                "fullscreen_on_open" => {
                    let s = string(v).map_err(err)?;
                    self.fullscreen_on_open = crate::fullscreen::OnOpen::parse(&s).ok_or_else(|| {
                        mlua::Error::runtime(format!("config.fullscreen_on_open: '{s}' (allow|games|deny)"))
                    })?;
                }
                "master_ratio" => self.master_ratio = num(v).map_err(err)? as f32,
                "master_count" => self.master_count = num(v).map_err(err)? as usize,
                "default_layout" | "layout" => self.default_layout = string(v).map_err(err)?,
                "workspaces" => {
                    let w = string_list(v).map_err(err)?;
                    if w.is_empty() {
                        return Err(mlua::Error::runtime("config.workspaces: need at least one"));
                    }
                    self.workspaces = w;
                    ch.workspaces = true;
                }
                "font" | "fonts" => {
                    self.fonts = string_list(v).map_err(err)?;
                    ch.font = true;
                }
                "font_size" => {
                    self.font_size = num(v).map_err(err)? as f32;
                    ch.font = true;
                }
                "background" => {
                    self.background = match v {
                        Value::Nil | Value::Boolean(false) => {
                            // leave the root window alone: also drops the default wallpaper
                            if !t.contains_key("wallpaper")? {
                                self.wallpaper = Wallpaper::default();
                            }
                            None
                        }
                        v => Some(color(v).map_err(err)?),
                    }
                }
                "glass" => {
                    self.glass = match v {
                        Value::Boolean(false) => 1.0,
                        Value::Boolean(true) => 0.62,
                        v => num(v).map_err(err)?.clamp(0.0, 1.0) as f32,
                    }
                }
                "wallpaper" => self.wallpaper = parse_wallpaper(v, &self.wallpaper).map_err(err)?,
                "idle" => {
                    self.apply_idle(&table(v).map_err(err)?)?;
                    ch.idle = true;
                }
                "outputs" => {
                    self.outputs = parse_output_rules(&table(v).map_err(err)?)?;
                    ch.outputs = true;
                }
                "colors" => self.apply_colors(&table(v).map_err(err)?)?,
                "bar" => self.apply_bar(&table(v).map_err(err)?)?,
                _ => return Err(mlua::Error::runtime(format!("unknown config option '{k}'"))),
            }
        }
        Ok(ch)
    }

    fn apply_colors(&mut self, t: &Table) -> mlua::Result<()> {
        let c = &mut self.colors;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let slot = match k.as_str() {
                "border_normal" => &mut c.border_normal,
                "border_focus" => &mut c.border_focus,
                "border_urgent" => &mut c.border_urgent,
                "bar_bg" => &mut c.bar_bg,
                "bar_fg" => &mut c.bar_fg,
                "accent_bg" => &mut c.accent_bg,
                "accent_fg" => &mut c.accent_fg,
                "dim_fg" => &mut c.dim_fg,
                "urgent_bg" => &mut c.urgent_bg,
                "urgent_fg" => &mut c.urgent_fg,
                "menu_bg" => &mut c.menu_bg,
                "menu_fg" => &mut c.menu_fg,
                "menu_sel_bg" => &mut c.menu_sel_bg,
                "menu_sel_fg" => &mut c.menu_sel_fg,
                _ => return Err(mlua::Error::runtime(format!("unknown color '{k}'"))),
            };
            *slot = color(v).map_err(|e| mlua::Error::runtime(format!("colors.{k}: {e}")))?;
        }
        Ok(())
    }

    fn apply_tectonic(&mut self, t: &Table) -> mlua::Result<()> {
        let c = &mut self.tectonic;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("tectonic.{k}: {e}"));
            if k == "spawn" {
                c.spawn_push = match string(v).map_err(err)?.as_str() {
                    "free" => false,
                    "push" => true,
                    o => return Err(mlua::Error::runtime(format!("tectonic.spawn: '{o}' (free|push)"))),
                };
                continue;
            }
            let n = num(v).map_err(err)?;
            match k.as_str() {
                "gap" => c.gap = n.max(0.0) as i32,
                "iterations" => c.iterations = n.clamp(1.0, 256.0) as usize,
                "animation_ms" => c.animation_ms = n.clamp(0.0, 2000.0) as u64,
                "pan_step" => c.pan_step = n.clamp(0.05, 1.0),
                "push_radius" => c.push_radius = n.max(0.0) as i32,
                "min_width" => c.min_width = n.max(1.0) as i32,
                "min_height" => c.min_height = n.max(1.0) as i32,
                _ => return Err(mlua::Error::runtime(format!("unknown tectonic option '{k}'"))),
            }
        }
        Ok(())
    }

    fn apply_compositor(&mut self, t: &Table) -> mlua::Result<()> {
        let c = &mut self.compositor;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("compositor.{k}: {e}"));
            match k.as_str() {
                "backend" => {
                    c.backend = match v {
                        Value::String(s) if s.to_str()?.as_ref() as &str == "gl" => Backend::Gl,
                        Value::String(s) if s.to_str()?.as_ref() as &str == "none" => Backend::None,
                        Value::Boolean(false) | Value::Nil => Backend::None,
                        _ => return Err(err(mlua::Error::runtime("expected \"gl\" or \"none\""))),
                    }
                }
                "vsync" => c.vsync = boolean(v).map_err(err)?,
                "corner_radius" => c.corner_radius = num(v).map_err(err)?.clamp(0.0, 64.0) as u16,
                "shadows" => c.shadows = boolean(v).map_err(err)?,
                "unredirect_fullscreen" => c.unredirect_fullscreen = boolean(v).map_err(err)?,
                _ => return Err(mlua::Error::runtime(format!("unknown compositor option '{k}'"))),
            }
        }
        Ok(())
    }

    fn apply_idle(&mut self, t: &Table) -> mlua::Result<()> {
        let c = &mut self.idle;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("idle.{k}: {e}"));
            match k.as_str() {
                "lock_after" => c.lock_after = num(v).map_err(err)?.max(0.0) as u32,
                "dpms_after" => c.dpms_after = num(v).map_err(err)?.max(0.0) as u32,
                "locker" => {
                    c.locker = match v {
                        Value::Nil | Value::Boolean(false) => None,
                        v => Some(string(v).map_err(err)?).filter(|s| !s.trim().is_empty()),
                    }
                }
                _ => return Err(mlua::Error::runtime(format!("unknown idle option '{k}'"))),
            }
        }
        Ok(())
    }

    fn apply_screenshot(&mut self, t: &Table) -> mlua::Result<()> {
        let s = &mut self.screenshot;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("screenshot.{k}: {e}"));
            match k.as_str() {
                "dir" => {
                    s.dir = match v {
                        Value::Nil => None,
                        Value::Boolean(false) => None,
                        Value::String(d) if d.to_str()?.is_empty() => None,
                        Value::String(d) => Some(d.to_str()?.to_string()),
                        _ => return Err(err(mlua::Error::runtime("expected a path"))),
                    }
                }
                "save" => s.save = boolean(v).map_err(err)?,
                "clipboard" => s.clipboard = boolean(v).map_err(err)?,
                _ => return Err(mlua::Error::runtime(format!("unknown screenshot option '{k}'"))),
            }
        }
        Ok(())
    }

    fn apply_zoom(&mut self, t: &Table) -> mlua::Result<()> {
        let z = &mut self.zoom;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("zoom.{k}: {e}"));
            match k.as_str() {
                "thumbnails" => z.thumbnails = boolean(v).map_err(err)?,
                "min_scale" => z.min_scale = num(v).map_err(err)?.clamp(0.005, 0.9),
                "step" => z.step = num(v).map_err(err)?.clamp(1.01, 4.0),
                "animation_ms" => z.animation_ms = num(v).map_err(err)?.clamp(0.0, 2000.0) as u64,
                "refresh_ms" => z.refresh_ms = num(v).map_err(err)?.clamp(100.0, 60000.0) as u64,
                _ => return Err(mlua::Error::runtime(format!("unknown zoom option '{k}'"))),
            }
        }
        Ok(())
    }

    /// The current values in the same shape `apply` accepts (`de.get_config()`).
    pub fn to_lua(&self, lua: &mlua::Lua) -> mlua::Result<Table> {
        let hex = |c: u32| format!("#{:06x}", c & 0xff_ffff);
        let t = lua.create_table()?;
        t.set("mode", self.mode.name())?;
        let tc = &self.tectonic;
        let tec = lua.create_table()?;
        tec.set("gap", tc.gap)?;
        tec.set("iterations", tc.iterations)?;
        tec.set("animation_ms", tc.animation_ms)?;
        tec.set("pan_step", tc.pan_step)?;
        tec.set("push_radius", tc.push_radius)?;
        tec.set("min_width", tc.min_width)?;
        tec.set("min_height", tc.min_height)?;
        tec.set("spawn", if tc.spawn_push { "push" } else { "free" })?;
        t.set("tectonic", tec)?;
        let z = lua.create_table()?;
        z.set("thumbnails", self.zoom.thumbnails)?;
        z.set("min_scale", self.zoom.min_scale)?;
        z.set("step", self.zoom.step)?;
        z.set("animation_ms", self.zoom.animation_ms)?;
        z.set("refresh_ms", self.zoom.refresh_ms)?;
        t.set("zoom", z)?;
        let s = lua.create_table()?;
        s.set("dir", self.screenshot.dir.clone())?;
        s.set("save", self.screenshot.save)?;
        s.set("clipboard", self.screenshot.clipboard)?;
        t.set("screenshot", s)?;
        let c = lua.create_table()?;
        c.set("backend", if self.compositor.backend == Backend::Gl { "gl" } else { "none" })?;
        c.set("vsync", self.compositor.vsync)?;
        c.set("corner_radius", self.compositor.corner_radius)?;
        c.set("shadows", self.compositor.shadows)?;
        c.set("unredirect_fullscreen", self.compositor.unredirect_fullscreen)?;
        t.set("compositor", c)?;
        let i = lua.create_table()?;
        i.set("lock_after", self.idle.lock_after)?;
        i.set("dpms_after", self.idle.dpms_after)?;
        i.set("locker", self.idle.locker.clone())?;
        t.set("idle", i)?;
        t.set("lua_timeout", crate::watchdog::limit())?;
        let n = lua.create_table()?;
        n.set("enabled", self.notifications.enabled)?;
        n.set("timeout", self.notifications.timeout)?;
        n.set("width", self.notifications.width)?;
        n.set("position", self.notifications.position.clone())?;
        n.set("max_visible", self.notifications.max_visible)?;
        t.set("notifications", n)?;
        t.set("telemetry", self.telemetry)?;
        t.set("border_width", self.border_width)?;
        t.set("gap_inner", self.gap_inner)?;
        t.set("gap_outer", self.gap_outer)?;
        t.set("smart_borders", self.smart_borders)?;
        t.set("smart_gaps", self.smart_gaps)?;
        t.set("focus_follows_mouse", self.focus_follows_mouse)?;
        t.set("click_to_focus", self.click_to_focus)?;
        t.set("focus_stealing", self.focus_stealing.name())?;
        t.set("fullscreen_on_open", self.fullscreen_on_open.name())?;
        t.set("master_ratio", self.master_ratio)?;
        t.set("master_count", self.master_count)?;
        t.set("default_layout", self.default_layout.clone())?;
        t.set("workspaces", self.workspaces.clone())?;
        t.set("font", self.fonts.clone())?;
        t.set("font_size", self.font_size)?;
        match self.background {
            Some(c) => t.set("background", hex(c))?,
            None => t.set("background", false)?,
        }
        let wp = lua.create_table()?;
        if let Some(p) = &self.wallpaper.path {
            wp.set("path", p.clone())?;
        }
        wp.set("mode", self.wallpaper.mode.name())?;
        if let Some(c) = self.wallpaper.color {
            wp.set("color", hex(c))?;
        }
        t.set("wallpaper", wp)?;
        t.set("glass", (self.glass as f64 * 100.0).round() / 100.0)?;
        let c = &self.colors;
        let col = lua.create_table()?;
        for (k, v) in [
            ("border_normal", c.border_normal),
            ("border_focus", c.border_focus),
            ("border_urgent", c.border_urgent),
            ("bar_bg", c.bar_bg),
            ("bar_fg", c.bar_fg),
            ("accent_bg", c.accent_bg),
            ("accent_fg", c.accent_fg),
            ("dim_fg", c.dim_fg),
            ("urgent_bg", c.urgent_bg),
            ("urgent_fg", c.urgent_fg),
            ("menu_bg", c.menu_bg),
            ("menu_fg", c.menu_fg),
            ("menu_sel_bg", c.menu_sel_bg),
            ("menu_sel_fg", c.menu_sel_fg),
        ] {
            col.set(k, hex(v))?;
        }
        t.set("colors", col)?;
        let b = &self.bar;
        let bar = lua.create_table()?;
        bar.set("enabled", b.enabled)?;
        bar.set("position", if b.top { "top" } else { "bottom" })?;
        bar.set("style", if b.floating { "floating" } else { "full" })?;
        bar.set("height", b.height)?;
        bar.set("padding", b.padding)?;
        bar.set("left", b.left.clone())?;
        bar.set("center", b.center.clone())?;
        bar.set("right", b.right.clone())?;
        bar.set("hide_empty_workspaces", b.hide_empty_workspaces)?;
        bar.set("separator", b.separator.clone())?;
        bar.set("tray_monitor", b.tray_monitor)?;
        bar.set("tray_icon_size", b.tray_icon_size)?;
        t.set("bar", bar)?;
        Ok(t)
    }

    fn apply_bar(&mut self, t: &Table) -> mlua::Result<()> {
        let b = &mut self.bar;
        for pair in t.pairs::<String, Value>() {
            let (k, v) = pair?;
            let err = |e: mlua::Error| mlua::Error::runtime(format!("bar.{k}: {e}"));
            match k.as_str() {
                "enabled" => b.enabled = boolean(v).map_err(err)?,
                "position" => {
                    b.top = match string(v).map_err(err)?.as_str() {
                        "top" => true,
                        "bottom" => false,
                        o => return Err(mlua::Error::runtime(format!("bar.position: '{o}' (top|bottom)"))),
                    }
                }
                "style" => {
                    b.floating = match string(v).map_err(err)?.as_str() {
                        "floating" => true,
                        "full" => false,
                        o => return Err(mlua::Error::runtime(format!("bar.style: '{o}' (floating|full)"))),
                    }
                }
                "height" => b.height = num(v).map_err(err)? as u16,
                "padding" => b.padding = num(v).map_err(err)? as i32,
                "left" => b.left = string_list(v).map_err(err)?,
                "center" => b.center = string_list(v).map_err(err)?,
                "right" => b.right = string_list(v).map_err(err)?,
                "hide_empty_workspaces" => b.hide_empty_workspaces = boolean(v).map_err(err)?,
                "separator" => b.separator = string(v).map_err(err)?,
                "tray_monitor" => b.tray_monitor = (num(v).map_err(err)? as u16).max(1),
                "tray_icon_size" => b.tray_icon_size = num(v).map_err(err)? as u16,
                _ => return Err(mlua::Error::runtime(format!("unknown bar option '{k}'"))),
            }
        }
        Ok(())
    }
}

fn wallpaper_path(p: String) -> mlua::Result<Option<String>> {
    if let Some(Err(e)) = crate::scenery::preset(&p) {
        return Err(mlua::Error::runtime(e));
    }
    Ok(Some(p).filter(|p| !p.is_empty()))
}

/// `wallpaper = "~/wall.png"`, `wallpaper = { path, mode, color }`, or
/// `false`/`nil` for none. A path or a table updates only the fields it gives,
/// keeping the rest of the current wallpaper (path, mode, colour).
fn parse_wallpaper(v: Value, current: &Wallpaper) -> mlua::Result<Wallpaper> {
    match v {
        Value::Nil | Value::Boolean(false) => Ok(Wallpaper::default()),
        Value::String(s) => Ok(Wallpaper { path: wallpaper_path(s.to_str()?.to_string())?, ..current.clone() }),
        Value::Table(t) => {
            let mut w = current.clone();
            for pair in t.pairs::<String, Value>() {
                let (k, v) = pair?;
                match k.as_str() {
                    "path" => w.path = wallpaper_path(string(v)?)?,
                    "mode" => w.mode = crate::wallpaper::Mode::parse(&string(v)?).map_err(mlua::Error::runtime)?,
                    "color" => w.color = Some(color(v)?),
                    _ => return Err(mlua::Error::runtime(format!("unknown wallpaper option '{k}'"))),
                }
            }
            Ok(w)
        }
        _ => Err(mlua::Error::runtime("expected a path or a table")),
    }
}

/// `outputs = { ["HDMI-1-0"] = { mode = "auto" | "2560x1440", rate = 240,
/// right_of = "eDP-1" (or left_of/above/below, or x and y), rotation = "left",
/// primary = true, enabled = false } }`
fn parse_output_rules(t: &Table) -> mlua::Result<Vec<crate::outputs::Rule>> {
    use crate::outputs::{Rule, Side};
    let mut rules = vec![];
    for pair in t.pairs::<String, Table>() {
        let (name, o) = pair.map_err(|e| mlua::Error::runtime(format!("outputs: expected [name] = {{...}}: {e}")))?;
        let e = |m: String| mlua::Error::runtime(format!("outputs[\"{name}\"]: {m}"));
        // reuse de.output.set's parser for the common fields
        let auto = o.get::<Option<String>>("mode")?.is_some_and(|m| m == "auto");
        let spec = o.clone();
        if auto {
            spec.set("mode", Value::Nil)?;
        }
        spec.set("name", name.clone())?;
        let mut place = None;
        for (k, side) in
            [("right_of", Side::RightOf), ("left_of", Side::LeftOf), ("above", Side::Above), ("below", Side::Below)]
        {
            if let Some(other) = o.get::<Option<String>>(k)? {
                if place.is_some() {
                    return Err(e("give only one of right_of, left_of, above, below".into()));
                }
                place = Some((side, other));
                spec.set(k, Value::Nil)?;
            }
        }
        for (k, _) in spec.pairs::<String, Value>().flatten() {
            if !["name", "mode", "w", "h", "rate", "x", "y", "rotation", "primary", "enabled"].contains(&k.as_str()) {
                return Err(e(format!("unknown option '{k}'")));
            }
        }
        let want = crate::lua_api::parse_want(&spec).map_err(|x| e(x.to_string()))?;
        rules.push(Rule { want, place });
    }
    rules.sort_by(|a, b| a.want.name.cmp(&b.want.name));
    Ok(rules)
}

fn num(v: Value) -> mlua::Result<f64> {
    match v {
        Value::Integer(i) => Ok(i as f64),
        Value::Number(n) => Ok(n),
        o => Err(mlua::Error::runtime(format!("expected number, got {}", o.type_name()))),
    }
}
fn boolean(v: Value) -> mlua::Result<bool> {
    match v {
        Value::Boolean(b) => Ok(b),
        o => Err(mlua::Error::runtime(format!("expected boolean, got {}", o.type_name()))),
    }
}
fn string(v: Value) -> mlua::Result<String> {
    match v {
        Value::String(s) => Ok(s.to_str()?.to_string()),
        o => Err(mlua::Error::runtime(format!("expected string, got {}", o.type_name()))),
    }
}
fn table(v: Value) -> mlua::Result<Table> {
    match v {
        Value::Table(t) => Ok(t),
        o => Err(mlua::Error::runtime(format!("expected table, got {}", o.type_name()))),
    }
}

/// `log = { level = "info", stderr = "warn", targets = { compositor = "debug" } }`
/// (issue #43). Applied to the global logger right away; `MLCDE_LOG` set at
/// startup is overridden only for the keys given here.
fn apply_log(t: &Table) -> mlua::Result<()> {
    use crate::log::{Level, set_level, set_stderr_level};
    let lvl = |k: &str, v: Value| -> mlua::Result<Level> {
        let s = string(v).map_err(|e| mlua::Error::runtime(format!("log.{k}: {e}")))?;
        Level::parse(&s).ok_or_else(|| {
            mlua::Error::runtime(format!("log.{k}: unknown level '{s}' (error, warn, info, debug, trace, off)"))
        })
    };
    for pair in t.pairs::<String, Value>() {
        let (k, v) = pair?;
        match k.as_str() {
            "level" => set_level(None, lvl(&k, v)?),
            "stderr" => set_stderr_level(lvl(&k, v)?),
            "targets" => {
                let Value::Table(tt) = v else { return Err(mlua::Error::runtime("log.targets: expected a table")) };
                for p in tt.pairs::<String, Value>() {
                    let (target, v) = p?;
                    set_level(Some(&target), lvl(&format!("targets.{target}"), v)?);
                }
            }
            _ => return Err(mlua::Error::runtime(format!("unknown log option '{k}'"))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn colors() {
        assert_eq!(super::parse_color("#ff8000"), Ok(0xff8000));
        assert_eq!(super::parse_color("#f80"), Ok(0xff8800));
        assert!(super::parse_color("#ff80").is_err());
    }
}
