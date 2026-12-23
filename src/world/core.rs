//! Tectonic mode inside the window manager core: placement, settling,
//! camera moves, drags, arrangement, mode switching and persistence.

use std::time::{Duration, Instant};

use x11rb::NONE;
use x11rb::protocol::xproto::*;
use x11rb::wrapper::ConnectionExt as _;

use super::anim::Tween;
use super::tectonic::{self, Params, Plate};
use crate::layout::Rect;
use crate::wm::{Arg, Client, Core, Drag, DragKind};

fn dist2(a: (i32, i32), b: (i32, i32)) -> i64 {
    ((a.0 - b.0) as i64).pow(2) + ((a.1 - b.1) as i64).pow(2)
}

impl Core {
    pub fn tectonic(&self) -> bool {
        self.cfg.mode == crate::config::Mode::Tectonic
    }

    pub fn anim_dur(&self) -> Duration {
        Duration::from_millis(self.cfg.tectonic.animation_ms)
    }

    /// A plate that takes part in collisions.
    pub fn is_solid(c: &Client) -> bool {
        !c.floating && !c.fullscreen && !c.pinned && c.world.w > 0
    }

    fn outer(&self, inner: Rect) -> Rect {
        let b = 2 * self.cfg.border_width as i32;
        Rect::new(inner.x, inner.y, inner.w + b, inner.h + b)
    }

    // ------------------------------------------------------------------
    // Coordinates

    /// Work area of monitor `mi` in world space, where the camera is headed.
    pub fn viewport(&self, mi: usize) -> Rect {
        let a = self.work_area(mi);
        let (cx, cy) = self.world.camera.target_i();
        Rect::new(a.x + cx, a.y + cy, a.w, a.h)
    }

    /// Outer screen rect of a client once the camera has arrived.
    pub fn world_screen_rect(&self, c: &Client) -> Rect {
        if c.pinned {
            return self.outer(c.float_geom);
        }
        let (cx, cy) = self.world.camera.target_i();
        Rect::new(c.world.x - cx, c.world.y - cy, c.world.w, c.world.h)
    }

    /// The monitor showing most of `win`, if any of it is on screen.
    pub fn world_monitor(&self, win: Window) -> Option<usize> {
        let c = self.clients.get(&win)?;
        if c.fullscreen {
            return Some(c.fs_mon.min(self.monitors.len().checked_sub(1)?));
        }
        let r = self.world_screen_rect(c);
        let (i, area) =
            (0..self.monitors.len()).map(|i| (i, self.monitors[i].rect.intersect_area(&r))).max_by_key(|x| x.1)?;
        (area > 0).then_some(i)
    }

    pub fn on_screen(&self, win: Window) -> bool {
        self.clients.get(&win).is_some_and(|c| c.fullscreen) || self.world_monitor(win).is_some()
    }

    fn nearest_to_center(&self, on_screen_only: bool) -> Option<Window> {
        let center = self.viewport(self.mon).center();
        self.clients
            .values()
            .filter(|c| !c.pinned && !c.fullscreen && c.world.w > 0 && (!on_screen_only || self.on_screen(c.win)))
            .min_by_key(|c| (dist2(c.world.center(), center), c.win))
            .map(|c| c.win)
    }

    /// The window on a monitor that had the focus last, or any on it.
    pub fn last_focused_on(&self, mi: usize) -> Option<Window> {
        let ws = self.workspaces.first()?;
        let here = |w: &Window| {
            self.world_monitor(*w) == Some(mi) && self.clients.get(w).is_some_and(|c| !c.pinned) && self.is_visible(*w)
        };
        ws.history.iter().rev().copied().find(here).or_else(|| ws.clients.iter().copied().find(here))
    }

    /// What to focus when nothing in particular is asked for.
    pub fn world_fallback_focus(&self) -> Option<Window> {
        let ws = self.workspaces.first()?;
        self.last_focused_on(self.mon)
            .or_else(|| ws.history.iter().rev().copied().find(|&w| self.on_screen(w)))
            .or_else(|| self.nearest_to_center(true))
            .or_else(|| ws.history.last().copied())
            .or_else(|| ws.clients.first().copied())
    }

    // ------------------------------------------------------------------
    // Placement and settling

    /// Gives a new window its spot in the world: a free space inside `vp`
    /// (default: the current viewport) if there is one, else the middle of
    /// it, pushing the neighbours aside. Dialogs float above their parent.
    pub fn place_new(&mut self, win: Window, requested: Rect, vp: Option<Rect>) {
        let tc = self.cfg.tectonic.clone();
        let here = vp.is_none();
        let vp = vp.unwrap_or_else(|| self.viewport(self.mon));
        let (cx, cy) = self.world.camera.target_i();
        let Some(c) = self.clients.get(&win) else { return };
        let floating = c.floating;
        let parent = c.transient_for.and_then(|t| self.clients.get(&t)).filter(|p| !p.pinned && p.world.w > 0);
        let parent = parent.map(|p| p.world);
        let o = self.outer(requested);
        let (mut w, mut h) = (o.w, o.h);
        if !floating {
            w = w.max(tc.min_width);
            h = h.max(tc.min_height);
        }
        let w = w.min((vp.w - 2 * tc.gap).max(1));
        let h = h.min((vp.h - 2 * tc.gap).max(1));
        let centered = Rect::new(vp.x + (vp.w - w) / 2, vp.y + (vp.h - h) / 2, w, h);
        let rect = if floating {
            let asked = !(requested.x == 0 && requested.y == 0)
                && self.monitors.iter().any(|m| m.rect.contains(o.x + o.w / 2, o.y + o.h / 2));
            match parent {
                Some(p) => Rect::new(p.x + (p.w - w) / 2, p.y + (p.h - h) / 2, w, h),
                None if asked => Rect::new(o.x + cx, o.y + cy, w, h),
                None => centered,
            }
        } else {
            let taken: Vec<Rect> =
                self.clients.values().filter(|o| o.win != win && Self::is_solid(o)).map(|o| o.world).collect();
            let inside = tectonic::find_free_spot(&taken, w, h, vp, tc.gap);
            // Full view: "push" makes room in the middle; "free" takes the
            // nearest spot just past the edge (searching the 3×3 views around).
            let around = Rect::new(vp.x - vp.w, vp.y - vp.h, 3 * vp.w, 3 * vp.h);
            inside
                .or_else(|| {
                    (!tc.spawn_push)
                        .then(|| tectonic::find_free_spot_near(&taken, w, h, around, vp.center(), tc.gap))
                        .flatten()
                })
                .unwrap_or(centered)
        };
        let Some(c) = self.clients.get_mut(&win) else { return };
        c.world = rect;
        c.slide = None;
        if Self::is_solid(c) {
            self.settle(&[win]);
        }
        if self.started && here {
            self.reveal(win, false);
        }
    }

    /// Runs the solver. `anchors` stay put; everything else may be pushed.
    /// Moved windows slide to their new spot. Returns how many moved.
    pub fn settle(&mut self, anchors: &[Window]) -> usize {
        if !self.tectonic() {
            return 0;
        }
        let tc = &self.cfg.tectonic;
        let params = Params { gap: tc.gap, iterations: tc.iterations };
        let radius = tc.push_radius;
        let anchor_rects: Vec<Rect> = anchors.iter().filter_map(|w| self.clients.get(w)).map(|c| c.world).collect();
        let mut plates: Vec<Plate> = self
            .clients
            .values()
            .filter(|c| Self::is_solid(c))
            .map(|c| {
                // the "soft plates" guardrail: far-away windows don't feel a local push
                let far = radius > 0
                    && !anchor_rects.is_empty()
                    && anchor_rects.iter().all(|a| tectonic::rect_distance(a, &c.world) > radius);
                Plate { id: c.win, rect: c.world, fixed: anchors.contains(&c.win) || far }
            })
            .collect();
        tectonic::solve(&mut plates, &params);

        let now = Instant::now();
        let dur = self.anim_dur();
        let mut moved = 0;
        for p in plates {
            let Some(c) = self.clients.get_mut(&p.id) else { continue };
            if c.world == p.rect {
                continue;
            }
            let from = c.slide.map(|t| t.at(now)).unwrap_or((c.world.x as f64, c.world.y as f64));
            let dist = ((p.rect.x - c.world.x).abs() + (p.rect.y - c.world.y).abs()) as u64;
            c.world = p.rect;
            c.slide = (!dur.is_zero()).then(|| Tween::new(from, (p.rect.x as f64, p.rect.y as f64), dur, now));
            moved += 1;
            self.telemetry.shift(p.id, dist);
            self.save_state(&self.clients[&p.id]);
            self.emit("geometry_change", vec![Arg::Client(p.id)]);
        }
        if moved > 0 {
            self.dirty_layout = true;
            self.dirty_bar = true;
        }
        moved
    }

    /// Lua `set_world_geometry` / `nudge`: moves a window in the world and
    /// lets its neighbours make room.
    pub fn set_world_rect(&mut self, win: Window, r: Rect, settle: bool) {
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.world == r {
            return;
        }
        c.world = Rect::new(r.x, r.y, r.w.max(1), r.h.max(1));
        c.slide = None;
        let solid = Self::is_solid(c);
        self.save_state(&self.clients[&win]);
        self.emit("geometry_change", vec![Arg::Client(win)]);
        self.dirty_layout = true;
        self.dirty_bar = true;
        if settle && solid {
            self.settle(&[win]);
        }
    }

    pub fn set_pinned(&mut self, win: Window, pin: bool) {
        let tectonic = self.tectonic();
        let (cx, cy) = self.world.camera.target_i();
        let b = 2 * self.cfg.border_width as i32;
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.pinned == pin {
            return;
        }
        if tectonic && pin {
            let r = c.world;
            c.float_geom = Rect::new(r.x - cx, r.y - cy, r.w - b, r.h - b);
        } else if tectonic {
            let g = c.float_geom;
            c.world = Rect::new(g.x + cx, g.y + cy, g.w + b, g.h + b);
        }
        c.pinned = pin;
        c.slide = None;
        self.save_state(&self.clients[&win]);
        self.dirty_layout = true;
        if tectonic && !pin {
            self.settle(&[win]);
        }
    }

    // ------------------------------------------------------------------
    // Camera

    pub fn move_camera(&mut self, x: f64, y: f64, user: bool) {
        let dur = self.anim_dur();
        self.world.camera.go((x, y), dur, Instant::now());
        self.world.at_bookmark = None;
        self.pan_user = user;
        self.pan_pending = true;
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.emit("camera_move", vec![Arg::Int(x.round() as i64), Arg::Int(y.round() as i64)]);
    }

    pub fn pan_by(&mut self, dx: f64, dy: f64) {
        let (x, y) = self.world.camera.target;
        self.move_camera(x + dx, y + dy, true);
    }

    /// How far the camera (from its target) must pan so all of `win` is in
    /// the work area of the monitor that shows most of it; (0, 0) if it is.
    pub fn reveal_delta(&self, win: Window) -> Option<(i32, i32)> {
        let c = self.clients.get(&win)?;
        if c.pinned || c.fullscreen || c.world.w == 0 {
            return None;
        }
        let r = self.world_screen_rect(c);
        let a = self.work_area(self.world_monitor(win).unwrap_or(self.mon));
        let m = self.cfg.tectonic.gap.min(a.w / 8).min(a.h / 8);
        let a = Rect::new(a.x + m, a.y + m, a.w - 2 * m, a.h - 2 * m);
        let fit = |pos: i32, len: i32, start: i32, alen: i32| {
            if len > alen || pos < start {
                pos - start
            } else if pos + len > start + alen {
                pos + len - start - alen
            } else {
                0
            }
        };
        Some((fit(r.x, r.w, a.x, a.w), fit(r.y, r.h, a.y, a.h)))
    }

    /// Pans the minimum distance that brings all of `win` into the work
    /// area of the monitor that shows most of it. `explicit`: the user asked
    /// for this window (switcher, click, keyboard), which counts for rescues.
    pub fn reveal(&mut self, win: Window, explicit: bool) -> bool {
        if !self.tectonic() {
            return false;
        }
        let Some((dx, dy)) = self.reveal_delta(win) else { return false };
        if dx == 0 && dy == 0 {
            return false;
        }
        if explicit {
            self.telemetry.rescue_check(win);
        }
        let (x, y) = self.world.camera.target;
        self.move_camera(x + dx as f64, y + dy as f64, false);
        true
    }

    pub fn focus_and_reveal(&mut self, win: Window) {
        self.focus(Some(win));
        if self.focused == Some(win) {
            self.reveal(win, true);
        }
    }

    pub fn bookmark_save(&mut self, n: u32, name: Option<String>) {
        let (x, y) = self.world.camera.target_i();
        let name = name.or_else(|| self.world.bookmarks.get(&n).map(|b| b.name.clone())).unwrap_or_default();
        self.world.bookmarks.insert(n, super::space::Bookmark { x, y, name });
        self.world.at_bookmark = Some(n);
        self.dirty_bar = true;
    }

    pub fn bookmark_jump(&mut self, n: u32) -> bool {
        let Some(b) = self.world.bookmarks.get(&n).cloned() else { return false };
        self.move_camera(b.x as f64, b.y as f64, true);
        self.world.at_bookmark = Some(n);
        self.telemetry.tax("jump");
        true
    }

    pub fn animating(&self) -> bool {
        if self.zoom_animating() {
            return true;
        }
        if !self.tectonic() {
            return false;
        }
        let now = Instant::now();
        self.world.camera.animating(now) || self.clients.values().any(|c| c.slide.is_some_and(|t| !t.done(now)))
    }

    /// Called once per main-loop turn: keeps frames coming while something
    /// glides, and refocuses once the camera has landed.
    pub fn tick_animation(&mut self) {
        self.zoom_tick();
        if !self.tectonic() {
            return;
        }
        if self.animating() {
            self.dirty_layout = true;
            if self.zoom.is_some() {
                self.dirty_zoom = true;
            }
            return;
        }
        let mut finished = self.world.camera.tween.take().is_some();
        for c in self.clients.values_mut() {
            finished |= c.slide.take().is_some();
        }
        if finished {
            self.dirty_layout = true;
            if self.zoom.is_some() {
                self.dirty_zoom = true;
            }
        }
        if self.pan_pending && self.drag.is_none() {
            self.pan_pending = false;
            self.after_pan();
        }
    }

    /// EnterNotify is ignored while the camera moves. When it lands: after a
    /// user pan, focus the window under the pointer (if focus follows the
    /// mouse); in any case, don't leave focus on a window that is off-screen.
    fn after_pan(&mut self) {
        if self.menu.is_some() || self.zoom.is_some() {
            return;
        }
        let user = std::mem::take(&mut self.pan_user);
        if user
            && self.cfg.focus_follows_mouse
            && let Some(w) = self.client_under_pointer()
        {
            self.focus(Some(w));
            return;
        }
        if !self.focused.is_some_and(|f| self.on_screen(f) || self.clients.get(&f).is_some_and(|c| c.pinned))
            && let Some(w) = self.nearest_to_center(true)
        {
            self.focus(Some(w));
        }
    }

    fn client_under_pointer(&self) -> Option<Window> {
        let r = self.conn.query_pointer(self.root).ok()?.reply().ok()?;
        (r.child != NONE && self.clients.contains_key(&r.child)).then_some(r.child)
    }

    // ------------------------------------------------------------------
    // Drags

    fn grab_drag_pointer(&self) {
        let _ = self.conn.grab_pointer(
            false,
            self.root,
            EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            NONE,
            self.cursor,
            x11rb::CURRENT_TIME,
        );
    }

    pub fn start_pan(&mut self, x: i32, y: i32) {
        if !self.tectonic() {
            return;
        }
        self.grab_drag_pointer();
        let cam = self.world.camera.shown(Instant::now());
        self.world.camera.tween = None;
        self.drag = Some(Drag { win: NONE, kind: DragKind::Pan, start: (x, y), geom: Rect::default(), cam });
    }

    pub fn start_world_drag(&mut self, win: Window, kind: DragKind, x: i32, y: i32) {
        let bw = self.cfg.border_width as i32;
        let Some(c) = self.clients.get_mut(&win) else { return };
        if c.fullscreen {
            return;
        }
        c.slide = None;
        self.world.camera.tween = None;
        let c = &self.clients[&win];
        let geom = c.world;
        let sr = self.world_screen_rect(c);
        let start = if kind == DragKind::Resize {
            let (iw, ih) = (geom.w - 2 * bw, geom.h - 2 * bw);
            let _ = self.conn.warp_pointer(NONE, win, 0, 0, 0, 0, iw as i16, ih as i16);
            (sr.x + bw + iw, sr.y + bw + ih)
        } else {
            (x, y)
        };
        self.grab_drag_pointer();
        self.drag = Some(Drag { win, kind, start, geom, cam: (0.0, 0.0) });
        self.focus(Some(win));
    }

    pub fn world_drag_motion(&mut self, x: i32, y: i32) {
        let Some(d) = &self.drag else { return };
        let (dx, dy) = (x - d.start.0, y - d.start.1);
        let (win, kind, mut g) = (d.win, d.kind, d.geom);
        match kind {
            DragKind::Pan => {
                let to = (d.cam.0 - dx as f64, d.cam.1 - dy as f64);
                self.world.camera.go(to, Duration::ZERO, Instant::now());
                self.world.at_bookmark = None;
                self.dirty_layout = true;
                self.dirty_bar = true;
            }
            DragKind::Move | DragKind::Resize => {
                if kind == DragKind::Move {
                    g.x += dx;
                    g.y += dy;
                } else {
                    g.w = (g.w + dx).max(60);
                    g.h = (g.h + dy).max(40);
                }
                let Some(c) = self.clients.get_mut(&win) else { return };
                c.world = g;
                let sr = self.world_screen_rect(&self.clients[&win]);
                self.configure(win, sr, self.cfg.border_width);
            }
        }
    }

    /// Mouse released: the dragged window becomes the anchor and the city settles around it.
    pub fn finish_world_drag(&mut self, d: Drag) {
        match d.kind {
            DragKind::Pan => {
                self.telemetry.tax("pan");
                self.pan_user = true;
                self.pan_pending = false;
                self.after_pan();
                self.emit("camera_move", {
                    let (x, y) = self.world.camera.target_i();
                    vec![Arg::Int(x as i64), Arg::Int(y as i64)]
                });
            }
            kind => {
                self.commit_world_edit(d.win, d.geom, kind, true);
            }
        }
    }

    /// A move or resize the user made (drag, or the zoom view) is done:
    /// count it, save it, and let the city settle around it (`settle`).
    /// `before` is the rect the window had when it started. Returns whether
    /// anything changed.
    pub fn commit_world_edit(&mut self, win: Window, before: Rect, kind: DragKind, settle: bool) -> bool {
        let Some(c) = self.clients.get(&win) else { return false };
        let changed = if c.pinned { c.float_geom != before } else { c.world != before };
        if !changed {
            return false;
        }
        self.telemetry.tax(if kind == DragKind::Resize { "resize" } else { "move" });
        self.telemetry.rescue_check(win);
        let solid = Self::is_solid(c);
        self.save_state(c);
        self.emit("geometry_change", vec![Arg::Client(win)]);
        self.dirty_layout = true;
        if solid && settle {
            self.settle(&[win]);
        }
        true
    }

    pub fn world_configure_request(&mut self, e: &ConfigureRequestEvent) {
        let b = 2 * self.cfg.border_width as i32;
        let (cx, cy) = self.world.camera.target_i();
        // A plate never needs more than the screen: games ask for all of it just
        // before going fullscreen, which would push every neighbour away.
        let vp = self.viewport(self.world_monitor(e.window).unwrap_or(self.mon));
        let gap = self.cfg.tectonic.gap;
        let most = ((vp.w - 2 * gap).max(1), (vp.h - 2 * gap).max(1));
        let Some(c) = self.clients.get_mut(&e.window) else { return };
        if c.fullscreen {
            return;
        }
        let m = e.value_mask;
        if c.pinned {
            let g = &mut c.float_geom;
            if m.contains(ConfigWindow::X) {
                g.x = e.x as i32;
            }
            if m.contains(ConfigWindow::Y) {
                g.y = e.y as i32;
            }
            if m.contains(ConfigWindow::WIDTH) {
                g.w = e.width as i32;
            }
            if m.contains(ConfigWindow::HEIGHT) {
                g.h = e.height as i32;
            }
            self.dirty_layout = true;
            return;
        }
        // Solid plates are positioned by the world; floating ones may move themselves.
        let mut r = c.world;
        if c.floating {
            if m.contains(ConfigWindow::X) {
                r.x = e.x as i32 + cx;
            }
            if m.contains(ConfigWindow::Y) {
                r.y = e.y as i32 + cy;
            }
        }
        if m.contains(ConfigWindow::WIDTH) {
            r.w = e.width as i32 + b;
        }
        if m.contains(ConfigWindow::HEIGHT) {
            r.h = e.height as i32 + b;
        }
        if !c.floating {
            // (one the user made larger may stay so)
            r.w = r.w.min(most.0.max(c.world.w));
            r.h = r.h.min(most.1.max(c.world.h));
        }
        if r == c.world {
            return;
        }
        let resized = r.w != c.world.w || r.h != c.world.h;
        c.world = r;
        c.slide = None;
        let solid = Self::is_solid(c);
        self.dirty_layout = true;
        if solid && resized {
            self.settle(&[e.window]);
        }
    }

    // ------------------------------------------------------------------
    // Arrangement

    /// Positions every window from its world rect and the camera, and restacks:
    /// plates < bars < floating (focused last) < pinned < fullscreen < popups < overview < menu
    /// (see fullscreen.rs for which fullscreen windows are in front).
    pub fn apply_world(&mut self) {
        let now = Instant::now();
        let (cx, cy) = self.world.camera.offset(now);
        let bw = self.cfg.border_width;
        let order: Vec<Window> = self.workspaces.iter().flat_map(|w| w.clients.iter().copied()).collect();
        let (mut solids, mut floats, mut pinned, mut fulls) = (vec![], vec![], vec![], vec![]);
        for w in order {
            let Some(c) = self.clients.get(&w) else { continue };
            if c.fullscreen {
                fulls.push(w);
                if let Some(m) = self.world_monitor(w).and_then(|mi| self.monitors.get(mi)) {
                    let r = m.rect;
                    self.configure(w, r, 0);
                }
            } else if c.pinned {
                let r = self.outer(c.float_geom);
                self.configure(w, r, bw);
                pinned.push(w);
            } else {
                let (x, y) = match c.slide {
                    Some(t) if !t.done(now) => {
                        let (x, y) = t.at(now);
                        (x.round() as i32, y.round() as i32)
                    }
                    _ => (c.world.x, c.world.y),
                };
                let r = Rect::new(x - cx, y - cy, c.world.w, c.world.h);
                if c.floating {
                    floats.push(w)
                } else {
                    solids.push(w)
                }
                self.configure(w, r, bw);
            }
        }
        if let Some(f) = self.focused
            && floats.contains(&f)
        {
            floats.retain(|&w| w != f);
            floats.push(f);
        }
        let bars: Vec<Window> = self.monitors.iter().map(|m| m.bar).filter(|&b| b != NONE).collect();
        let overlays = self
            .notify_windows()
            .into_iter()
            .chain(self.zoom.as_ref().map(|o| o.win))
            .chain(self.menu.as_ref().map(|m| m.win));
        floats.append(&mut pinned);
        let (back, top) = self.stack_fullscreen(fulls, &mut floats);
        let base: Vec<Window> = back.into_iter().chain(solids).chain(bars).chain(floats).chain(top).collect();
        let stack: Vec<Window> = self.apply_above_below(base).into_iter().chain(overlays).collect();
        // Restacking every animation frame would be wasted requests.
        if stack != self.last_stack {
            for &w in &stack {
                let _ = self.conn.configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            }
            self.last_stack = stack;
        }
        self.update_hidden();
        self.update_workarea();
    }

    // ------------------------------------------------------------------
    // Mode switching and persistence

    /// Where old workspace `k` lives in the world: one screen-width "district" per workspace, eastwards.
    pub fn district(&self, k: usize) -> (i32, i32) {
        ((k as i32) * (self.screen_w + 4 * self.cfg.tectonic.gap), 0)
    }

    fn district_viewport(&self, k: usize) -> Rect {
        let a = self.work_area(self.mon);
        let (x, y) = self.district(k);
        Rect::new(a.x + x, a.y + y, a.w, a.h)
    }

    /// A window from classic mode (restart, or mode switch) arrives in its old workspace's district.
    pub fn place_from_workspace(&mut self, win: Window, requested: Rect, ws: usize) {
        let vp = self.district_viewport(ws);
        self.place_new(win, requested, Some(vp));
        self.ensure_district_bookmark(ws);
    }

    fn ensure_district_bookmark(&mut self, ws: usize) {
        let n = ws as u32 + 1;
        if ws < 9 && !self.world.bookmarks.contains_key(&n) {
            let (x, y) = self.district(ws);
            let name = self.workspaces.get(ws).map(|w| w.name.clone()).unwrap_or_default();
            self.world.bookmarks.insert(n, super::space::Bookmark { x, y, name });
        }
    }

    /// Applies a `de.config{ mode = ... }` change at runtime. Going tectonic,
    /// workspace n becomes district n (bookmark n); visible windows keep their
    /// spot on the glass.
    pub fn switch_mode(&mut self) {
        self.sync_telemetry();
        self.telemetry.muted = true;
        self.dirty_grabs = true; // click grabs differ between the modes
        self.last_stack.clear();
        self.close_zoom_now();
        if self.tectonic() {
            let cur = self.monitors.get(self.mon).map(|m| m.ws).unwrap_or(0);
            let shown: Vec<(usize, usize)> = self.monitors.iter().enumerate().map(|(i, m)| (m.ws, i)).collect();
            let (mut all, mut hist) = (vec![], vec![]);
            let mut origin: Vec<(Window, usize)> = vec![];
            for (k, ws) in self.workspaces.iter_mut().enumerate() {
                origin.extend(ws.clients.iter().map(|&w| (w, k)));
                all.append(&mut ws.clients);
                hist.append(&mut ws.history);
            }
            self.workspaces[0].clients = all;
            self.workspaces[0].history = hist;
            let (dx, dy) = self.district(cur);
            self.world.camera = super::space::Camera { target: (dx as f64, dy as f64), tween: None };
            let mut later = vec![];
            for (w, k) in origin {
                let visible = shown.iter().any(|&(ws, _)| ws == k);
                let Some(c) = self.clients.get_mut(&w) else { continue };
                c.ws = 0;
                c.slide = None;
                if visible && !c.pinned {
                    let (ox, oy) = (k as i32 * (self.screen_w + 4 * self.cfg.tectonic.gap), 0);
                    let b = 2 * c.border as i32;
                    let g = if c.floating { c.float_geom } else { c.geom };
                    c.world = Rect::new(g.x + ox, g.y + oy, g.w + b, g.h + b);
                } else {
                    c.world = Rect::default();
                    later.push((w, k));
                }
            }
            let mut used: Vec<usize> = vec![];
            used.extend(shown.iter().map(|&(ws, _)| ws));
            used.extend(later.iter().map(|l| l.1));
            for k in used {
                self.ensure_district_bookmark(k);
            }
            for (w, k) in later {
                let g = self.clients[&w].geom;
                self.place_from_workspace(w, Rect::new(0, 0, g.w, g.h), k);
            }
            self.settle(&[]);
        } else {
            self.spread_to_workspaces();
        }
        self.telemetry.muted = false;
        // Going classic: each window is in its district's workspace (#18) and the layouts take over.
        let wins: Vec<Window> = self.clients.keys().copied().collect();
        for w in wins {
            self.save_state(&self.clients[&w]);
        }
        self.sync_telemetry();
        self.dirty_layout = true;
        self.dirty_bar = true;
        self.update_desktop_props();
        let f = self.focused;
        self.focus(f);
    }

    /// Going classic (#18): each window goes to the workspace of the district
    /// (bookmark n = workspace n) it sits in, the reverse of what going
    /// tectonic does; the monitor shows the district the camera is at.
    fn spread_to_workspaces(&mut self) {
        let a = self.work_area(self.mon);
        let n_ws = self.workspaces.len().min(9);
        let districts: Vec<(usize, Rect)> = self
            .world
            .bookmarks
            .iter()
            .filter(|(n, _)| (1..=n_ws as u32).contains(n))
            .map(|(n, b)| (*n as usize - 1, Rect::new(b.x + a.x, b.y + a.y, a.w, a.h)))
            .collect();
        let here = match self.world.at_bookmark {
            Some(n) if (1..=n_ws as u32).contains(&n) => n as usize - 1,
            _ => {
                let vp = self.viewport(self.mon);
                district_of(vp, &districts).unwrap_or(0)
            }
        };
        let wins: Vec<(Window, Rect)> = self
            .workspaces
            .iter()
            .flat_map(|w| w.clients.iter())
            .filter_map(|w| self.clients.get(w).map(|c| (*w, c.world)))
            .collect();
        let target: std::collections::HashMap<Window, usize> = wins
            .iter()
            .map(|&(w, r)| {
                let pinned = self.clients.get(&w).is_some_and(|c| c.pinned || c.fullscreen);
                // pinned windows are on the glass: they belong where you are looking
                let k = if r.w <= 0 || pinned { here } else { district_of(r, &districts).unwrap_or(0) };
                (w, k)
            })
            .collect();
        let mut lists = vec![(vec![], vec![]); self.workspaces.len()];
        for ws in &self.workspaces {
            for w in &ws.clients {
                lists[target.get(w).copied().unwrap_or(0)].0.push(*w);
            }
            for w in &ws.history {
                lists[target.get(w).copied().unwrap_or(0)].1.push(*w);
            }
        }
        for (k, (clients, history)) in lists.into_iter().enumerate() {
            self.workspaces[k].clients = clients;
            self.workspaces[k].history = history;
        }
        for (w, k) in target {
            if let Some(c) = self.clients.get_mut(&w) {
                c.ws = k;
            }
        }
        // show the camera's district here, without two monitors on one workspace
        let mi = self.mon;
        let old = self.monitors[mi].ws;
        if let Some(o) = self.monitors.iter().position(|m| m.ws == here)
            && o != mi
        {
            self.monitors[o].ws = old;
        }
        self.monitors[mi].ws = here;
    }

    pub fn sync_telemetry(&mut self) {
        let path = self.cfg.telemetry_file.clone();
        let was = self.telemetry.recording();
        if let Err(e) = self.telemetry.sync(self.cfg.telemetry, path.as_deref(), self.cfg.mode.name()) {
            self.report_error(e);
        } else if !was && self.telemetry.recording() {
            let p = path.unwrap_or_else(|| crate::telemetry::default_path().display().to_string());
            self.notice(format!("telemetry on: recording focus changes (window ids only) to {p}"));
        }
    }

    /// Saves the camera, bookmarks and every window's world rect to X
    /// properties, so `de.restart()` (an exec of the new binary) keeps the city.
    pub fn persist_world(&self) {
        let s = self.world.serialize();
        let _ = self.conn.change_property8(
            PropMode::REPLACE,
            self.root,
            self.atoms._MLCDE_WORLD,
            self.atoms.UTF8_STRING,
            s.as_bytes(),
        );
        for c in self.clients.values() {
            self.save_state(c);
        }
    }

    pub fn restore_world(&mut self) {
        let s = self.text_prop(self.root, self.atoms._MLCDE_WORLD);
        if !s.is_empty() {
            self.world.deserialize(&s);
        }
    }
}

/// The district (workspace index) a rect belongs to: the one whose viewport
/// it overlaps most, else the nearest whose viewport is within half a screen
/// of its centre, else None.
pub fn district_of(r: Rect, districts: &[(usize, Rect)]) -> Option<usize> {
    let best = districts
        .iter()
        .map(|&(k, vp)| (k, vp.intersect_area(&r)))
        .filter(|&(_, a)| a > 0)
        .max_by_key(|&(k, a)| (a, std::cmp::Reverse(k)));
    if let Some((k, _)) = best {
        return Some(k);
    }
    let (cx, cy) = r.center();
    districts
        .iter()
        .map(|&(k, vp)| {
            let dx = (vp.x - cx).max(cx - (vp.x + vp.w)).max(0) as i64;
            let dy = (vp.y - cy).max(cy - (vp.y + vp.h)).max(0) as i64;
            (k, dx * dx + dy * dy, vp)
        })
        .filter(|&(_, d2, vp)| {
            let lim = (vp.w.min(vp.h) / 2) as i64;
            d2 <= lim * lim
        })
        .min_by_key(|&(k, d2, _)| (d2, k))
        .map(|(k, _, _)| k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_go_to_their_district() {
        // districts 1 and 2 side by side, 3 below; screens of 1000x600
        let d =
            [(0, Rect::new(0, 0, 1000, 600)), (1, Rect::new(1100, 0, 1000, 600)), (2, Rect::new(0, 2000, 1000, 600))];
        assert_eq!(district_of(Rect::new(100, 100, 300, 200), &d), Some(0));
        assert_eq!(district_of(Rect::new(1200, 50, 300, 200), &d), Some(1));
        // straddling: most overlap wins
        assert_eq!(district_of(Rect::new(900, 0, 400, 300), &d), Some(1));
        // in the gap, near district 3
        assert_eq!(district_of(Rect::new(100, 2650, 200, 100), &d), Some(2));
        // far from everything
        assert_eq!(district_of(Rect::new(9000, 9000, 100, 100), &d), None);
        assert_eq!(district_of(Rect::new(0, 0, 10, 10), &[]), None);
    }
}
