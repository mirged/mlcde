//! "Satellite map": a fullscreen overlay with a wireframe of the whole world.
//! No compositor needed: it's plain rectangles and labels drawn into one
//! window. Click a window to fly there, click empty space to centre the
//! camera on that spot; any key or the right button closes it.

use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;

use crate::draw::Canvas;
use crate::layout::Rect;
use crate::wm::Core;

pub struct Overview {
    pub win: Window,
    pub mon: usize,
    /// World point shown at the canvas origin, and pixels per world unit.
    origin: (f64, f64),
    scale: f64,
    /// Window hit boxes in canvas coordinates, topmost last.
    hits: Vec<(Rect, Window)>,
}

impl Overview {
    fn to_world(&self, x: i32, y: i32) -> (f64, f64) {
        (self.origin.0 + x as f64 / self.scale, self.origin.1 + y as f64 / self.scale)
    }
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 0xff) as f32, ((b >> s) & 0xff) as f32);
        ((x + (y - x) * t).round() as u32) << s
    };
    ch(16) | ch(8) | ch(0)
}

impl Core {
    pub fn toggle_overview(&mut self) -> Result<(), String> {
        if self.overview.is_some() {
            self.close_overview();
            return Ok(());
        }
        if !self.tectonic() {
            return Err("the satellite map needs mode = \"tectonic\"".into());
        }
        let mi = self.mon;
        let r = self.monitors[mi].rect;
        let win = self.conn.generate_id().map_err(|e| e.to_string())?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(self.cfg.colors.bar_bg)
            .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS | EventMask::KEY_PRESS)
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
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.overview = Some(Overview { win, mon: mi, origin: (0.0, 0.0), scale: 1.0, hits: vec![] });
        self.last_stack.clear();
        self.dirty_layout = true;
        self.draw_overview();
        Ok(())
    }

    pub fn close_overview(&mut self) {
        if let Some(o) = self.overview.take() {
            let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
            let _ = self.conn.destroy_window(o.win);
            self.last_stack.clear();
            self.dirty_layout = true;
            let f = self.focused;
            self.focus(f);
        }
    }

    pub fn draw_overview(&mut self) {
        let Some(mi) = self.overview.as_ref().map(|o| o.mon) else { return };
        let r = self.monitors[mi].rect;
        let (cw, ch) = (r.w.max(1), r.h.max(1));
        let col = self.cfg.colors.clone();
        let header = self.font.height + 16;

        // Everything worth showing: all windows in the world plus what each monitor sees.
        let views: Vec<Rect> = (0..self.monitors.len())
            .map(|i| {
                let m = self.monitors[i].rect;
                let (x, y) = self.world.camera.target_i();
                Rect::new(m.x + x, m.y + y, m.w, m.h)
            })
            .collect();
        let mut wins: Vec<(Window, Rect)> = self
            .workspaces
            .iter()
            .flat_map(|w| w.clients.iter())
            .filter_map(|w| self.clients.get(w))
            .filter(|c| !c.pinned && !c.fullscreen && c.world.w > 0)
            .map(|c| (c.win, c.world))
            .collect();
        // floating windows on top
        wins.sort_by_key(|(w, _)| self.clients[w].floating);
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for b in views.iter().chain(wins.iter().map(|(_, r)| r)) {
            x0 = x0.min(b.x);
            y0 = y0.min(b.y);
            x1 = x1.max(b.x + b.w);
            y1 = y1.max(b.y + b.h);
        }
        let margin = 32;
        let (aw, ah) = ((cw - 2 * margin).max(1) as f64, (ch - header - 2 * margin).max(1) as f64);
        let (bw, bh) = ((x1 - x0).max(1) as f64, (y1 - y0).max(1) as f64);
        let scale = (aw / bw).min(ah / bh).min(0.5);
        let ox = x0 as f64 - (margin as f64 + (aw - bw * scale) / 2.0) / scale;
        let oy = y0 as f64 - ((header + margin) as f64 + (ah - bh * scale) / 2.0) / scale;
        let map = |r: &Rect| {
            let x = ((r.x as f64 - ox) * scale).round() as i32;
            let y = ((r.y as f64 - oy) * scale).round() as i32;
            let w = ((r.w as f64 * scale).round() as i32).max(3);
            let h = ((r.h as f64 * scale).round() as i32).max(3);
            Rect::new(x, y, w, h)
        };

        let mut cv = Canvas::new(cw as usize, ch as usize, col.bar_bg);
        // origin crosshair
        let o = map(&Rect::new(0, 0, 0, 0));
        let faint = mix(col.bar_bg, col.dim_fg, 0.25);
        cv.fill(o.x, header, 1, ch - header, faint);
        cv.fill(0, o.y, cw, 1, faint);
        // bookmarks: what the main monitor would see from each
        let wa = self.work_area(mi);
        let marks: Vec<(u32, Rect)> = self
            .world
            .bookmarks
            .iter()
            .map(|(n, b)| (*n, map(&Rect::new(b.x + wa.x, b.y + wa.y, wa.w, wa.h))))
            .collect();
        for (n, m) in &marks {
            cv.outline(m.x, m.y, m.w, m.h, 1, mix(col.bar_bg, col.dim_fg, 0.5));
            cv.text_at(&mut self.font, m.x + 4, m.y + 2, &n.to_string(), col.dim_fg);
        }
        // windows
        let mut hits = vec![];
        for (w, wr) in &wins {
            let m = map(wr);
            let c = &self.clients[w];
            let focused = self.focused == Some(*w);
            let edge = if focused {
                col.border_focus
            } else if c.urgent {
                col.border_urgent
            } else {
                col.border_normal
            };
            cv.fill(m.x, m.y, m.w, m.h, mix(col.bar_bg, edge, if focused { 0.35 } else { 0.18 }));
            cv.outline(m.x, m.y, m.w, m.h, if focused { 2 } else { 1 }, edge);
            let label = if c.title.is_empty() { c.class.clone() } else { c.title.clone() };
            if m.h > self.font.height + 4 {
                let t = self.font.truncate(&label, m.w - 8);
                cv.text_at(&mut self.font, m.x + 4, m.y + 3, &t, col.bar_fg);
            }
            hits.push((m, *w));
        }
        // what the monitors see right now
        for v in &views {
            let m = map(v);
            cv.outline(m.x - 1, m.y - 1, m.w + 2, m.h + 2, 2, col.accent_bg);
        }
        // header
        cv.fill(0, 0, cw, header, mix(col.bar_bg, col.accent_bg, 0.12));
        let (cx, cy) = self.world.camera.target_i();
        let title = format!(
            "satellite · {} windows · camera ({cx}, {cy}) · click a window to fly there, empty space to look there · any key closes",
            wins.len()
        );
        let t = self.font.truncate(&title, cw - 24);
        cv.text_at(&mut self.font, 12, 8, &t, col.bar_fg);

        let Some(ov) = self.overview.as_mut() else { return };
        ov.origin = (ox, oy);
        ov.scale = scale;
        ov.hits = hits;
        cv.put(&self.conn, ov.win, self.gc, self.depth);
    }

    pub fn overview_click(&mut self, x: i32, y: i32, button: u8) {
        let Some(ov) = self.overview.as_ref() else { return };
        let hit = ov.hits.iter().rev().find(|(r, _)| r.contains(x, y)).map(|h| h.1);
        let (wx, wy) = ov.to_world(x, y);
        let mi = ov.mon;
        self.close_overview();
        if button != 1 {
            return;
        }
        match hit {
            Some(w) => {
                self.telemetry.tax("jump");
                self.focus_and_reveal(w);
            }
            None => {
                let a = self.work_area(mi);
                let (cx, cy) = a.center();
                self.telemetry.tax("jump");
                self.move_camera(wx - cx as f64, wy - cy as f64, true);
            }
        }
    }
}
