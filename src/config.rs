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

#[derive(Clone, Debug)]
pub struct BarConfig {
    pub enabled: bool,
    pub top: bool,
    pub height: u16, // 0 = derived from font
    pub padding: i32,
    pub left: Vec<String>,
    pub center: Vec<String>,
    pub right: Vec<String>,
    pub hide_empty_workspaces: bool,
    pub separator: String,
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
pub struct Config {
    pub mode: Mode,
    pub tectonic: TectonicConfig,
    pub telemetry: bool,
    pub telemetry_file: Option<String>,
    pub modkey: u16,
    pub border_width: u16,
    pub gap_inner: i32,
    pub gap_outer: i32,
    pub smart_borders: bool,
    pub smart_gaps: bool,
    pub focus_follows_mouse: bool,
    pub click_to_focus: bool,
    pub master_ratio: f32,
    pub master_count: usize,
    pub default_layout: String,
    pub workspaces: Vec<String>,
    pub fonts: Vec<String>,
    pub font_size: f32,
    pub background: Option<u32>,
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
            telemetry: false,
            telemetry_file: None,
            modkey: keys::MOD4,
            border_width: 2,
            gap_inner: 6,
            gap_outer: 6,
            smart_borders: true,
            smart_gaps: false,
            focus_follows_mouse: true,
            click_to_focus: true,
            master_ratio: 0.55,
            master_count: 1,
            default_layout: "tile".into(),
            workspaces: (1..=9).map(|i| i.to_string()).collect(),
            fonts: vec!["sans".into()],
            font_size: 14.0,
            background: Some(0x1e1e2e),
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
                height: 0,
                padding: 8,
                left: vec!["workspaces".into(), "layout".into()],
                center: vec!["title".into()],
                right: vec!["status".into()],
                hide_empty_workspaces: false,
                separator: String::new(),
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
                        Value::Nil | Value::Boolean(false) => None,
                        v => Some(color(v).map_err(err)?),
                    }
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
                "height" => b.height = num(v).map_err(err)? as u16,
                "padding" => b.padding = num(v).map_err(err)? as i32,
                "left" => b.left = string_list(v).map_err(err)?,
                "center" => b.center = string_list(v).map_err(err)?,
                "right" => b.right = string_list(v).map_err(err)?,
                "hide_empty_workspaces" => b.hide_empty_workspaces = boolean(v).map_err(err)?,
                "separator" => b.separator = string(v).map_err(err)?,
                _ => return Err(mlua::Error::runtime(format!("unknown bar option '{k}'"))),
            }
        }
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    #[test]
    fn colors() {
        assert_eq!(super::parse_color("#ff8000"), Ok(0xff8000));
        assert_eq!(super::parse_color("#f80"), Ok(0xff8800));
        assert!(super::parse_color("#ff80").is_err());
    }
}
