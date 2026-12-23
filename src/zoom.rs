//! Zoom-out view: the whole desktop at a glance, and a place to rearrange it.
//!
//! Real windows can't be scaled without a compositor, so the zoomed view is
//! a fullscreen overlay window (like the menu) that draws the world through
//! its own world↔screen transform ([`View`]). Windows show live-ish
//! thumbnails (see `thumbs.rs`) or, without XComposite, wireframes.
//!
//! - Tectonic mode: the overlay shows the world plane. At scale 1 it matches
//!   the real screen exactly, so zooming in to 1 lands the camera there.
//! - Classic mode: the "world" is a grid of workspace tiles, each the size of
//!   the monitor, with the windows at their tiled positions (an exposé).
//!
//! Moves and resizes made in the view go through the same commit + settle
//! path as Mod+drag (`Core::commit_world_edit`), so the solver, hooks and
//! telemetry behave exactly the same.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use crate::draw::{Canvas, mix};
use crate::glass::Pane;
use crate::keys;
use crate::layout::Rect;
use crate::thumbs::Thumb;
use crate::wm::{Arg, Core, DragKind};
use crate::world::anim::ease_out_cubic;
use crate::world::space::Bookmark;

// ----------------------------------------------------------------------
// The transform (pure, tested)

/// Maps world coordinates to overlay (canvas) pixels: `screen = (world - origin) * scale`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// World point shown at the canvas origin.
    pub origin: (f64, f64),
    /// Canvas pixels per world unit (1.0 = the normal, unzoomed view).
    pub scale: f64,
}

impl View {
    pub fn to_world(self, x: f64, y: f64) -> (f64, f64) {
        (self.origin.0 + x / self.scale, self.origin.1 + y / self.scale)
    }

    pub fn to_screen(self, wx: f64, wy: f64) -> (f64, f64) {
        ((wx - self.origin.0) * self.scale, (wy - self.origin.1) * self.scale)
    }

    /// A world rect on the canvas (at least 2×2 px so tiny windows stay visible).
    pub fn rect(&self, r: &Rect) -> Rect {
        let (x0, y0) = self.to_screen(r.x as f64, r.y as f64);
        let (x1, y1) = self.to_screen((r.x + r.w) as f64, (r.y + r.h) as f64);
        let (x0, y0) = (x0.round() as i32, y0.round() as i32);
        Rect::new(x0, y0, (x1.round() as i32 - x0).max(2), (y1.round() as i32 - y0).max(2))
    }

    /// The same view at another scale, keeping the world point under canvas
    /// pixel (`px`, `py`) where it is.
    pub fn zoom_around(&self, px: f64, py: f64, scale: f64) -> View {
        let (wx, wy) = self.to_world(px, py);
        View { origin: (wx - px / scale, wy - py / scale), scale }
    }

    /// Fits world rect `b` into canvas rect `area`, centred, no larger than `max_scale`.
    pub fn fit(b: Rect, area: Rect, max_scale: f64) -> View {
        let (bw, bh) = (b.w.max(1) as f64, b.h.max(1) as f64);
        let scale = (area.w.max(1) as f64 / bw).min(area.h.max(1) as f64 / bh).min(max_scale);
        let ox = b.x as f64 - (area.x as f64 + (area.w as f64 - bw * scale) / 2.0) / scale;
        let oy = b.y as f64 - (area.y as f64 + (area.h as f64 - bh * scale) / 2.0) / scale;
        View { origin: (ox, oy), scale }
    }

    /// In-between view for an animation from `a` (t = 0) to `b` (t = 1) on a
    /// `cw`×`ch` canvas. A zoom keeps its fixed point still (the spot under
    /// the pointer stays under it); the scale changes geometrically.
    pub fn lerp(a: &View, b: &View, t: f64, cw: f64, ch: f64) -> View {
        if t <= 0.0 {
            return *a;
        }
        if t >= 1.0 {
            return *b;
        }
        let s = (a.scale.ln() + (b.scale.ln() - a.scale.ln()) * t).exp();
        let k = 1.0 / a.scale - 1.0 / b.scale;
        if k.abs() > 1e-9 {
            // canvas point that maps to the same world point in both views
            let p = ((b.origin.0 - a.origin.0) / k, (b.origin.1 - a.origin.1) / k);
            if p.0.abs() < 4.0 * cw.max(1.0) && p.1.abs() < 4.0 * ch.max(1.0) {
                return a.zoom_around(p.0, p.1, s);
            }
        }
        let ca = a.to_world(cw / 2.0, ch / 2.0);
        let cb = b.to_world(cw / 2.0, ch / 2.0);
        let c = (ca.0 + (cb.0 - ca.0) * t, ca.1 + (cb.1 - ca.1) * t);
        View { origin: (c.0 - cw / 2.0 / s, c.1 - ch / 2.0 / s), scale: s }
    }
}

/// Grid cell of workspace `k` in the classic exposé: (column, row).
pub fn tile_cell(k: usize, n: usize) -> (usize, usize) {
    let cols = (n as f64).sqrt().ceil().max(1.0) as usize;
    (k % cols, k / cols)
}

/// Which edges of `r` the point is on (1 left, 2 right, 4 top, 8 bottom).
pub fn edges_at(r: &Rect, x: i32, y: i32, grip: i32) -> u8 {
    if r.w < 3 * grip || r.h < 3 * grip || !r.contains(x, y) {
        return 0;
    }
    let mut e = 0;
    if x < r.x + grip {
        e |= 1;
    } else if x >= r.x + r.w - grip {
        e |= 2;
    }
    if y < r.y + grip {
        e |= 4;
    } else if y >= r.y + r.h - grip {
        e |= 8;
    }
    e
}

/// `g` resized by dragging `edges` by (`dx`, `dy`) world units, keeping a minimum size.
pub fn resize_edges(g: Rect, edges: u8, dx: i32, dy: i32, min_w: i32, min_h: i32) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (g.x, g.y, g.x + g.w, g.y + g.h);
    if edges & 1 != 0 {
        x0 = (x0 + dx).min(x1 - min_w);
    }
    if edges & 2 != 0 {
        x1 = (x1 + dx).max(x0 + min_w);
    }
    if edges & 4 != 0 {
        y0 = (y0 + dy).min(y1 - min_h);
    }
    if edges & 8 != 0 {
        y1 = (y1 + dy).max(y0 + min_h);
    }
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

// ----------------------------------------------------------------------
// State

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Win(Window),
    District(u32),
    Tile(usize),
}

/// Where the camera ends up when the view closes.
#[derive(Clone, Copy, Debug)]
enum Landing {
    /// Whatever the view shows now (zoomed in to 1).
    Here,
    /// Back where it was when the view opened.
    Home,
    Focus(Window),
    District(u32),
    Tile(usize),
}

struct Anim {
    from: View,
    to: View,
    start: Instant,
    dur: Duration,
    close: Option<Landing>,
}

enum ZDrag {
    Pan { start: (i32, i32), origin: (f64, f64), moved: bool, hit: Option<Hit> },
    Move { start: (i32, i32), wins: Vec<(Window, Rect)>, moved: bool },
    Resize { start: (i32, i32), win: Window, geom: Rect, edges: u8 },
    Band { start: (i32, i32), cur: (i32, i32) },
    District { start: (i32, i32), n: u32, at: (i32, i32), moved: bool },
}

#[derive(Clone)]
enum Snapshot {
    World { rects: Vec<(Window, Rect)>, bookmarks: BTreeMap<u32, Bookmark> },
    Classic(Vec<(Window, usize, Rect, bool)>),
}

pub enum ZoomTo {
    /// This scale, zooming around this canvas point (default: the centre).
    Scale(f64, Option<(f64, f64)>),
    /// Everything in view.
    Fit,
}

pub struct ZoomView {
    pub win: Window,
    pub mon: usize,
    pub view: View,
    pub classic: bool,
    size: (i32, i32),
    home: View,
    anim: Option<Anim>,
    hits: Vec<(Rect, Hit)>,
    sel: Vec<Window>,
    cursor: Option<Window>,
    drag: Option<ZDrag>,
    /// Classic mode: where dragged windows are drawn while the drag lasts.
    ghost: HashMap<Window, Rect>,
    undo: Vec<Snapshot>,
    thumbs: HashMap<Window, Thumb>,
    redirected: bool,
    next_capture: Option<Instant>,
    captures: u32,
    last_click: Option<(Instant, i32, i32)>,
    /// The frosted desktop behind everything, kept as it is the same in every frame.
    back: Vec<u32>,
}

const GRIP: i32 = 6;
const UNDO_DEPTH: usize = 32;

fn moved_enough(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() > 3 || (a.1 - b.1).abs() > 3
}

impl Core {
    // ------------------------------------------------------------------
    // Geometry of the overlay's world

    fn header_h(&self) -> i32 {
        self.font.height + 34
    }

    /// Classic exposé: the tile of workspace `k` in virtual world units.
    fn tile_rect(&self, mi: usize, k: usize) -> Rect {
        let m = self.monitors[mi].rect;
        let gap = (m.w / 12).max(32);
        let (col, row) = tile_cell(k, self.workspaces.len());
        Rect::new(col as i32 * (m.w + gap), row as i32 * (m.h + gap), m.w, m.h)
    }

    /// Classic mode: a window's outer rect relative to its monitor, if known.
    fn classic_rel(&self, w: Window) -> Option<Rect> {
        let c = self.clients.get(&w)?;
        let b = 2 * c.border as i32;
        match self.ws_monitor(c.ws) {
            Some(m) => {
                let mr = self.monitors[m].rect;
                Some(if c.fullscreen {
                    Rect::new(0, 0, mr.w, mr.h)
                } else {
                    Rect::new(c.geom.x - mr.x, c.geom.y - mr.y, c.geom.w + b, c.geom.h + b)
                })
            }
            None => c.shown,
        }
    }

    /// Everything the view draws, in paint order: (window, world/virtual rect).
    fn zoom_items(&self) -> Vec<(Window, Rect)> {
        let Some(z) = self.zoom.as_ref() else { return vec![] };
        let dragged: Vec<Window> = match &z.drag {
            Some(ZDrag::Move { wins, .. }) => wins.iter().map(|w| w.0).collect(),
            Some(ZDrag::Resize { win, .. }) => vec![*win],
            _ => vec![],
        };
        let mut out: Vec<(Window, Rect, u8)> = vec![];
        if z.classic {
            for (k, ws) in self.workspaces.iter().enumerate() {
                let tile = self.tile_rect(z.mon, k);
                let unknown: Vec<Window> =
                    ws.clients.iter().copied().filter(|&w| self.classic_rel(w).is_none()).collect();
                let cols = (unknown.len() as f64).sqrt().ceil().max(1.0) as i32;
                let rows = (unknown.len() as i32 + cols - 1) / cols.max(1);
                for &w in &ws.clients {
                    let Some(c) = self.clients.get(&w) else { continue };
                    let rel = self.classic_rel(w).unwrap_or_else(|| {
                        let i = unknown.iter().position(|&u| u == w).unwrap_or(0) as i32;
                        let (cw, ch) = (tile.w / cols, tile.h / rows.max(1));
                        Rect::new((i % cols) * cw + 8, (i / cols) * ch + 8, cw - 16, ch - 16)
                    });
                    let r = Rect::new(tile.x + rel.x, tile.y + rel.y, rel.w, rel.h);
                    let r = z.ghost.get(&w).copied().unwrap_or(r);
                    let layer = if dragged.contains(&w) {
                        3
                    } else if c.fullscreen {
                        2
                    } else {
                        c.floating as u8
                    };
                    out.push((w, r, layer));
                }
            }
        } else {
            let now = Instant::now();
            for &w in self.workspaces.iter().flat_map(|w| w.clients.iter()) {
                let Some(c) = self.clients.get(&w) else { continue };
                if c.pinned || c.fullscreen || c.world.w <= 0 {
                    continue;
                }
                let mut r = c.world;
                if let Some(t) = c.slide.filter(|t| !t.done(now)) {
                    let (x, y) = t.at(now);
                    r.x = x.round() as i32;
                    r.y = y.round() as i32;
                }
                let layer = if dragged.contains(&w) { 3 } else { c.floating as u8 };
                out.push((w, r, layer));
            }
        }
        out.sort_by_key(|x| x.2);
        out.into_iter().map(|(w, r, _)| (w, r)).collect()
    }

    /// Bounds of everything worth showing.
    fn zoom_bounds(&self, mi: usize, classic: bool) -> Rect {
        let mut rects: Vec<Rect> = vec![];
        if classic {
            for k in 0..self.workspaces.len() {
                rects.push(self.tile_rect(mi, k));
            }
        } else {
            let (cx, cy) = self.world.camera.target_i();
            rects.extend(self.monitors.iter().map(|m| Rect::new(m.rect.x + cx, m.rect.y + cy, m.rect.w, m.rect.h)));
            rects
                .extend(self.clients.values().filter(|c| !c.pinned && !c.fullscreen && c.world.w > 0).map(|c| c.world));
        }
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for b in &rects {
            x0 = x0.min(b.x);
            y0 = y0.min(b.y);
            x1 = x1.max(b.x + b.w);
            y1 = y1.max(b.y + b.h);
        }
        if rects.is_empty() { Rect::new(0, 0, 1, 1) } else { Rect::new(x0, y0, x1 - x0, y1 - y0) }
    }

    fn fit_view(&self, mi: usize, classic: bool) -> View {
        let r = self.monitors[mi].rect;
        let m = 32;
        let hh = self.header_h();
        let area = Rect::new(m, hh + m, (r.w - 2 * m).max(1), (r.h - hh - 2 * m).max(1));
        let mut v = View::fit(self.zoom_bounds(mi, classic), area, 0.9);
        v.scale = v.scale.max(0.002);
        v
    }

    fn home_view(&self, mi: usize, classic: bool) -> View {
        let r = self.monitors[mi].rect;
        if classic {
            let t = self.tile_rect(mi, self.monitors[mi].ws);
            View { origin: (t.x as f64, t.y as f64), scale: 1.0 }
        } else {
            let (cx, cy) = self.world.camera.target;
            View { origin: (cx + r.x as f64, cy + r.y as f64), scale: 1.0 }
        }
    }

    fn min_zoom(&self) -> f64 {
        let Some(z) = self.zoom.as_ref() else { return self.cfg.zoom.min_scale };
        self.cfg.zoom.min_scale.min(self.fit_view(z.mon, z.classic).scale)
    }

    // ------------------------------------------------------------------
    // Opening, zooming, closing

    pub fn zoom_scale(&self) -> f64 {
        match &self.zoom {
            Some(z) => z.anim.as_ref().map(|a| a.to.scale).unwrap_or(z.view.scale),
            None => 1.0,
        }
    }

    pub fn zoom_animating(&self) -> bool {
        self.zoom.as_ref().is_some_and(|z| z.anim.is_some())
    }

    fn open_zoom(&mut self) -> Result<(), String> {
        if self.zoom.is_some() {
            return Ok(());
        }
        if self.menu.is_some() {
            return Err("close the menu first".into());
        }
        if self.monitors.is_empty() {
            return Err("no monitor".into());
        }
        // Zoom on the monitor under the pointer.
        if let Ok(Ok(p)) = self.conn.query_pointer(self.root).map(|c| c.reply()) {
            self.mon = self.monitor_at(p.root_x as i32, p.root_y as i32);
        }
        if let Some(d) = self.drag.take() {
            let _ = self.conn.ungrab_pointer(CURRENT_TIME);
            if self.tectonic() || d.kind == DragKind::Pan {
                self.finish_world_drag(d);
            }
        }
        let mi = self.mon;
        let classic = !self.tectonic();
        let r = self.monitors[mi].rect;
        let win = self.conn.generate_id().map_err(|e| e.to_string())?;
        let bg = self.cfg.background.unwrap_or(self.cfg.colors.bar_bg);
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(bg)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::BUTTON_MOTION
                    | EventMask::KEY_PRESS,
            )
            .cursor(self.cursor);
        self.conn
            .create_window(
                self.depth,
                win,
                self.root,
                r.x as i16,
                r.y as i16,
                r.w as u16,
                r.h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                self.visual,
                &aux,
            )
            .map_err(|e| e.to_string())?;
        let _ = self.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, b"mlcde-zoom");
        let redirected = self.cfg.zoom.thumbnails && self.thumbs.available;
        self.thumbs.redirect(&self.conn, self.root, redirected);
        let _ = self.conn.map_window(win);
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        for _ in 0..100 {
            if let Ok(Ok(g)) = self
                .conn
                .grab_keyboard(true, self.root, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
                .map(|c| c.reply())
                && g.status == GrabStatus::SUCCESS
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let home = self.home_view(mi, classic);
        let cursor = self.focused.filter(|f| self.clients.get(f).is_some_and(|c| !c.pinned && !c.fullscreen));
        self.zoom = Some(ZoomView {
            win,
            mon: mi,
            view: home,
            classic,
            size: (r.w, r.h),
            home,
            anim: None,
            hits: vec![],
            sel: vec![],
            cursor,
            drag: None,
            ghost: HashMap::new(),
            undo: vec![],
            thumbs: HashMap::new(),
            redirected,
            next_capture: redirected.then(|| Instant::now() + Duration::from_millis(80)),
            captures: 0,
            last_click: None,
            back: vec![],
        });
        self.last_stack.clear();
        self.dirty_layout = true;
        self.dirty_zoom = true;
        Ok(())
    }

    /// Closes the view on the spot (the camera stays where it is).
    pub fn close_zoom_now(&mut self) {
        let Some(z) = self.zoom.take() else { return };
        let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
        let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        let _ = self.conn.destroy_window(z.win);
        if z.redirected {
            self.thumbs.redirect(&self.conn, self.root, false);
        }
        self.last_stack.clear();
        self.dirty_layout = true;
        self.dirty_bar = true;
        let f = self.focused;
        self.focus(f);
        self.emit("zoom", vec![Arg::Num(1.0)]);
    }

    fn animate_view(&mut self, to: View, close: Option<Landing>) {
        let dur = Duration::from_millis(self.cfg.zoom.animation_ms);
        let Some(z) = self.zoom.as_mut() else { return };
        if dur.is_zero() || z.view == to {
            z.view = to;
            z.anim = None;
            self.dirty_zoom = true;
            match close {
                Some(l) => self.finish_zoom(l),
                None => self.zoom_settled(),
            }
            return;
        }
        z.anim = Some(Anim { from: z.view, to, start: Instant::now(), dur, close });
        self.dirty_zoom = true;
    }

    /// The view stopped moving: tell Lua, and fetch sharper thumbnails.
    fn zoom_settled(&mut self) {
        let Some(z) = self.zoom.as_mut() else { return };
        if z.redirected {
            let soon = Instant::now() + Duration::from_millis(30);
            z.next_capture = Some(z.next_capture.map_or(soon, |t| t.min(soon)));
        }
        let s = z.view.scale;
        self.emit("zoom", vec![Arg::Num(s)]);
    }

    /// Zooms (opening the view if needed). Scale 1 or more closes the view
    /// showing what is under the zoom point.
    pub fn zoom_to(&mut self, to: ZoomTo, animate: bool) -> Result<(), String> {
        if self.zoom.is_none() {
            if matches!(to, ZoomTo::Scale(s, _) if s >= 1.0) {
                return Ok(());
            }
            self.open_zoom()?;
        }
        let z = self.zoom.as_ref().unwrap();
        let (mi, classic) = (z.mon, z.classic);
        let base = z.anim.as_ref().filter(|a| a.close.is_none()).map(|a| a.to).unwrap_or(z.view);
        let (cw, ch) = (z.size.0 as f64, z.size.1 as f64);
        let (target, close) = match to {
            ZoomTo::Fit => (self.fit_view(mi, classic), None),
            ZoomTo::Scale(s, p) => {
                let (px, py) = p.unwrap_or((cw / 2.0, ch / 2.0));
                let s = s.clamp(self.min_zoom(), 1.0);
                let mut v = base.zoom_around(px, py, s);
                if s >= 1.0 && classic {
                    // land exactly on the workspace tile under the zoom point
                    let (wx, wy) = base.to_world(px, py);
                    if let Some(k) =
                        (0..self.workspaces.len()).find(|&k| self.tile_rect(mi, k).contains(wx as i32, wy as i32))
                    {
                        let t = self.tile_rect(mi, k);
                        v = View { origin: (t.x as f64, t.y as f64), scale: 1.0 };
                    }
                }
                (v, (s >= 1.0).then_some(Landing::Here))
            }
        };
        if animate {
            self.animate_view(target, close);
        } else {
            let z = self.zoom.as_mut().unwrap();
            z.view = target;
            z.anim = None;
            self.dirty_zoom = true;
            match close {
                Some(l) => self.finish_zoom(l),
                None => self.zoom_settled(),
            }
        }
        Ok(())
    }

    /// Mod+scroll / Mod+minus / Mod+equal: `n` steps in (> 0) or out (< 0),
    /// around the pointer if it is on the zoomed monitor.
    pub fn zoom_step(&mut self, n: i32, at: Option<(f64, f64)>) -> Result<(), String> {
        let at = at.or_else(|| {
            let p = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
            let mi = self.zoom.as_ref().map(|z| z.mon).unwrap_or(self.monitor_at(p.root_x as i32, p.root_y as i32));
            let r = self.monitors.get(mi)?.rect;
            r.contains(p.root_x as i32, p.root_y as i32)
                .then(|| ((p.root_x as i32 - r.x) as f64, (p.root_y as i32 - r.y) as f64))
        });
        let s = self.zoom_scale() * self.cfg.zoom.step.powi(n);
        // a tiny overshoot past 1 still means "back to normal"
        let s = if s > 0.985 { 1.0 } else { s };
        self.zoom_to(ZoomTo::Scale(s, at), true)
    }

    pub fn zoom_toggle(&mut self) -> Result<(), String> {
        if self.zoom.is_some() {
            self.zoom_fly(Landing::Home);
            Ok(())
        } else {
            self.zoom_to(ZoomTo::Fit, true)
        }
    }

    /// Animates to scale 1 at the landing spot, then closes there.
    fn zoom_fly(&mut self, landing: Landing) {
        let Some(z) = self.zoom.as_ref() else { return };
        let (mi, classic, home) = (z.mon, z.classic, z.home);
        let r = self.monitors[mi].rect;
        let target = match landing {
            Landing::Here => {
                let (cw, ch) = (z.size.0 as f64 / 2.0, z.size.1 as f64 / 2.0);
                z.view.zoom_around(cw, ch, 1.0)
            }
            Landing::Home => home,
            Landing::Focus(w) if classic => match self.clients.get(&w) {
                Some(c) => {
                    let t = self.tile_rect(mi, c.ws);
                    View { origin: (t.x as f64, t.y as f64), scale: 1.0 }
                }
                None => home,
            },
            Landing::Focus(w) => {
                // the same minimal pan a click on the window would make
                let (dx, dy) = self.reveal_delta(w).unwrap_or((0, 0));
                View { origin: (home.origin.0 + dx as f64, home.origin.1 + dy as f64), scale: 1.0 }
            }
            Landing::District(n) => match self.world.bookmarks.get(&n) {
                Some(b) => View { origin: (b.x as f64 + r.x as f64, b.y as f64 + r.y as f64), scale: 1.0 },
                None => home,
            },
            Landing::Tile(k) => {
                let t = self.tile_rect(mi, k);
                View { origin: (t.x as f64, t.y as f64), scale: 1.0 }
            }
        };
        if let Some(z) = self.zoom.as_mut() {
            z.drag = None;
        }
        self.animate_view(target, Some(landing));
    }

    /// The fly-in animation is over: close the overlay and put the real
    /// camera (or workspace) where the view ended up.
    fn finish_zoom(&mut self, landing: Landing) {
        let Some(z) = self.zoom.as_ref() else { return };
        let (view, mi, classic) = (z.view, z.mon, z.classic);
        let r = self.monitors[mi].rect;
        let cam = (view.origin.0 - r.x as f64, view.origin.1 - r.y as f64);
        self.close_zoom_now();
        let set_cam = |c: &mut Core, user: bool| {
            c.world.camera.go(cam, Duration::ZERO, Instant::now());
            c.world.at_bookmark = None;
            c.pan_user = user;
            c.pan_pending = true;
            c.dirty_layout = true;
            c.dirty_bar = true;
            let (x, y) = c.world.camera.target_i();
            c.emit("camera_move", vec![Arg::Int(x as i64), Arg::Int(y as i64)]);
        };
        match landing {
            Landing::Home => {}
            Landing::Here if classic => {
                let (wx, wy) = view.to_world(r.w as f64 / 2.0, r.h as f64 / 2.0);
                if let Some(k) =
                    (0..self.workspaces.len()).find(|&k| self.tile_rect(mi, k).contains(wx as i32, wy as i32))
                {
                    self.mon = mi;
                    self.view(k);
                }
            }
            Landing::Here => {
                self.telemetry.tax("pan");
                set_cam(self, true);
            }
            Landing::Focus(w) => {
                if !self.clients.contains_key(&w) {
                    return;
                }
                self.telemetry.tax("jump");
                if classic {
                    let ws = self.clients[&w].ws;
                    if self.ws_monitor(ws).is_none() {
                        self.mon = mi;
                        self.view(ws);
                    }
                } else {
                    self.telemetry.rescue_check(w);
                    set_cam(self, false);
                }
                self.focus_and_reveal(w);
                self.dirty_layout = true;
            }
            Landing::District(n) => {
                if !classic {
                    set_cam(self, true);
                    self.world.at_bookmark = Some(n);
                    self.telemetry.tax("jump");
                }
            }
            Landing::Tile(k) => {
                self.mon = mi;
                self.view(k);
            }
        }
    }

    /// Per main-loop turn: advances the zoom animation and refreshes thumbnails.
    pub fn zoom_tick(&mut self) {
        let now = Instant::now();
        let Some(z) = self.zoom.as_mut() else { return };
        if let Some(a) = &z.anim {
            let t = now.saturating_duration_since(a.start).as_secs_f64() / a.dur.as_secs_f64().max(1e-6);
            let (cw, ch) = (z.size.0 as f64, z.size.1 as f64);
            z.view = View::lerp(&a.from, &a.to, ease_out_cubic(t), cw, ch);
            self.dirty_zoom = true;
            if t >= 1.0 {
                let a = z.anim.take().unwrap();
                z.view = a.to;
                match a.close {
                    Some(l) => return self.finish_zoom(l),
                    None => self.zoom_settled(),
                }
            }
        }
        let Some(z) = self.zoom.as_ref() else { return };
        if z.next_capture.is_some_and(|t| t <= now) && z.anim.is_none() {
            self.zoom_capture();
        }
    }

    pub fn zoom_deadline(&self) -> Option<Instant> {
        self.zoom.as_ref().and_then(|z| z.next_capture)
    }

    fn zoom_capture(&mut self) {
        let Some(z) = self.zoom.as_ref() else { return };
        if !z.redirected {
            return;
        }
        let (view, (cw, ch)) = (z.view, z.size);
        let refresh = Duration::from_millis(self.cfg.zoom.refresh_ms);
        let canvas = Rect::new(0, 0, cw, ch);
        let mut todo = vec![];
        for (w, r) in self.zoom_items() {
            let m = view.rect(&r);
            if m.w < 6 || m.h < 6 || canvas.intersect_area(&m) == 0 {
                continue;
            }
            let Some(c) = self.clients.get(&w) else { continue };
            let b = 2 * c.border as i32;
            let outer = (c.geom.w + b, c.geom.h + b);
            let need = match z.thumbs.get(&w) {
                None => true,
                Some(t) => t.at.elapsed() >= refresh || m.w as usize > t.w * 3 / 2 + 4,
            };
            if need {
                todo.push((w, outer, (m.w as usize, m.h as usize)));
            }
        }
        let mut got = vec![];
        for (w, outer, size) in todo.into_iter().take(32) {
            if let Some(t) = self.thumbs.capture(&self.conn, self.root, w, outer, size) {
                got.push((w, t));
            }
        }
        let refresh_ms = self.cfg.zoom.refresh_ms;
        let Some(z) = self.zoom.as_mut() else { return };
        if !got.is_empty() {
            self.dirty_zoom = true;
        }
        z.thumbs.extend(got);
        z.captures += 1;
        // early retries catch windows that repaint right after redirection
        let next = match z.captures {
            1 => 220,
            2 => 600,
            _ => refresh_ms,
        };
        z.next_capture = Some(Instant::now() + Duration::from_millis(next));
    }

    // ------------------------------------------------------------------
    // Drawing

    /// The wallpaper or the colours changed: compute the backdrop again.
    pub fn zoom_new_backdrop(&mut self) {
        if let Some(z) = self.zoom.as_mut() {
            z.back.clear();
            self.dirty_zoom = true;
        }
    }

    pub fn draw_zoom(&mut self) {
        self.dirty_zoom = false;
        let Some(z) = self.zoom.as_ref() else { return };
        let (mi, view, classic) = (z.mon, z.view, z.classic);
        let (cw, ch) = z.size;
        let sel = z.sel.clone();
        let cursor = z.cursor;
        let band = match &z.drag {
            Some(ZDrag::Band { start, cur }) => Some((*start, *cur)),
            _ => None,
        };
        let col = self.cfg.colors.clone();
        let bg = self.cfg.background.unwrap_or(col.bar_bg);
        let canvas_r = Rect::new(0, 0, cw, ch);
        let items = self.zoom_items();
        let thumbs = std::mem::take(&mut self.zoom.as_mut().unwrap().thumbs);
        let origin = self.monitors.get(mi).map_or((0, 0), |m| (m.rect.x, m.rect.y));
        let back = std::mem::take(&mut self.zoom.as_mut().unwrap().back);
        let mut cv = Canvas::new(cw.max(1) as usize, ch.max(1) as usize, bg);
        if back.len() == cv.px.len() {
            cv.px.copy_from_slice(&back);
        } else {
            let p = Pane { tint: col.bar_bg, opacity: self.cfg.glass * 0.7, radius: 0 };
            self.glass.fill(&mut cv, origin, canvas_r, p, 0.0);
        }
        let back = if back.len() == cv.px.len() { back } else { cv.px.clone() };
        let soft = mix(col.dim_fg, col.bar_fg, 0.30);
        let mut hits: Vec<(Rect, Hit)> = vec![];
        let fh = self.font.height;

        if classic {
            for k in 0..self.workspaces.len() {
                let t = view.rect(&self.tile_rect(mi, k));
                if canvas_r.intersect_area(&t) == 0 {
                    continue;
                }
                let shown = self.monitors.iter().any(|m| m.ws == k);
                cv.round_rect_alpha(t.x, t.y, t.w, t.h, 14, if shown { col.accent_bg } else { 0xffffff }, 20);
                if shown {
                    cv.round_outline(t.x, t.y, t.w, t.h, 14, 2, col.accent_bg);
                } else {
                    cv.round_edge(t.x, t.y, t.w, t.h, 14, 0xffffff, 60, 24);
                }
                // the workspace's name, seen while it is empty
                let name = &self.workspaces[k].name;
                let nw = self.font.text_width(name);
                if t.h > 3 * fh && t.w > nw + 24 {
                    let c = if shown { col.accent_bg } else { soft };
                    cv.text_at(&mut self.font, t.x + (t.w - nw) / 2, t.y + (t.h - fh) / 2, name, c);
                }
                hits.push((t, Hit::Tile(k)));
            }
        } else {
            // origin crosshair
            let (ox, oy) = view.to_screen(0.0, 0.0);
            cv.shade(ox.round() as i32, 0, 1, ch, 0xffffff, 22);
            cv.shade(0, oy.round() as i32, cw, 1, 0xffffff, 22);
            // districts: what the zoomed monitor would see from each bookmark
            let wa = self.work_area(mi);
            let marks: Vec<(u32, Bookmark)> = self.world.bookmarks.iter().map(|(n, b)| (*n, b.clone())).collect();
            for (n, b) in marks {
                let m = view.rect(&Rect::new(b.x + wa.x, b.y + wa.y, wa.w, wa.h));
                cv.round_edge(m.x, m.y, m.w, m.h, 12, 0xffffff, 70, 40);
                let label = if b.name.is_empty() { n.to_string() } else { format!("{n} {}", b.name) };
                let lw = self.font.text_width(&label) + 20;
                let lr = Rect::new(m.x, m.y - fh - 12, lw, fh + 8);
                let here = self.world.at_bookmark == Some(n);
                if here {
                    cv.round_rect(lr.x, lr.y, lr.w, lr.h, lr.h / 2, col.accent_bg);
                } else {
                    cv.round_rect_alpha(lr.x, lr.y, lr.w, lr.h, lr.h / 2, 0xffffff, 34);
                }
                cv.text_at(&mut self.font, lr.x + 10, lr.y + 4, &label, if here { col.accent_fg } else { col.bar_fg });
                hits.push((lr, Hit::District(n)));
            }
        }

        // windows
        for (w, wr) in &items {
            let m = view.rect(wr);
            if canvas_r.intersect_area(&m) == 0 {
                continue;
            }
            let Some(c) = self.clients.get(w) else { continue };
            let focused = self.focused == Some(*w);
            let edge = if sel.contains(w) {
                col.accent_bg
            } else if focused {
                col.border_focus
            } else if c.urgent {
                col.border_urgent
            } else {
                col.border_normal
            };
            let rad = 10.min(m.w / 4).min(m.h / 4);
            if m.w > 40 {
                cv.round_shadow(m.x, m.y + 3, m.w, m.h, rad, 90, 12);
            }
            match thumbs.get(w) {
                Some(t) => cv.blit_scaled(&t.px, t.w, t.h, m, rad),
                None => cv.round_rect(m.x, m.y, m.w, m.h, rad, mix(bg, edge, if focused { 0.35 } else { 0.18 })),
            }
            if m.h > fh + 16 && m.w > 60 {
                // the title on a pill inside the window's top edge
                let label = if c.title.is_empty() { c.class.clone() } else { c.title.clone() };
                let t = self.font.truncate(&label, m.w - 32);
                let tw = self.font.text_width(&t);
                cv.round_rect_alpha(m.x + 6, m.y + 6, tw + 20, fh + 6, (fh + 6) / 2, col.bar_bg, 205);
                cv.text_at(&mut self.font, m.x + 16, m.y + 9, &t, col.bar_fg);
            }
            if sel.contains(w) || focused || c.urgent {
                cv.round_outline(m.x, m.y, m.w, m.h, rad, 2.min(m.w / 2).max(1), edge);
            } else {
                cv.round_edge(m.x, m.y, m.w, m.h, rad, 0xffffff, 70, 30);
            }
            if sel.contains(w) {
                cv.round_rect_alpha(m.x, m.y, m.w, m.h, rad, col.accent_bg, 40);
            }
            if cursor == Some(*w) {
                cv.round_outline(m.x - 4, m.y - 4, m.w + 8, m.h + 8, rad + 4, 1, col.accent_bg);
            }
            hits.push((m, Hit::Win(*w)));
        }

        // what the monitors see right now
        if !classic {
            let (cx, cy) = self.world.camera.target_i();
            for mon in &self.monitors {
                let m = view.rect(&Rect::new(mon.rect.x + cx, mon.rect.y + cy, mon.rect.w, mon.rect.h));
                cv.round_outline(m.x - 1, m.y - 1, m.w + 2, m.h + 2, 12, 2, col.accent_bg);
            }
        }
        if let Some((a, b)) = band {
            let r = Rect::new(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs());
            cv.shade(r.x, r.y, r.w, r.h, col.accent_bg, 50);
            cv.round_outline(r.x, r.y, r.w, r.h, 3, 1, col.accent_bg);
        }

        // header
        let n = items.len();
        let what = if classic { "Workspaces" } else { "Desk" };
        let mut title = format!("{what}  {:.0}%  ·  {n} window{}", view.scale * 100.0, if n == 1 { "" } else { "s" });
        if !sel.is_empty() {
            title += &format!("  ·  {} selected", sel.len());
        }
        let help = if classic {
            "drag to another workspace  ·  click to go there  ·  middle-click closes  ·  scroll zooms  ·  Esc"
        } else {
            "drag to move, edges resize  ·  Shift selects  ·  middle-click closes  ·  drop on a label to send  ·  double-click: new district  ·  Mod+z undo  ·  Esc"
        };
        let bh = fh + 14;
        let most = (cw - 32).max(1);
        let title = self.bold.truncate(&title, most - 32);
        let tw = self.bold.text_width(&title);
        let help = self.font.truncate(help, (most - tw - 32 - 24).max(0));
        let hw = self.font.text_width(&help);
        // (no help at all rather than a stub of it)
        let hw = if hw < 80 { 0 } else { hw + 24 };
        let r = Rect::new((cw - tw - hw - 36) / 2, 10, tw + hw + 36, bh);
        let pane = self.pane(col.bar_bg, bh / 2);
        self.glass.pane(&mut cv, origin, r, pane);
        cv.text_at(&mut self.bold, r.x + 18, r.y + 7, &title, col.bar_fg);
        if hw > 0 {
            cv.text_at(&mut self.font, r.x + 18 + tw + 24, r.y + 7, &help, soft);
        }

        let Some(z) = self.zoom.as_mut() else { return };
        z.thumbs = thumbs;
        z.back = back;
        z.hits = hits;
        cv.put(&self.conn, z.win, self.gc, self.depth);
    }

    // ------------------------------------------------------------------
    // Input

    fn zoom_hit(&self, x: i32, y: i32) -> Option<(Rect, Hit)> {
        self.zoom.as_ref()?.hits.iter().rev().find(|(r, _)| r.contains(x, y)).copied()
    }

    fn zoom_snapshot(&self) -> Snapshot {
        if self.tectonic() {
            Snapshot::World {
                rects: self.clients.values().filter(|c| c.world.w > 0).map(|c| (c.win, c.world)).collect(),
                bookmarks: self.world.bookmarks.clone(),
            }
        } else {
            Snapshot::Classic(self.clients.values().map(|c| (c.win, c.ws, c.float_geom, c.floating)).collect())
        }
    }

    fn zoom_push_undo(&mut self, s: Snapshot) {
        if let Some(z) = self.zoom.as_mut() {
            z.undo.push(s);
            if z.undo.len() > UNDO_DEPTH {
                z.undo.remove(0);
            }
        }
    }

    fn zoom_undo(&mut self) {
        let Some(s) = self.zoom.as_mut().and_then(|z| z.undo.pop()) else {
            self.notify("nothing to undo");
            return;
        };
        match s {
            Snapshot::World { rects, bookmarks } => {
                let now = Instant::now();
                let dur = self.anim_dur();
                for (w, r) in rects {
                    let Some(c) = self.clients.get_mut(&w) else { continue };
                    if c.world == r {
                        continue;
                    }
                    let from = (c.world.x as f64, c.world.y as f64);
                    c.world = r;
                    c.slide = (!dur.is_zero())
                        .then(|| crate::world::anim::Tween::new(from, (r.x as f64, r.y as f64), dur, now));
                    self.save_state(&self.clients[&w]);
                    self.emit("geometry_change", vec![Arg::Client(w)]);
                }
                self.world.bookmarks = bookmarks;
            }
            Snapshot::Classic(list) => {
                for (w, ws, fg, floating) in list {
                    if !self.clients.contains_key(&w) {
                        continue;
                    }
                    self.move_to_ws(w, ws);
                    let c = self.clients.get_mut(&w).unwrap();
                    c.float_geom = fg;
                    c.floating = floating;
                    self.save_state(&self.clients[&w]);
                }
            }
        }
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.dirty_zoom = true;
    }

    fn notify(&mut self, msg: &str) {
        self.error = Some((msg.to_string(), Instant::now()));
        self.dirty_bar = true;
    }

    fn zoom_resizable(&self, w: Window) -> bool {
        match self.clients.get(&w) {
            Some(c) if self.tectonic() => !c.fixed,
            Some(c) => c.floating && !c.fixed && !c.fullscreen,
            None => false,
        }
    }

    /// World/virtual rect of a window as the view uses it.
    fn zoom_rect(&self, w: Window) -> Option<Rect> {
        self.zoom_items().into_iter().find(|i| i.0 == w).map(|i| i.1)
    }

    pub fn zoom_press(&mut self, x: i32, y: i32, button: u8, state: u16) {
        let Some(z) = self.zoom.as_ref() else { return };
        if z.anim.as_ref().is_some_and(|a| a.close.is_some()) {
            return;
        }
        let state = keys::clean_state(KeyButMask::from(state), self.numlock);
        let shift = state & keys::SHIFT != 0;
        let modk = state & self.cfg.modkey != 0;
        let scale = z.view.scale;
        let hit = self.zoom_hit(x, y);
        match button {
            4 | 5 => {
                let _ = self.zoom_step(if button == 4 { 1 } else { -1 }, Some((x as f64, y as f64)));
            }
            6 | 7 => {
                let d = if button == 6 { -80.0 } else { 80.0 } / scale;
                let z = self.zoom.as_mut().unwrap();
                z.anim = None;
                z.view.origin.0 += d;
                self.dirty_zoom = true;
            }
            1 => {
                let drag = match hit {
                    Some((_, Hit::Win(w))) if shift => {
                        let z = self.zoom.as_mut().unwrap();
                        match z.sel.iter().position(|&s| s == w) {
                            Some(i) => {
                                z.sel.remove(i);
                            }
                            None => z.sel.push(w),
                        }
                        z.cursor = Some(w);
                        self.dirty_zoom = true;
                        return;
                    }
                    Some((r, Hit::Win(w))) => {
                        let edges = if self.zoom_resizable(w) { edges_at(&r, x, y, GRIP) } else { 0 };
                        let geom = self.zoom_rect(w).unwrap_or(r);
                        if edges != 0 {
                            ZDrag::Resize { start: (x, y), win: w, geom, edges }
                        } else {
                            let z = self.zoom.as_ref().unwrap();
                            let group: Vec<Window> = if z.sel.contains(&w) { z.sel.clone() } else { vec![w] };
                            let wins = group.into_iter().filter_map(|g| self.zoom_rect(g).map(|r| (g, r))).collect();
                            ZDrag::Move { start: (x, y), wins, moved: false }
                        }
                    }
                    Some((_, Hit::District(n))) => {
                        let Some(b) = self.world.bookmarks.get(&n) else { return };
                        ZDrag::District { start: (x, y), n, at: (b.x, b.y), moved: false }
                    }
                    _ if shift => ZDrag::Band { start: (x, y), cur: (x, y) },
                    other => ZDrag::Pan { start: (x, y), origin: z.view.origin, moved: false, hit: other.map(|h| h.1) },
                };
                let z = self.zoom.as_mut().unwrap();
                match &drag {
                    ZDrag::Move { wins, .. } => {
                        if let Some(&(w, _)) = wins.first() {
                            z.cursor = Some(w);
                            if !z.sel.contains(&w) {
                                z.sel.clear();
                            }
                        }
                    }
                    ZDrag::Resize { win, .. } => z.cursor = Some(*win),
                    _ => {}
                }
                z.anim = None;
                z.drag = Some(drag);
                self.dirty_zoom = true;
            }
            2 => {
                if let Some((_, Hit::Win(w))) = hit {
                    self.close(w);
                }
            }
            3 => match hit {
                Some((r, Hit::Win(w))) if modk && self.zoom_resizable(w) => {
                    // grab the nearest corner, like Mod+right-drag elsewhere
                    let (cx, cy) = r.center();
                    let edges = (if x < cx { 1 } else { 2 }) | (if y < cy { 4 } else { 8 });
                    let geom = self.zoom_rect(w).unwrap_or(r);
                    let z = self.zoom.as_mut().unwrap();
                    z.cursor = Some(w);
                    z.drag = Some(ZDrag::Resize { start: (x, y), win: w, geom, edges });
                }
                _ => self.zoom_fly(Landing::Home),
            },
            _ => {}
        }
    }

    pub fn zoom_motion(&mut self, x: i32, y: i32) {
        let tectonic = self.tectonic();
        let Some(z) = self.zoom.as_mut() else { return };
        let scale = z.view.scale;
        let to_w = |d: i32| (d as f64 / scale).round() as i32;
        match z.drag.as_mut() {
            None => return,
            Some(ZDrag::Pan { start, origin, moved, .. }) => {
                *moved |= moved_enough(*start, (x, y));
                z.view.origin = (origin.0 - (x - start.0) as f64 / scale, origin.1 - (y - start.1) as f64 / scale);
            }
            Some(ZDrag::Band { cur, .. }) => *cur = (x, y),
            Some(ZDrag::District { start, n, at, moved }) => {
                *moved |= moved_enough(*start, (x, y));
                if *moved && let Some(b) = self.world.bookmarks.get_mut(n) {
                    b.x = at.0 + to_w(x - start.0);
                    b.y = at.1 + to_w(y - start.1);
                }
            }
            Some(ZDrag::Move { start, wins, moved }) => {
                if !*moved && !moved_enough(*start, (x, y)) {
                    return;
                }
                *moved = true;
                let (dx, dy) = (to_w(x - start.0), to_w(y - start.1));
                for &(w, g) in wins.iter() {
                    let r = Rect::new(g.x + dx, g.y + dy, g.w, g.h);
                    if tectonic {
                        if let Some(c) = self.clients.get_mut(&w) {
                            c.world = r;
                            c.slide = None;
                        }
                    } else {
                        z.ghost.insert(w, r);
                    }
                }
            }
            Some(ZDrag::Resize { start, win, geom, edges }) => {
                let r = resize_edges(*geom, *edges, to_w(x - start.0), to_w(y - start.1), 60, 40);
                if tectonic {
                    if let Some(c) = self.clients.get_mut(win) {
                        c.world = r;
                        c.slide = None;
                    }
                } else {
                    z.ghost.insert(*win, r);
                }
            }
        }
        self.dirty_zoom = true;
    }

    pub fn zoom_release(&mut self, x: i32, y: i32, button: u8) {
        let Some(z) = self.zoom.as_mut() else { return };
        if button != 1 && button != 3 {
            return;
        }
        let Some(drag) = z.drag.take() else { return };
        let mi = z.mon;
        let classic = z.classic;
        self.dirty_zoom = true;
        match drag {
            ZDrag::Pan { moved: true, .. } => {
                self.zoom_settled();
            }
            ZDrag::Pan { hit, .. } => {
                let now = Instant::now();
                let double = z.last_click.is_some_and(|(t, px, py)| {
                    now.duration_since(t) < Duration::from_millis(400) && (px - x).abs() < 8 && (py - y).abs() < 8
                });
                z.last_click = Some((now, x, y));
                z.sel.clear();
                match hit {
                    Some(Hit::Tile(k)) if classic => self.zoom_fly(Landing::Tile(k)),
                    _ if double && !classic => self.zoom_new_district(x, y),
                    _ => {}
                }
            }
            ZDrag::Band { start, cur } => {
                let band =
                    Rect::new(start.0.min(cur.0), start.1.min(cur.1), (start.0 - cur.0).abs(), (start.1 - cur.1).abs());
                let picked: Vec<Window> = z
                    .hits
                    .iter()
                    .filter_map(|(r, h)| match h {
                        Hit::Win(w) if band.intersect_area(r) > 0 => Some(*w),
                        _ => None,
                    })
                    .collect();
                for w in picked {
                    if !z.sel.contains(&w) {
                        z.sel.push(w);
                    }
                }
            }
            ZDrag::District { n, moved: false, .. } => self.zoom_fly(Landing::District(n)),
            ZDrag::District { n, at, .. } => {
                let mut before = self.world.bookmarks.clone();
                if let Some(b) = before.get_mut(&n) {
                    b.x = at.0;
                    b.y = at.1;
                }
                let rects = self.clients.values().filter(|c| c.world.w > 0).map(|c| (c.win, c.world)).collect();
                self.zoom_push_undo(Snapshot::World { rects, bookmarks: before });
                self.dirty_bar = true;
            }
            ZDrag::Move { wins, moved: false, .. } => {
                if let Some(&(w, _)) = wins.first() {
                    self.zoom_fly(Landing::Focus(w));
                }
            }
            ZDrag::Move { wins, .. } => {
                let ghosts = std::mem::take(&mut z.ghost);
                if classic {
                    let view = z.view;
                    let (wx, wy) = view.to_world(x as f64, y as f64);
                    let Some(k) =
                        (0..self.workspaces.len()).find(|&k| self.tile_rect(mi, k).contains(wx as i32, wy as i32))
                    else {
                        return;
                    };
                    let snap = self.zoom_snapshot();
                    self.zoom_push_undo(snap);
                    self.telemetry.tax("move");
                    for (w, g) in wins {
                        let dropped = ghosts.get(&w).copied().unwrap_or(g);
                        self.zoom_drop_classic(w, dropped, k);
                    }
                } else {
                    self.zoom_push_undo(Snapshot::World {
                        rects: wins.iter().map(|&(w, g)| (w, g)).chain(self.other_rects(&wins)).collect(),
                        bookmarks: self.world.bookmarks.clone(),
                    });
                    let ids: Vec<Window> = wins.iter().map(|w| w.0).collect();
                    let district = self.zoom.as_ref().unwrap().hits.iter().find_map(|(r, h)| match h {
                        Hit::District(n) if r.contains(x, y) => Some(*n),
                        _ => None,
                    });
                    if let Some(n) = district {
                        // put them back first so the send starts from where they were
                        for &(w, g) in &wins {
                            if let Some(c) = self.clients.get_mut(&w) {
                                c.world = g;
                            }
                        }
                        self.zoom_send_district(&ids, n, false);
                    } else {
                        for &(w, g) in &wins {
                            self.commit_world_edit(w, g, DragKind::Move, false);
                        }
                        self.settle(&ids);
                    }
                }
            }
            ZDrag::Resize { win, geom, .. } => {
                if classic {
                    let Some(r) = z.ghost.remove(&win) else { return };
                    let snap = self.zoom_snapshot();
                    self.zoom_push_undo(snap);
                    self.telemetry.tax("resize");
                    let b = 2 * self.cfg.border_width as i32;
                    let (ox, oy) = (r.x - geom.x, r.y - geom.y);
                    if let Some(c) = self.clients.get_mut(&win) {
                        c.float_geom.x += ox;
                        c.float_geom.y += oy;
                        c.float_geom.w = (r.w - b).max(20);
                        c.float_geom.h = (r.h - b).max(20);
                    }
                    self.dirty_layout = true;
                } else {
                    let snap = Snapshot::World {
                        rects: std::iter::once((win, geom)).chain(self.other_rects(&[(win, geom)])).collect(),
                        bookmarks: self.world.bookmarks.clone(),
                    };
                    if self.commit_world_edit(win, geom, DragKind::Resize, true) {
                        self.zoom_push_undo(snap);
                    }
                }
            }
        }
    }

    /// World rects of every window not in `skip` (for undo snapshots taken after a drag moved them).
    fn other_rects(&self, skip: &[(Window, Rect)]) -> Vec<(Window, Rect)> {
        self.clients
            .values()
            .filter(|c| c.world.w > 0 && !skip.iter().any(|s| s.0 == c.win))
            .map(|c| (c.win, c.world))
            .collect()
    }

    /// Classic: window `w`, whose ghost ended at virtual rect `r`, dropped onto workspace tile `k`.
    fn zoom_drop_classic(&mut self, w: Window, r: Rect, k: usize) {
        let Some(z) = self.zoom.as_ref() else { return };
        let tile = self.tile_rect(z.mon, k);
        let m = self.monitors[z.mon].rect;
        let Some(c) = self.clients.get_mut(&w) else { return };
        let ws = c.ws;
        if c.floating {
            // it lands where its ghost was, kept on the monitor
            let g = &mut c.float_geom;
            g.x = m.x + (r.x - tile.x).clamp(0, (m.w - g.w).max(0));
            g.y = m.y + (r.y - tile.y).clamp(0, (m.h - g.h).max(0));
            self.dirty_layout = true;
        }
        if k != ws {
            self.move_to_ws(w, k);
        }
        self.save_state(&self.clients[&w]);
    }

    /// Moves windows (keeping their layout) into the middle of district `n`.
    fn zoom_send_district(&mut self, wins: &[Window], n: u32, snapshot: bool) {
        let Some(b) = self.world.bookmarks.get(&n).cloned() else {
            self.notify(&format!("district {n} is not set"));
            return;
        };
        let Some(mi) = self.zoom.as_ref().map(|z| z.mon) else { return };
        if snapshot {
            let s = self.zoom_snapshot();
            self.zoom_push_undo(s);
        }
        let wa = self.work_area(mi);
        let vp = Rect::new(b.x + wa.x, b.y + wa.y, wa.w, wa.h);
        let rects: Vec<(Window, Rect)> =
            wins.iter().filter_map(|w| self.clients.get(w).filter(|c| c.world.w > 0).map(|c| (*w, c.world))).collect();
        if rects.is_empty() {
            return;
        }
        let x0 = rects.iter().map(|r| r.1.x).min().unwrap();
        let y0 = rects.iter().map(|r| r.1.y).min().unwrap();
        let x1 = rects.iter().map(|r| r.1.x + r.1.w).max().unwrap();
        let y1 = rects.iter().map(|r| r.1.y + r.1.h).max().unwrap();
        let (dx, dy) = (vp.x + (vp.w - (x1 - x0)) / 2 - x0, vp.y + (vp.h - (y1 - y0)) / 2 - y0);
        for &(w, g) in &rects {
            if let Some(c) = self.clients.get_mut(&w) {
                c.world = Rect::new(g.x + dx, g.y + dy, g.w, g.h);
                c.slide = None;
            }
            self.commit_world_edit(w, g, DragKind::Move, false);
        }
        let ids: Vec<Window> = rects.iter().map(|r| r.0).collect();
        self.settle(&ids);
    }

    fn zoom_new_district(&mut self, x: i32, y: i32) {
        let Some((mi, (wx, wy))) = self.zoom.as_ref().map(|z| (z.mon, z.view.to_world(x as f64, y as f64))) else {
            return;
        };
        let Some(n) = (1..=9).find(|n| !self.world.bookmarks.contains_key(n)) else {
            self.notify("all 9 districts are set (drag a label to move one)");
            return;
        };
        let s = self.zoom_snapshot();
        self.zoom_push_undo(s);
        let wa = self.work_area(mi);
        let b = Bookmark { x: wx as i32 - wa.x - wa.w / 2, y: wy as i32 - wa.y - wa.h / 2, name: String::new() };
        self.world.bookmarks.insert(n, b);
        self.notify(&format!("district {n} saved here (Mod+{n} goes there, Mod+Shift+{n} names it)"));
        self.dirty_zoom = true;
    }

    /// The windows keyboard actions apply to: the selection, else the cursor.
    fn zoom_targets(&self) -> Vec<Window> {
        let Some(z) = self.zoom.as_ref() else { return vec![] };
        let mut v: Vec<Window> = z.sel.iter().copied().filter(|w| self.clients.contains_key(w)).collect();
        if v.is_empty() {
            v.extend(z.cursor.filter(|w| self.clients.contains_key(w)));
        }
        v
    }

    /// Arrow keys: the nearest window in that direction becomes the cursor.
    fn zoom_move_cursor(&mut self, dir: (i32, i32)) {
        let Some(z) = self.zoom.as_ref() else { return };
        let items = self.zoom_items();
        if items.is_empty() {
            return;
        }
        let (cw, ch) = z.size;
        let from = z.cursor.and_then(|c| items.iter().find(|i| i.0 == c)).map(|i| i.1.center()).unwrap_or_else(|| {
            let (x, y) = z.view.to_world(cw as f64 / 2.0, ch as f64 / 2.0);
            (x as i32, y as i32)
        });
        let best = items
            .iter()
            .filter(|i| Some(i.0) != z.cursor)
            .filter_map(|(w, r)| {
                let (x, y) = r.center();
                let (dx, dy) = ((x - from.0) as i64, (y - from.1) as i64);
                let (along, across) = if dir.0 != 0 { (dx * dir.0 as i64, dy) } else { (dy * dir.1 as i64, dx) };
                (along > 0).then_some((along + 2 * across.abs(), *w))
            })
            .min()
            .map(|b| b.1)
            .or_else(|| z.cursor.is_none().then(|| items[0].0));
        let Some(w) = best else { return };
        let r = items.iter().find(|i| i.0 == w).unwrap().1;
        let view = z.view;
        let m = view.rect(&r);
        let z = self.zoom.as_mut().unwrap();
        z.cursor = Some(w);
        self.dirty_zoom = true;
        // keep the cursor in sight
        if m.x < 0 || m.y < self.header_h() || m.x + m.w > cw || m.y + m.h > ch {
            let (wx, wy) = r.center();
            let s = view.scale;
            let to = View { origin: (wx as f64 - cw as f64 / 2.0 / s, wy as f64 - ch as f64 / 2.0 / s), scale: s };
            self.animate_view(to, None);
        }
    }

    /// Shift+arrows: moves the selected windows a bit (tectonic) or to the
    /// neighbouring workspace tile (classic).
    fn zoom_nudge(&mut self, dir: (i32, i32)) {
        let wins = self.zoom_targets();
        if wins.is_empty() {
            return;
        }
        let Some(z) = self.zoom.as_ref() else { return };
        let s = self.zoom_snapshot();
        if z.classic {
            let n = self.workspaces.len();
            let cols = (n as f64).sqrt().ceil().max(1.0) as i32;
            self.zoom_push_undo(s);
            for w in wins {
                let ws = self.clients[&w].ws as i32;
                let (c, r) = (ws % cols + dir.0, ws / cols + dir.1);
                let k = r * cols + c;
                if c >= 0 && c < cols && r >= 0 && (k as usize) < n {
                    self.telemetry.tax("move");
                    self.move_to_ws(w, k as usize);
                }
            }
        } else {
            let step = ((z.size.0 as f64 / z.view.scale) * 0.05).max(self.cfg.tectonic.gap as f64 * 2.0) as i32;
            self.zoom_push_undo(s);
            for &w in &wins {
                let Some(c) = self.clients.get_mut(&w) else { continue };
                let g = c.world;
                c.world = Rect::new(g.x + dir.0 * step, g.y + dir.1 * step, g.w, g.h);
                c.slide = None;
                self.commit_world_edit(w, g, DragKind::Move, false);
            }
            self.settle(&wins);
        }
        self.dirty_zoom = true;
    }

    pub fn zoom_key(&mut self, code: u8, state: KeyButMask) {
        let Some(z) = self.zoom.as_ref() else { return };
        if z.anim.as_ref().is_some_and(|a| a.close.is_some()) {
            return;
        }
        let classic = z.classic;
        let st = keys::clean_state(state, self.numlock);
        let shift = st & keys::SHIFT != 0;
        let ctrl_or_mod = st & (keys::CONTROL | self.cfg.modkey) != 0;
        let sym = self.keymap.keysym(code, 0);
        let dir = match sym {
            0xff51 => Some((-1, 0)),
            0xff52 => Some((0, -1)),
            0xff53 => Some((1, 0)),
            0xff54 => Some((0, 1)),
            _ => None,
        };
        if let Some(d) = dir {
            if shift {
                self.zoom_nudge(d)
            } else {
                self.zoom_move_cursor(d)
            }
            return;
        }
        match sym {
            0xff1b | 0x71 => self.zoom_fly(Landing::Home), // Escape, q
            0xff0d | 0xff8d => match self.zoom.as_ref().unwrap().cursor {
                Some(w) if self.clients.contains_key(&w) => self.zoom_fly(Landing::Focus(w)),
                _ => self.zoom_fly(Landing::Here),
            },
            0xff09 => {
                // Tab: next window
                let items = self.zoom_items();
                let z = self.zoom.as_mut().unwrap();
                if !items.is_empty() {
                    let i = z.cursor.and_then(|c| items.iter().position(|x| x.0 == c));
                    let n = items.len();
                    let j = match i {
                        Some(i) if shift => (i + n - 1) % n,
                        Some(i) => (i + 1) % n,
                        None => 0,
                    };
                    z.cursor = Some(items[j].0);
                    self.dirty_zoom = true;
                }
            }
            0x78 | 0xffff => {
                // x, Delete: close
                for w in self.zoom_targets() {
                    self.close(w);
                }
            }
            0x31..=0x39 => {
                let n = sym - 0x30;
                let wins = self.zoom_targets();
                if wins.is_empty() {
                    return;
                }
                if classic {
                    let s = self.zoom_snapshot();
                    self.zoom_push_undo(s);
                    for w in wins {
                        self.telemetry.tax("move");
                        self.move_to_ws(w, n as usize - 1);
                    }
                    self.dirty_zoom = true;
                } else {
                    self.zoom_send_district(&wins, n, true);
                }
            }
            0x2d | 0xffad => {
                let _ = self.zoom_step(-1, Some(self.zoom_center()));
            }
            0x3d | 0x2b | 0xffab => {
                let _ = self.zoom_step(1, Some(self.zoom_center()));
            }
            0x30 => {
                let _ = self.zoom_to(ZoomTo::Fit, true);
            }
            0x6f => self.zoom_fly(Landing::Home), // o (Mod+o toggles)
            0x7a | 0x75 if ctrl_or_mod || sym == 0x75 => self.zoom_undo(), // Mod+z / Ctrl+z / u
            0x73 if !classic => {
                // s: settle
                self.telemetry.tax("tectonic_settle");
                self.settle(&[]);
                self.dirty_zoom = true;
            }
            _ => {}
        }
    }

    fn zoom_center(&self) -> (f64, f64) {
        self.zoom.as_ref().map(|z| (z.size.0 as f64 / 2.0, z.size.1 as f64 / 2.0)).unwrap_or((0.0, 0.0))
    }

    /// A window went away: forget it.
    pub fn zoom_forget(&mut self, win: Window) {
        if let Some(z) = self.zoom.as_mut() {
            z.thumbs.remove(&win);
            z.sel.retain(|&w| w != win);
            z.ghost.remove(&win);
            if z.cursor == Some(win) {
                z.cursor = None;
            }
            if let Some(ZDrag::Move { wins, .. }) = &mut z.drag {
                wins.retain(|w| w.0 != win);
                if wins.is_empty() {
                    z.drag = None;
                }
            }
            if matches!(&z.drag, Some(ZDrag::Resize { win: w, .. }) if *w == win) {
                z.drag = None;
            }
            self.dirty_zoom = true;
        }
    }

    /// Touchpad pinch (XInput 2.4 gestures): `scale` is relative to where the pinch began.
    pub fn zoom_pinch(&mut self, phase: u8, scale: f64, root: (i32, i32)) {
        match phase {
            0 => self.pinch = Some(self.zoom_scale()),
            1 => {
                let Some(base) = self.pinch else { return };
                let s = (base * scale).min(1.0);
                if self.zoom.is_none() && s > 0.97 {
                    return;
                }
                if self.zoom.is_none() && self.open_zoom().is_err() {
                    return;
                }
                let z = self.zoom.as_ref().unwrap();
                let r = self.monitors[z.mon].rect;
                let p = ((root.0 - r.x) as f64, (root.1 - r.y) as f64);
                let s = s.max(self.min_zoom());
                let v = z.view.zoom_around(p.0, p.1, s);
                let z = self.zoom.as_mut().unwrap();
                z.anim = None;
                z.view = v;
                self.dirty_zoom = true;
            }
            _ => {
                if self.pinch.take().is_some() && self.zoom.is_some() {
                    if self.zoom_scale() > 0.95 {
                        self.zoom_fly(Landing::Here);
                    } else {
                        self.zoom_settled();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
    }

    #[test]
    fn transform_roundtrip() {
        let v = View { origin: (-300.0, 120.0), scale: 0.25 };
        let (sx, sy) = v.to_screen(500.0, -40.0);
        assert!(close(v.to_world(sx, sy), (500.0, -40.0)));
        assert_eq!(v.rect(&Rect::new(-300, 120, 400, 200)), Rect::new(0, 0, 100, 50));
        // tiny windows stay visible
        assert_eq!(v.rect(&Rect::new(-300, 120, 1, 1)).w, 2);
    }

    #[test]
    fn zoom_keeps_point_under_pointer() {
        let v = View { origin: (1000.0, 200.0), scale: 1.0 };
        let p = (640.0, 360.0);
        let before = v.to_world(p.0, p.1);
        let z = v.zoom_around(p.0, p.1, 0.2);
        assert!(close(z.to_world(p.0, p.1), before));
        assert_eq!(z.scale, 0.2);
        let back = z.zoom_around(p.0, p.1, 1.0);
        assert!(close(back.origin, v.origin));
    }

    #[test]
    fn fit_contains_and_centres() {
        let b = Rect::new(-2000, -500, 8000, 3000);
        let area = Rect::new(32, 60, 1856, 988);
        let v = View::fit(b, area, 0.9);
        let r = v.rect(&b);
        assert!(r.x >= area.x - 1 && r.y >= area.y - 1);
        assert!(r.x + r.w <= area.x + area.w + 1 && r.y + r.h <= area.y + area.h + 1);
        // centred along the axis with slack
        let slack_y = area.h - r.h;
        assert!(((r.y - area.y) - slack_y / 2).abs() <= 1, "{r:?}");
        // never bigger than max_scale
        assert_eq!(View::fit(Rect::new(0, 0, 10, 10), area, 0.9).scale, 0.9);
    }

    #[test]
    fn lerp_endpoints_and_fixed_point() {
        let a = View { origin: (0.0, 0.0), scale: 1.0 };
        let p = (300.0, 200.0);
        let b = a.zoom_around(p.0, p.1, 0.1);
        assert_eq!(View::lerp(&a, &b, 0.0, 1920.0, 1080.0), a);
        assert_eq!(View::lerp(&a, &b, 1.0, 1920.0, 1080.0), b);
        let mid = View::lerp(&a, &b, 0.5, 1920.0, 1080.0);
        assert!(mid.scale < 1.0 && mid.scale > 0.1);
        // the zoom point doesn't wander during the animation
        assert!(close(mid.to_world(p.0, p.1), a.to_world(p.0, p.1)));
        // pure pan
        let c = View { origin: (500.0, -100.0), scale: 1.0 };
        let m = View::lerp(&a, &c, 0.5, 1920.0, 1080.0);
        assert!(close(m.origin, (250.0, -50.0)));
    }

    #[test]
    fn hit_edges_and_resize() {
        let r = Rect::new(100, 100, 200, 100);
        assert_eq!(edges_at(&r, 101, 150, 6), 1);
        assert_eq!(edges_at(&r, 299, 199, 6), 2 | 8);
        assert_eq!(edges_at(&r, 200, 150, 6), 0);
        assert_eq!(edges_at(&r, 50, 50, 6), 0);
        assert_eq!(edges_at(&Rect::new(0, 0, 10, 10), 0, 0, 6), 0, "too small to have edges");
        let g = Rect::new(0, 0, 400, 300);
        assert_eq!(resize_edges(g, 2 | 8, 50, -20, 60, 40), Rect::new(0, 0, 450, 280));
        assert_eq!(resize_edges(g, 1 | 4, 30, 10, 60, 40), Rect::new(30, 10, 370, 290));
        assert_eq!(resize_edges(g, 1, 1000, 0, 60, 40), Rect::new(340, 0, 60, 300));
    }

    #[test]
    fn tiles_form_a_grid() {
        assert_eq!(tile_cell(0, 9), (0, 0));
        assert_eq!(tile_cell(4, 9), (1, 1));
        assert_eq!(tile_cell(8, 9), (2, 2));
        assert_eq!(tile_cell(3, 4), (1, 1));
        assert_eq!(tile_cell(0, 1), (0, 0));
    }
}
