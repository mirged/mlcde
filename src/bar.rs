//! The built-in status bar: one per monitor, made of Lua-configurable widgets.

use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt};

use crate::draw::{Canvas, mix};
use crate::layout::Rect;
use crate::wm::{Arg, Core, HitTarget, Segment, Signal};

#[derive(Default)]
struct Item {
    segs: Vec<Segment>,
    hit: Option<HitTarget>,
    /// Takes the space its section has left, cut short if need be.
    expand: bool,
    /// Workspaces: a dot under the name (it has windows).
    dot: bool,
    /// The system tray: an empty box the icon windows are placed in.
    tray: bool,
}

type Group = Vec<Item>;

fn seg(text: impl Into<String>, fg: Option<u32>, bg: Option<u32>) -> Segment {
    Segment { icon: None, text: text.into(), fg, bg }
}

impl Core {
    fn build_group(&mut self, mi: usize, name: &str, section_center: bool) -> Group {
        let c = self.cfg.colors.clone();
        let soft = mix(c.dim_fg, c.bar_fg, 0.30);
        let m = &self.monitors[mi];
        match name {
            "workspaces" => {
                let mut v = vec![];
                for (i, ws) in self.workspaces.iter().enumerate() {
                    let occupied = !ws.clients.is_empty();
                    let urgent = ws.clients.iter().any(|w| self.clients.get(w).is_some_and(|c| c.urgent));
                    let here = m.ws == i;
                    let elsewhere = !here && self.monitors.iter().any(|o| o.ws == i);
                    if self.cfg.bar.hide_empty_workspaces && !occupied && !here && !elsewhere {
                        continue;
                    }
                    let (fg, bg) = if here {
                        (c.accent_fg, Some(c.accent_bg))
                    } else if urgent {
                        (c.urgent_fg, Some(c.urgent_bg))
                    } else if elsewhere {
                        (c.accent_bg, None)
                    } else if occupied {
                        (c.bar_fg, None)
                    } else {
                        (soft, None)
                    };
                    v.push(Item {
                        segs: vec![seg(ws.name.clone(), Some(fg), bg)],
                        hit: Some(HitTarget::Workspace(i)),
                        dot: occupied && !here,
                        ..Default::default()
                    });
                }
                v
            }
            "layout" => {
                let l = self.workspaces[m.ws].layout;
                let l = self.layouts.get(l);
                // built-in layouts have an icon, others show their symbol
                let icon = l.map(|l| l.name.clone()).filter(|n| crate::icons::exists(n));
                let sym = if icon.is_some() { None } else { l.map(|l| l.symbol.clone()) };
                vec![Item {
                    segs: vec![Segment { icon, text: sym.unwrap_or_default(), ..Default::default() }],
                    hit: Some(HitTarget::Layout),
                    ..Default::default()
                }]
            }
            "title" => {
                let ws = &self.workspaces[m.ws];
                let f = self.focused.filter(|f| ws.clients.contains(f)).or_else(|| ws.history.last().copied());
                let t = f.and_then(|f| self.clients.get(&f)).map(|c| c.title.clone()).unwrap_or_default();
                if t.is_empty() {
                    return vec![];
                }
                vec![Item {
                    segs: vec![seg(t, None, None)],
                    hit: Some(HitTarget::Title),
                    expand: section_center,
                    ..Default::default()
                }]
            }
            "radar" => {
                if !self.tectonic() {
                    return vec![];
                }
                vec![Item { segs: self.radar_segments(mi), hit: Some(HitTarget::Radar), ..Default::default() }]
            }
            "tray" => {
                if mi != self.tray_monitor() || self.tray_width() == 0 {
                    return vec![];
                }
                vec![Item { segs: vec![], tray: true, ..Default::default() }]
            }
            "status" => {
                if self.status_text.is_empty() {
                    return vec![];
                }
                vec![Item { segs: vec![seg(self.status_text.clone(), None, None)], ..Default::default() }]
            }
            name => match self.widgets.iter().position(|w| w.name == name) {
                Some(i) => {
                    let w = &self.widgets[i];
                    if w.content.iter().all(|s| s.text.is_empty() && s.icon.is_none()) {
                        return vec![];
                    }
                    vec![Item { segs: w.content.clone(), hit: Some(HitTarget::Widget(i)), ..Default::default() }]
                }
                None => {
                    vec![Item { segs: vec![seg(format!("?{name}"), Some(c.urgent_bg), None)], ..Default::default() }]
                }
            },
        }
    }

    /// `3 here  6 away  1240, -320  ↖1 →3 ↓2`, after the district name when at a bookmark.
    fn radar_segments(&self, mi: usize) -> Vec<Segment> {
        use crate::world::space::arrow;
        let (cx, cy) = self.world.camera.target_i();
        let center = self.viewport(mi).center();
        let (mut here, mut away) = (0, 0);
        let mut dirs: Vec<(&'static str, usize)> = vec![];
        for c in self.clients.values().filter(|c| !c.pinned && !c.fullscreen && c.world.w > 0) {
            if self.world_monitor(c.win).is_some() {
                here += 1;
                continue;
            }
            away += 1;
            let (x, y) = c.world.center();
            let a = arrow(x - center.0, y - center.1);
            match dirs.iter_mut().find(|d| d.0 == a) {
                Some(d) => d.1 += 1,
                None => dirs.push((a, 1)),
            }
        }
        const ORDER: [&str; 8] = ["↖", "↑", "↗", "←", "→", "↙", "↓", "↘"];
        dirs.sort_by_key(|d| ORDER.iter().position(|o| *o == d.0));
        let c = &self.cfg.colors;
        let mut out = vec![];
        if let Some(b) = self.world.at_bookmark.and_then(|n| self.world.bookmarks.get(&n).map(|b| (n, b))) {
            let name = if b.1.name.is_empty() { format!("#{}", b.0) } else { format!("#{} {}", b.0, b.1.name) };
            out.push(seg(format!("{name}  "), Some(c.accent_bg), None));
        }
        out.push(seg(format!("{here} here"), None, None));
        if away > 0 {
            out.push(seg(format!("  {away} away"), Some(mix(c.dim_fg, c.bar_fg, 0.30)), None));
        }
        if (cx, cy) != (0, 0) {
            out.push(seg(format!("  {cx}, {cy}"), Some(mix(c.dim_fg, c.bar_fg, 0.30)), None));
        }
        if !dirs.is_empty() {
            let d: Vec<String> = dirs.iter().map(|(a, n)| format!("{a}{n}")).collect();
            out.push(seg(format!("  {}", d.join(" ")), Some(mix(c.dim_fg, c.bar_fg, 0.30)), None));
        }
        out
    }

    fn item_width(&mut self, it: &Item) -> i32 {
        let p = self.cfg.bar.padding;
        if it.tray {
            return self.tray_width() + 2 * p;
        }
        let w = it.segs.iter().map(|s| self.seg_width(s)).sum::<i32>() + 2 * p;
        // one-letter pills are round
        if matches!(it.hit, Some(HitTarget::Workspace(_))) { w.max(self.bar_island().1 - 8) } else { w }
    }

    fn seg_width(&mut self, s: &Segment) -> i32 {
        let icon = if s.icon.is_none() { 0 } else { self.icon_size() + if s.text.is_empty() { 0 } else { 6 } };
        icon + self.font.text_width(&s.text)
    }

    fn icon_size(&self) -> i32 {
        (self.font.height * 5 / 6).max(10)
    }

    pub fn draw_bars(&mut self) {
        self.dirty_bar = false;
        if !self.cfg.bar.enabled {
            return;
        }
        let covered = self.game_monitor();
        for mi in 0..self.monitors.len() {
            // a game covers that bar: don't spend X time on it (#41)
            if self.monitors[mi].bar != NONE && covered != Some(mi) {
                self.draw_bar(mi);
            }
        }
    }

    fn draw_bar(&mut self, mi: usize) {
        let mr = self.monitors[mi].rect;
        let w = mr.w.max(1);
        let h = self.bar_height().max(1);
        let origin = (mr.x, if self.cfg.bar.top { mr.y } else { mr.y + mr.h - h });
        let (top, ih) = self.bar_island();
        let floating = self.cfg.bar.floating;
        let colors = self.cfg.colors.clone();
        let pad = self.cfg.bar.padding;
        let sep = self.cfg.bar.separator.clone();
        let sep_w = if sep.is_empty() { 0 } else { self.font.text_width(&sep) };
        // space outside the islands, inside them, and between them
        let (edge, inner, between) = if floating { (10, 4, 10) } else { (4, 4, 0) };

        let sections: [Vec<String>; 3] =
            [self.cfg.bar.left.clone(), self.cfg.bar.center.clone(), self.cfg.bar.right.clone()];
        let mut groups: [Vec<Group>; 3] = Default::default();
        for (si, names) in sections.iter().enumerate() {
            for n in names {
                let g = self.build_group(mi, n, si == 1);
                if !g.is_empty() {
                    groups[si].push(g);
                }
            }
        }
        // a message takes the centre, in an island of its own colour
        let message = match (&self.error, &self.notice) {
            (Some((m, _)), _) => {
                Some(("alert", m.lines().next().unwrap_or("").to_string(), colors.urgent_fg, colors.urgent_bg))
            }
            (None, Some((m, _))) => Some(("bell", m.clone(), colors.accent_fg, colors.accent_bg)),
            _ => None,
        };
        let center_bg = message.as_ref().map(|m| m.3);
        if let Some((icon, text, fg, _)) = message {
            let s = Segment { icon: Some(icon.into()), text, fg: Some(fg), bg: None };
            groups[1] = vec![vec![Item { segs: vec![s], expand: true, ..Default::default() }]];
        }

        let mut widths: [Vec<Vec<i32>>; 3] = Default::default();
        let mut totals = [0i32; 3];
        for si in 0..3 {
            for g in &groups[si] {
                let ws: Vec<i32> = g
                    .iter()
                    .map(|it| {
                        let iw = self.item_width(it);
                        // even with room, a title doesn't need half the bar
                        if it.expand && center_bg.is_none() { iw.min(w * 2 / 5) } else { iw }
                    })
                    .collect();
                totals[si] += ws.iter().sum::<i32>();
                widths[si].push(ws);
            }
            if !groups[si].is_empty() {
                totals[si] += sep_w * (groups[si].len() - 1) as i32 + 2 * inner;
            }
        }
        let left_end = if totals[0] > 0 { edge + totals[0] + between } else { edge };
        let right_start = w - edge - totals[2];
        let room = (right_start - if totals[2] > 0 { between } else { 0 } - left_end).max(0);
        // a long title is cut to what is left between the other islands
        let over = totals[1] - room;
        if over > 0 {
            let n = groups[1].iter().flatten().filter(|i| i.expand).count() as i32;
            for (g, ws) in groups[1].iter().zip(&mut widths[1]) {
                for (it, iw) in g.iter().zip(ws) {
                    if it.expand {
                        let cut = (over / n + 1).min(*iw);
                        *iw -= cut;
                        totals[1] -= cut;
                    }
                }
            }
        }
        let center_x = ((w - totals[1]) / 2).min(left_end + room - totals[1]).max(left_end);

        let mut canvas = Canvas::new(w as usize, h as usize, colors.bar_bg);
        let pane = self.pane(colors.bar_bg, if floating { ih / 2 } else { 0 });
        if floating {
            // the gaps between the islands show the wallpaper itself
            let strip = Rect::new(origin.0, origin.1, w, h);
            let pm = self.wallpaper.shown;
            if self.bar_back.get(&mi).is_none_or(|b| (b.0, b.1) != (pm, strip)) {
                match self.wallpaper_pixels(strip) {
                    Some(px) => drop(self.bar_back.insert(mi, (pm, strip, px))),
                    None => drop(self.bar_back.remove(&mi)),
                }
            }
            match self.bar_back.get(&mi) {
                Some((_, _, px)) => canvas.px.copy_from_slice(px),
                None => {
                    let bg = self.cfg.wallpaper.color.or(self.cfg.background).unwrap_or(colors.bar_bg);
                    canvas.fill(0, 0, w, h, bg);
                }
            }
        } else {
            self.glass.fill(&mut canvas, origin, Rect::new(0, 0, w, h), pane, 0.03);
            let y = if self.cfg.bar.top { h - 1 } else { 0 };
            canvas.shade(0, y, w, 1, 0xffffff, 26);
        }

        let mut hits = vec![];
        let mut tray_x = None;
        let starts = [edge, center_x, right_start];
        for si in 0..3 {
            if groups[si].is_empty() || totals[si] <= 2 * inner {
                continue;
            }
            let island = Rect::new(starts[si], top, totals[si], ih);
            match center_bg.filter(|_| si == 1) {
                Some(bg) => {
                    let r = if floating { ih / 2 } else { 8 };
                    let m = if floating { 0 } else { 3 };
                    canvas.round_rect(island.x, island.y + m, island.w, island.h - 2 * m, r, bg);
                }
                None if floating => self.glass.pane(&mut canvas, origin, island, pane),
                None => {}
            }
            let mut x = starts[si] + inner;
            for (gi, g) in groups[si].iter().enumerate() {
                if gi > 0 && sep_w > 0 {
                    self.bar_text(&mut canvas, x, &sep, colors.dim_fg);
                    x += sep_w;
                }
                for (it, &iw) in g.iter().zip(&widths[si][gi]) {
                    if iw <= 0 {
                        continue;
                    }
                    self.draw_item(&mut canvas, it, x, iw);
                    if it.tray {
                        tray_x = Some(x + pad);
                    }
                    if let Some(hit) = it.hit {
                        hits.push((x, x + iw, hit));
                    }
                    x += iw;
                }
            }
        }
        // As the window's background rather than drawn on it: exposures repair
        // themselves, and tray icons with a "transparent" background match.
        let m = &mut self.monitors[mi];
        m.hits = hits;
        if let Ok(pm) = self.conn.generate_id()
            && self.conn.create_pixmap(self.depth, pm, m.bar, w as u16, h as u16).is_ok()
        {
            canvas.put(&self.conn, pm, self.gc, self.depth);
            let aux = ChangeWindowAttributesAux::new().background_pixmap(pm);
            let _ = self.conn.change_window_attributes(m.bar, &aux);
            let _ = self.conn.free_pixmap(pm);
            let _ = self.conn.clear_area(false, m.bar, 0, 0, 0, 0);
        }
        if mi == self.tray_monitor() {
            // off the bar when the tray widget isn't shown
            self.tray_place(tray_x.unwrap_or(w + 10));
        }
    }

    /// Text centred in the islands' height. Returns its width.
    fn bar_text(&mut self, cv: &mut Canvas, x: i32, text: &str, fg: u32) -> i32 {
        let (top, ih) = self.bar_island();
        let y = top + (ih - self.font.height) / 2;
        cv.text_at(&mut self.font, x, y, text, fg)
    }

    fn draw_item(&mut self, cv: &mut Canvas, it: &Item, x: i32, w: i32) {
        let (top, ih) = self.bar_island();
        let (pad, bar_fg) = (self.cfg.bar.padding, self.cfg.colors.bar_fg);
        let (py, ph) = (top + 4, (ih - 8).max(4));
        // A single background across the item becomes one round pill.
        let bg = it.segs.first().and_then(|s| s.bg);
        let whole = bg.filter(|_| it.segs.iter().all(|s| s.bg == bg));
        if let Some(bg) = whole {
            cv.round_rect(x, py, w, ph, ph / 2, bg);
        }
        let content: i32 = it.segs.iter().map(|s| self.seg_width(s)).sum();
        let mut tx = x + ((w - content) / 2).max(pad);
        let end = x + w - pad;
        for s in &it.segs {
            let sw = self.seg_width(s);
            if let Some(bg) = s.bg.filter(|_| whole.is_none()) {
                cv.round_rect(tx - 4, py, sw + 8, ph, ph / 2, bg);
            }
            let fg = s.fg.unwrap_or(bar_fg);
            let start = tx;
            if let Some(icon) = &s.icon {
                let k = self.icon_size();
                if tx + k <= end {
                    crate::icons::draw(cv, icon, tx, top + (ih - k) / 2, k, fg);
                }
                tx += k + 6;
            }
            if it.expand {
                let t = self.font.truncate(&s.text, (end - tx).max(0));
                self.bar_text(cv, tx, &t, fg);
            } else {
                self.bar_text(cv, tx, &s.text, fg);
            }
            tx = start + sw;
        }
        if it.dot {
            let c = it.segs.first().and_then(|s| s.fg).unwrap_or(bar_fg);
            cv.round_rect(x + w / 2 - 2, top + ih - 6, 4, 3, 1, mix(c, self.cfg.colors.accent_bg, 0.6));
        }
    }

    pub fn bar_click(&mut self, mi: usize, x: i32, button: u8) {
        let hit = self.monitors[mi].hits.iter().find(|(a, b, _)| x >= *a && x < *b).map(|h| h.2);
        // Generic hook first so users can override everything.
        let target = match hit {
            Some(HitTarget::Workspace(i)) => Arg::Str(format!("workspace:{}", i + 1)),
            Some(HitTarget::Layout) => Arg::Str("layout".into()),
            Some(HitTarget::Title) => Arg::Str("title".into()),
            Some(HitTarget::Radar) => Arg::Str("radar".into()),
            Some(HitTarget::Widget(i)) => Arg::Str(self.widgets[i].name.clone()),
            None => Arg::Nil,
        };
        self.emit("bar_click", vec![target, Arg::Int(button as i64), Arg::Int(mi as i64 + 1)]);
        match hit {
            Some(HitTarget::Workspace(i)) => match button {
                1 => self.view(i),
                3 => {
                    if let Some(f) = self.focused {
                        self.move_to_ws(f, i);
                    }
                }
                4 | 5 => {
                    let n = self.workspaces.len() as i32;
                    let d = if button == 4 { -1 } else { 1 };
                    self.view((self.cur_ws() as i32 + d).rem_euclid(n) as usize);
                }
                _ => {}
            },
            Some(HitTarget::Layout) => {
                let ws = self.cur_ws();
                let n = self.layouts.len() as i32;
                let d = if button == 3 || button == 5 { -1 } else { 1 };
                self.set_layout((self.workspaces[ws].layout as i32 + d).rem_euclid(n) as usize);
            }
            Some(HitTarget::Radar) if button == 1 => {
                if let Err(e) = self.zoom_toggle() {
                    self.report_error(e);
                }
            }
            Some(HitTarget::Widget(i)) => {
                if let Some(f) = self.widgets[i].on_click.clone() {
                    self.signals.push_back(Signal::Call(f, vec![Arg::Int(button as i64)]));
                }
            }
            _ => {}
        }
    }
}
