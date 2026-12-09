//! Monitor configuration through RandR 1.2+ (what `xrandr --output ...` does):
//! enable/disable, mode and refresh rate, position, rotation, primary.
//!
//! `query` reads the server state, `plan` (pure, tested) turns the wanted
//! layout into CRTC changes, `apply` sends them inside a server grab.

use std::collections::HashMap;

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection as _;
use x11rb::protocol::randr::{self, ConnectionExt as _, Crtc, Mode, ModeFlag, Output, Rotation};
use x11rb::protocol::xproto::{ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

#[derive(Clone, Debug, PartialEq)]
pub struct ModeDesc {
    pub id: Mode,
    pub w: u32,
    pub h: u32,
    pub rate: f64,
}

#[derive(Clone, Debug)]
pub struct OutputState {
    pub id: Output,
    pub name: String,
    pub connected: bool,
    /// 0 when the output is off.
    pub crtc: Crtc,
    pub mode: Mode,
    pub x: i32,
    pub y: i32,
    pub rotation: u16,
    pub primary: bool,
    /// Supported modes, preferred ones first.
    pub modes: Vec<ModeDesc>,
    pub preferred: Option<Mode>,
    pub crtcs: Vec<Crtc>,
    pub mm_w: u32,
    pub mm_h: u32,
}

impl OutputState {
    pub fn enabled(&self) -> bool {
        self.crtc != 0 && self.mode != 0
    }
    pub fn mode_desc(&self) -> Option<&ModeDesc> {
        self.modes.iter().find(|m| m.id == self.mode)
    }
}

#[derive(Clone, Debug, Default)]
pub struct CrtcState {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub mode: Mode,
    pub rotation: u16,
    pub outputs: Vec<Output>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub outputs: Vec<OutputState>,
    pub crtcs: HashMap<Crtc, CrtcState>,
    pub config_ts: u32,
    pub screen: (u32, u32),
    /// min w, min h, max w, max h
    pub size_range: (u32, u32, u32, u32),
}

/// What the caller wants for one output; `None` keeps the current value.
#[derive(Clone, Debug, Default)]
pub struct Want {
    pub name: String,
    pub enabled: Option<bool>,
    pub size: Option<(u32, u32)>,
    pub rate: Option<f64>,
    pub pos: Option<(i32, i32)>,
    pub rotation: Option<u16>,
    pub primary: Option<bool>,
}

/// Where a configured output goes relative to another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    RightOf,
    LeftOf,
    Above,
    Below,
}

/// One entry of `de.config{ outputs = { [name] = {...} } }` (issue #9),
/// applied at startup and whenever that output is connected.
#[derive(Clone, Debug)]
pub struct Rule {
    pub want: Want,
    pub place: Option<(Side, String)>,
}

/// The output's size in screen pixels if `want` were applied.
fn planned_size(o: &OutputState, want: &Want) -> Option<(i32, i32)> {
    let (w, h) = want
        .size
        .or_else(|| o.mode_desc().map(|m| (m.w, m.h)))
        .or_else(|| o.preferred.and_then(|p| o.modes.iter().find(|m| m.id == p)).map(|m| (m.w, m.h)))
        .or_else(|| o.modes.first().map(|m| (m.w, m.h)))?;
    let rot = want.rotation.unwrap_or(if o.enabled() { o.rotation } else { 1 });
    let sideways = rot & (2 | 8) != 0; // left or right
    Some(if sideways { (h as i32, w as i32) } else { (w as i32, h as i32) })
}

/// Turns the rules for connected outputs into concrete wants, resolving
/// `right_of` & co. against the other output's current geometry. Rules for
/// outputs that aren't connected are skipped; `only` limits it to one output.
pub fn resolve_rules(snap: &Snapshot, rules: &[Rule], only: Option<&str>) -> Vec<Want> {
    let mut out = vec![];
    for r in rules {
        if only.is_some_and(|n| n != r.want.name) {
            continue;
        }
        let Some(o) = snap.outputs.iter().find(|o| o.name == r.want.name && o.connected) else { continue };
        let mut want = r.want.clone();
        if want.enabled.is_none() {
            want.enabled = Some(true);
        }
        if let Some((side, other)) = &r.place
            && want.enabled == Some(true)
            && let Some(ref_o) = snap.outputs.iter().find(|x| &x.name == other && x.enabled())
            && let (Some(me), Some(m)) = (planned_size(o, &want), ref_o.mode_desc())
        {
            let rs = (ref_o.rotation & (2 | 8) != 0).then_some((m.h as i32, m.w as i32)).unwrap_or((m.w as i32, m.h as i32));
            want.pos = Some(match side {
                Side::RightOf => (ref_o.x + rs.0, ref_o.y),
                Side::LeftOf => (ref_o.x - me.0, ref_o.y),
                Side::Below => (ref_o.x, ref_o.y + rs.1),
                Side::Above => (ref_o.x, ref_o.y - me.1),
            });
        }
        out.push(want);
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct CrtcSet {
    pub crtc: Crtc,
    pub x: i32,
    pub y: i32,
    pub mode: Mode,
    pub rotation: u16,
    pub output: Output,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub disable: Vec<Crtc>,
    pub screen: Option<(u32, u32)>,
    pub set: Vec<CrtcSet>,
    pub primary: Option<Output>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.disable.is_empty() && self.screen.is_none() && self.set.is_empty() && self.primary.is_none()
    }
}

pub const ROT_NAMES: [(&str, u16); 4] = [("normal", 1), ("left", 2), ("inverted", 4), ("right", 8)];

pub fn rotation_name(r: u16) -> &'static str {
    ROT_NAMES.iter().find(|n| n.1 == r & 0xf).map(|n| n.0).unwrap_or("normal")
}

pub fn rotation_from_name(s: &str) -> Option<u16> {
    ROT_NAMES.iter().find(|n| n.0 == s).map(|n| n.1)
}

fn rotated(w: u32, h: u32, rot: u16) -> (u32, u32) {
    if rot & 0b1010 != 0 { (h, w) } else { (w, h) }
}

fn mode_rate(m: &randr::ModeInfo) -> f64 {
    let mut v = m.vtotal as f64;
    if m.mode_flags.contains(ModeFlag::DOUBLE_SCAN) {
        v *= 2.0;
    }
    if m.mode_flags.contains(ModeFlag::INTERLACE) {
        v /= 2.0;
    }
    let t = m.htotal as f64 * v;
    if t > 0.0 { m.dot_clock as f64 / t } else { 0.0 }
}

pub fn query(conn: &RustConnection, root: Window) -> Result<Snapshot, String> {
    let e = |e: &dyn std::fmt::Display| format!("randr: {e}");
    let res = conn.randr_get_screen_resources_current(root).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?;
    let ts = res.config_timestamp;
    let modes: HashMap<Mode, ModeDesc> = res
        .modes
        .iter()
        .map(|m| (m.id, ModeDesc { id: m.id, w: m.width as u32, h: m.height as u32, rate: mode_rate(m) }))
        .collect();
    let primary = conn.randr_get_output_primary(root).ok().and_then(|c| c.reply().ok()).map(|r| r.output).unwrap_or(0);
    let mut crtcs = HashMap::new();
    for &c in &res.crtcs {
        let Ok(Ok(ci)) = conn.randr_get_crtc_info(c, ts).map(|c| c.reply()) else { continue };
        crtcs.insert(
            c,
            CrtcState {
                x: ci.x as i32,
                y: ci.y as i32,
                w: ci.width as u32,
                h: ci.height as u32,
                mode: ci.mode,
                rotation: u16::from(ci.rotation),
                outputs: ci.outputs,
            },
        );
    }
    let mut outputs = vec![];
    for &o in &res.outputs {
        let Ok(Ok(oi)) = conn.randr_get_output_info(o, ts).map(|c| c.reply()) else { continue };
        let crtc = crtcs.get(&oi.crtc);
        let mut list: Vec<ModeDesc> = oi.modes.iter().filter_map(|m| modes.get(m).cloned()).collect();
        let preferred = (oi.num_preferred > 0).then(|| oi.modes.first().copied()).flatten();
        // largest first, then fastest, but the preferred mode leads
        list.sort_by(|a, b| {
            (Some(b.id) == preferred)
                .cmp(&(Some(a.id) == preferred))
                .then((b.w * b.h).cmp(&(a.w * a.h)))
                .then(b.rate.total_cmp(&a.rate))
        });
        list.dedup_by(|a, b| a.w == b.w && a.h == b.h && (a.rate - b.rate).abs() < 0.05);
        outputs.push(OutputState {
            id: o,
            name: String::from_utf8_lossy(&oi.name).to_string(),
            connected: oi.connection == randr::Connection::CONNECTED,
            crtc: oi.crtc,
            mode: crtc.map(|c| c.mode).unwrap_or(0),
            x: crtc.map(|c| c.x).unwrap_or(0),
            y: crtc.map(|c| c.y).unwrap_or(0),
            rotation: crtc.map(|c| c.rotation).unwrap_or(1),
            primary: o == primary,
            modes: list,
            preferred,
            crtcs: oi.crtcs,
            mm_w: oi.mm_width,
            mm_h: oi.mm_height,
        });
    }
    let range = conn.randr_get_screen_size_range(root).ok().and_then(|c| c.reply().ok());
    let geo = conn.get_geometry(root).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?;
    Ok(Snapshot {
        outputs,
        crtcs,
        config_ts: ts,
        screen: (geo.width as u32, geo.height as u32),
        size_range: range
            .map(|r| (r.min_width as u32, r.min_height as u32, r.max_width as u32, r.max_height as u32))
            .unwrap_or((1, 1, 32768, 32768)),
    })
}

/// Picks the mode closest to the request: same size (else the current or
/// preferred size), then the refresh rate nearest to `rate` (else the
/// current rate for an unchanged size, else the fastest).
fn pick_mode(o: &OutputState, size: Option<(u32, u32)>, rate: Option<f64>) -> Result<Mode, String> {
    let cur = o.mode_desc();
    let size = size
        .or(cur.map(|m| (m.w, m.h)))
        .or_else(|| o.preferred.and_then(|p| o.modes.iter().find(|m| m.id == p)).map(|m| (m.w, m.h)))
        .or_else(|| o.modes.first().map(|m| (m.w, m.h)))
        .ok_or_else(|| format!("{}: no modes", o.name))?;
    let same: Vec<&ModeDesc> = o.modes.iter().filter(|m| (m.w, m.h) == size).collect();
    if same.is_empty() {
        return Err(format!("{}: no {}x{} mode", o.name, size.0, size.1));
    }
    let rate = rate.or_else(|| cur.filter(|c| (c.w, c.h) == size).map(|c| c.rate));
    let best = match rate {
        Some(r) => same.iter().min_by(|a, b| (a.rate - r).abs().total_cmp(&(b.rate - r).abs())),
        None => same.iter().max_by(|a, b| {
            (Some(a.id) == o.preferred).cmp(&(Some(b.id) == o.preferred)).then(a.rate.total_cmp(&b.rate))
        }),
    };
    Ok(best.unwrap().id)
}

/// Works out the CRTC changes that turn `snap` into the wanted layout.
/// Outputs not mentioned keep their current state.
pub fn plan(snap: &Snapshot, wants: &[Want]) -> Result<Plan, String> {
    for w in wants {
        if !snap.outputs.iter().any(|o| o.name == w.name) {
            return Err(format!("no output named '{}'", w.name));
        }
    }
    struct Fin {
        idx: usize,
        mode: Mode,
        x: i32,
        y: i32,
        rot: u16,
        crtc: Crtc,
    }
    let mut fin: Vec<Fin> = vec![];
    let mut primary: Option<Output> = snap.outputs.iter().find(|o| o.primary).map(|o| o.id);
    for (idx, o) in snap.outputs.iter().enumerate() {
        let w = wants.iter().find(|w| w.name == o.name);
        let enabled = w.and_then(|w| w.enabled).unwrap_or(o.enabled() || w.is_some_and(|w| w.size.is_some()));
        if let Some(p) = w.and_then(|w| w.primary) {
            if p {
                primary = Some(o.id);
            } else if primary == Some(o.id) {
                primary = None;
            }
        }
        if !enabled {
            continue;
        }
        if !o.connected && !o.enabled() {
            return Err(format!("{} is not connected", o.name));
        }
        let mode = if w.is_some_and(|w| w.size.is_some() || w.rate.is_some()) || !o.enabled() {
            pick_mode(o, w.and_then(|w| w.size), w.and_then(|w| w.rate))?
        } else {
            o.mode
        };
        let (x, y) = w.and_then(|w| w.pos).unwrap_or((o.x, o.y));
        let rot = w.and_then(|w| w.rotation).unwrap_or(o.rotation);
        fin.push(Fin { idx, mode, x, y, rot, crtc: if o.enabled() { o.crtc } else { 0 } });
    }
    if fin.is_empty() {
        return Err("refusing to turn off every monitor".into());
    }
    // CRTCs for outputs being turned on: one that's free in the final layout.
    for i in 0..fin.len() {
        if fin[i].crtc != 0 {
            continue;
        }
        let o = &snap.outputs[fin[i].idx];
        let used: Vec<Crtc> = fin.iter().map(|f| f.crtc).filter(|&c| c != 0).collect();
        let free_now = |c: &Crtc| snap.crtcs.get(c).is_none_or(|s| s.outputs.is_empty() && s.mode == 0);
        let pick = o
            .crtcs
            .iter()
            .find(|c| !used.contains(c) && free_now(c))
            .or_else(|| o.crtcs.iter().find(|c| !used.contains(c)))
            .copied()
            .ok_or_else(|| format!("{}: no free CRTC (too many monitors on for this GPU)", o.name))?;
        fin[i].crtc = pick;
    }
    // Normalize so the layout starts at (0, 0) and find the screen size.
    let size_of = |f: &Fin| {
        let m = snap.outputs[f.idx].modes.iter().find(|m| m.id == f.mode).map(|m| (m.w, m.h)).unwrap_or((0, 0));
        rotated(m.0, m.1, f.rot)
    };
    let min_x = fin.iter().map(|f| f.x).min().unwrap();
    let min_y = fin.iter().map(|f| f.y).min().unwrap();
    for f in &mut fin {
        f.x -= min_x;
        f.y -= min_y;
    }
    let sw = fin.iter().map(|f| f.x as u32 + size_of(f).0).max().unwrap();
    let sh = fin.iter().map(|f| f.y as u32 + size_of(f).1).max().unwrap();
    let (min_w, min_h, max_w, max_h) = snap.size_range;
    if sw > max_w || sh > max_h {
        return Err(format!("layout is {sw}x{sh}, the GPU allows at most {max_w}x{max_h}"));
    }
    let (sw, sh) = (sw.max(min_w), sh.max(min_h));

    let mut p = Plan::default();
    let wanted: Vec<CrtcSet> = fin
        .iter()
        .map(|f| CrtcSet {
            crtc: f.crtc,
            x: f.x,
            y: f.y,
            mode: f.mode,
            rotation: f.rot,
            output: snap.outputs[f.idx].id,
        })
        .collect();
    for (&c, s) in &snap.crtcs {
        if s.mode == 0 {
            continue;
        }
        match wanted.iter().find(|w| w.crtc == c) {
            None => p.disable.push(c),
            Some(w) => {
                let same = s.x == w.x
                    && s.y == w.y
                    && s.mode == w.mode
                    && s.rotation == w.rotation
                    && s.outputs == vec![w.output];
                // a CRTC that changes and doesn't fit the new screen must be off during the resize
                let fits = (s.x as u32 + s.w) <= sw && (s.y as u32 + s.h) <= sh;
                if !same && !fits {
                    p.disable.push(c);
                }
            }
        }
    }
    p.disable.sort_unstable();
    for w in wanted {
        let cur = snap.crtcs.get(&w.crtc);
        let same = cur.is_some_and(|s| {
            s.mode != 0
                && s.x == w.x
                && s.y == w.y
                && s.mode == w.mode
                && s.rotation == w.rotation
                && s.outputs == vec![w.output]
        });
        if !same || p.disable.contains(&w.crtc) {
            p.set.push(w);
        }
    }
    if (sw, sh) != snap.screen {
        p.screen = Some((sw, sh));
    }
    let cur_primary = snap.outputs.iter().find(|o| o.primary).map(|o| o.id);
    if primary != cur_primary {
        p.primary = Some(primary.unwrap_or(0));
    }
    Ok(p)
}

pub fn apply(conn: &RustConnection, root: Window, snap: &Snapshot, p: &Plan) -> Result<(), String> {
    if p.is_empty() {
        return Ok(());
    }
    let e = |e: &dyn std::fmt::Display| format!("randr: {e}");
    let _ = conn.grab_server();
    let result = (|| -> Result<(), String> {
        for &c in &p.disable {
            conn.randr_set_crtc_config(c, CURRENT_TIME, snap.config_ts, 0, 0, 0, Rotation::ROTATE0, &[])
                .map_err(|x| e(&x))?
                .reply()
                .map_err(|x| e(&x))?;
        }
        if let Some((w, h)) = p.screen {
            // keep ~96 dpi so apps that look at the physical size don't go odd
            let mm = |px: u32| (px as f64 * 25.4 / 96.0).round() as u32;
            conn.randr_set_screen_size(root, w as u16, h as u16, mm(w), mm(h))
                .map_err(|x| e(&x))?
                .check()
                .map_err(|x| e(&x))?;
        }
        for s in &p.set {
            let r = conn
                .randr_set_crtc_config(
                    s.crtc,
                    CURRENT_TIME,
                    snap.config_ts,
                    s.x as i16,
                    s.y as i16,
                    s.mode,
                    Rotation::from(s.rotation),
                    &[s.output],
                )
                .map_err(|x| e(&x))?
                .reply()
                .map_err(|x| e(&x))?;
            if r.status != randr::SetConfig::SUCCESS {
                return Err(format!("randr: setting CRTC {} failed ({:?})", s.crtc, r.status));
            }
        }
        if let Some(o) = p.primary {
            let _ = conn.randr_set_output_primary(root, o);
        }
        Ok(())
    })();
    let _ = conn.ungrab_server();
    let _ = conn.flush();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn md(id: Mode, w: u32, h: u32, rate: f64) -> ModeDesc {
        ModeDesc { id, w, h, rate }
    }

    /// A laptop panel on CRTC 10 and an external 240 Hz monitor that's plugged in but off.
    fn laptop_plus_external() -> Snapshot {
        let lap = OutputState {
            id: 100,
            name: "eDP-1".into(),
            connected: true,
            crtc: 10,
            mode: 1,
            x: 0,
            y: 0,
            rotation: 1,
            primary: true,
            modes: vec![md(1, 1920, 1080, 60.0), md(2, 1280, 720, 60.0)],
            preferred: Some(1),
            crtcs: vec![10, 11],
            mm_w: 340,
            mm_h: 190,
        };
        let ext = OutputState {
            id: 200,
            name: "DP-1".into(),
            connected: true,
            crtc: 0,
            mode: 0,
            x: 0,
            y: 0,
            rotation: 1,
            primary: false,
            modes: vec![md(3, 2560, 1440, 59.95), md(4, 2560, 1440, 239.97), md(5, 1920, 1080, 60.0)],
            preferred: Some(3),
            crtcs: vec![10, 11],
            mm_w: 600,
            mm_h: 340,
        };
        let mut crtcs = HashMap::new();
        crtcs.insert(10, CrtcState { x: 0, y: 0, w: 1920, h: 1080, mode: 1, rotation: 1, outputs: vec![100] });
        crtcs.insert(11, CrtcState::default());
        Snapshot {
            outputs: vec![lap, ext],
            crtcs,
            config_ts: 1,
            screen: (1920, 1080),
            size_range: (320, 200, 16384, 16384),
        }
    }

    #[test]
    fn rules_resolve_relative_placement() {
        let s = laptop_plus_external();
        let rule = |side| Rule {
            want: Want { name: "DP-1".into(), rate: Some(240.0), ..Default::default() },
            place: Some((side, "eDP-1".to_string())),
        };
        // mode "auto": the preferred size, 2560x1440
        let w = resolve_rules(&s, &[rule(Side::RightOf)], None);
        assert_eq!((w[0].enabled, w[0].pos), (Some(true), Some((1920, 0))));
        assert_eq!(resolve_rules(&s, &[rule(Side::LeftOf)], None)[0].pos, Some((-2560, 0)));
        assert_eq!(resolve_rules(&s, &[rule(Side::Below)], None)[0].pos, Some((0, 1080)));
        assert_eq!(resolve_rules(&s, &[rule(Side::Above)], None)[0].pos, Some((0, -1440)));
        let p = plan(&s, &resolve_rules(&s, &[rule(Side::LeftOf)], None)).unwrap();
        assert_eq!(p.screen, Some((1920 + 2560, 1440)), "normalized to 0,0: {p:?}");
        // only connected outputs, and `only` filters
        let gone = Rule { want: Want { name: "HDMI-1".into(), ..Default::default() }, place: None };
        assert!(resolve_rules(&s, &[gone], None).is_empty());
        assert!(resolve_rules(&s, &[rule(Side::RightOf)], Some("eDP-1")).is_empty());
    }

    #[test]
    fn nothing_to_do_is_empty() {
        let s = laptop_plus_external();
        assert!(plan(&s, &[]).unwrap().is_empty());
        let same = Want { name: "eDP-1".into(), enabled: Some(true), pos: Some((0, 0)), ..Default::default() };
        assert!(plan(&s, &[same]).unwrap().is_empty());
    }

    #[test]
    fn external_at_240hz_right_of_the_laptop() {
        let s = laptop_plus_external();
        let w = Want {
            name: "DP-1".into(),
            enabled: Some(true),
            size: Some((2560, 1440)),
            rate: Some(240.0),
            pos: Some((1920, 0)),
            ..Default::default()
        };
        let p = plan(&s, &[w]).unwrap();
        assert!(p.disable.is_empty(), "growing the screen needs nothing off: {p:?}");
        assert_eq!(p.screen, Some((1920 + 2560, 1440)));
        assert_eq!(p.set, vec![CrtcSet { crtc: 11, x: 1920, y: 0, mode: 4, rotation: 1, output: 200 }]);
        assert_eq!(p.primary, None);
    }

    #[test]
    fn layout_is_normalized_and_primary_moves() {
        let s = laptop_plus_external();
        let ext = Want {
            name: "DP-1".into(),
            enabled: Some(true),
            pos: Some((-2560, -200)),
            primary: Some(true),
            ..Default::default()
        };
        let p = plan(&s, &[ext]).unwrap();
        // DP-1 ends up at the origin with its preferred mode, the laptop shifts right/down
        assert!(p.set.contains(&CrtcSet { crtc: 11, x: 0, y: 0, mode: 3, rotation: 1, output: 200 }));
        assert!(p.set.contains(&CrtcSet { crtc: 10, x: 2560, y: 200, mode: 1, rotation: 1, output: 100 }));
        assert_eq!(p.screen, Some((2560 + 1920, 1440)));
        assert_eq!(p.primary, Some(200));
    }

    #[test]
    fn shrinking_turns_off_what_doesnt_fit_first() {
        let mut s = laptop_plus_external();
        // both on, side by side
        s.outputs[1].crtc = 11;
        s.outputs[1].mode = 3;
        s.outputs[1].x = 1920;
        s.crtcs.insert(11, CrtcState { x: 1920, y: 0, w: 2560, h: 1440, mode: 3, rotation: 1, outputs: vec![200] });
        s.screen = (4480, 1440);
        let off = Want { name: "DP-1".into(), enabled: Some(false), ..Default::default() };
        let p = plan(&s, &[off]).unwrap();
        assert_eq!(p.disable, vec![11]);
        assert_eq!(p.screen, Some((1920, 1080)));
        assert!(p.set.is_empty());
        // rotating the laptop to portrait while the screen shrinks
        let rot = Want { name: "eDP-1".into(), rotation: Some(2), ..Default::default() };
        let p = plan(&s, &[rot, Want { name: "DP-1".into(), enabled: Some(false), ..Default::default() }]).unwrap();
        assert_eq!(p.screen, Some((1080, 1920)));
        assert!(p.disable.contains(&10) && p.disable.contains(&11));
        assert_eq!(p.set, vec![CrtcSet { crtc: 10, x: 0, y: 0, mode: 1, rotation: 2, output: 100 }]);
    }

    #[test]
    fn errors() {
        let s = laptop_plus_external();
        assert!(plan(&s, &[Want { name: "HDMI-9".into(), ..Default::default() }]).is_err());
        assert!(plan(&s, &[Want { name: "eDP-1".into(), enabled: Some(false), ..Default::default() }]).is_err());
        let bad = Want { name: "DP-1".into(), enabled: Some(true), size: Some((800, 600)), ..Default::default() };
        assert!(plan(&s, &[bad]).unwrap_err().contains("800x600"));
    }

    #[test]
    fn mode_picking() {
        let s = laptop_plus_external();
        let ext = &s.outputs[1];
        assert_eq!(pick_mode(ext, None, None).unwrap(), 3, "off output: preferred mode");
        assert_eq!(pick_mode(ext, Some((2560, 1440)), Some(200.0)).unwrap(), 4);
        assert_eq!(pick_mode(ext, None, Some(240.0)).unwrap(), 4);
        assert_eq!(pick_mode(ext, Some((1920, 1080)), None).unwrap(), 5);
    }
}
