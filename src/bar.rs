//! The built-in status bar: one per monitor, made of Lua-configurable widgets.

use x11rb::NONE;

use crate::draw::{Canvas, mix};
use crate::wm::{Arg, Core, HitTarget, Segment, Signal};

struct Item {
    segs: Vec<Segment>,
    hit: Option<HitTarget>,
    expand: bool,
    /// The system tray: an empty box the icon windows are placed in.
    tray: bool,
}

type Group = Vec<Item>;

fn seg(text: impl Into<String>, fg: Option<u32>, bg: Option<u32>) -> Segment {
    Segment { text: text.into(), fg, bg }
}

impl Core {
    fn build_group(&mut self, mi: usize, name: &str, section_center: bool) -> Group {
        let c = self.cfg.colors.clone();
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
                        (c.dim_fg, None)
                    };
                    v.push(Item {
                        segs: vec![seg(ws.name.clone(), Some(fg), bg)],
                        hit: Some(HitTarget::Workspace(i)),
                        expand: false,
                        tray: false,
                    });
                }
                v
            }
            "layout" => {
                let l = self.workspaces[m.ws].layout;
                let sym = self.layouts.get(l).map(|l| l.symbol.clone()).unwrap_or_default();
                vec![Item {
                    segs: vec![seg(sym, None, None)],
                    hit: Some(HitTarget::Layout),
                    expand: false,
                    tray: false,
                }]
            }
            "title" => {
                let ws = &self.workspaces[m.ws];
                let f = self.focused.filter(|f| ws.clients.contains(f)).or_else(|| ws.history.last().copied());
                let t = f.and_then(|f| self.clients.get(&f)).map(|c| c.title.clone()).unwrap_or_default();
                vec![Item {
                    segs: vec![seg(t, None, None)],
                    hit: Some(HitTarget::Title),
                    expand: section_center,
                    tray: false,
                }]
            }
            "radar" => {
                if !self.tectonic() {
                    return vec![];
                }
                vec![Item { segs: self.radar_segments(mi), hit: Some(HitTarget::Radar), expand: false, tray: false }]
            }
            "tray" => {
                if mi != self.tray_monitor() || self.tray_width() == 0 {
                    return vec![];
                }
                vec![Item { segs: vec![], hit: None, expand: false, tray: true }]
            }
            "status" => {
                if self.status_text.is_empty() {
                    return vec![];
                }
                vec![Item {
                    segs: vec![seg(self.status_text.clone(), None, None)],
                    hit: None,
                    expand: false,
                    tray: false,
                }]
            }
            name => match self.widgets.iter().position(|w| w.name == name) {
                Some(i) => {
                    let w = &self.widgets[i];
                    if w.content.iter().all(|s| s.text.is_empty()) {
                        return vec![];
                    }
                    vec![Item { segs: w.content.clone(), hit: Some(HitTarget::Widget(i)), expand: false, tray: false }]
                }
                None => vec![Item {
                    segs: vec![seg(format!("?{name}"), Some(c.urgent_bg), None)],
                    hit: None,
                    expand: false,
                    tray: false,
                }],
            },
        }
    }

    /// `cam (1240, -320) · 3 here / 6 away ↖1 →3 ↓2`, plus the district name when at a bookmark.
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
        out.push(seg(format!("cam ({cx}, {cy}) · {here} here / {away} away"), None, None));
        if !dirs.is_empty() {
            let d: Vec<String> = dirs.iter().map(|(a, n)| format!("{a}{n}")).collect();
            out.push(seg(format!("  {}", d.join(" ")), Some(c.dim_fg), None));
        }
        out
    }

    fn item_width(&mut self, it: &Item) -> i32 {
        let p = self.cfg.bar.padding;
        if it.tray {
            return self.tray_width() + 2 * p;
        }
        it.segs.iter().map(|s| self.font.text_width(&s.text)).sum::<i32>() + 2 * p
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
        let w = self.monitors[mi].rect.w.max(1) as usize;
        let h = self.bar_height().max(1) as usize;
        let colors = self.cfg.colors.clone();
        let pad = self.cfg.bar.padding;
        let sep = self.cfg.bar.separator.clone();
        let sep_w = if sep.is_empty() { 0 } else { self.font.text_width(&sep) };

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
        if let (None, Some((msg, _))) = (&self.error, &self.notice) {
            groups[1] = vec![vec![Item {
                segs: vec![seg(msg.clone(), Some(colors.accent_fg), Some(colors.accent_bg))],
                hit: None,
                expand: true,
                tray: false,
            }]];
        }
        if let Some((msg, _)) = &self.error {
            let msg = format!("⚠ {}", msg.lines().next().unwrap_or(""));
            groups[1] = vec![vec![Item {
                segs: vec![seg(msg, Some(colors.urgent_fg), Some(colors.urgent_bg))],
                hit: None,
                expand: true,
                tray: false,
            }]];
        }

        let mut widths: [Vec<Vec<i32>>; 3] = Default::default();
        let mut totals = [0i32; 3];
        for si in 0..3 {
            for g in &groups[si] {
                let ws: Vec<i32> = g.iter().map(|it| if it.expand { 0 } else { self.item_width(it) }).collect();
                totals[si] += ws.iter().sum::<i32>();
                widths[si].push(ws);
            }
            totals[si] += sep_w * (groups[si].len().saturating_sub(1)) as i32;
        }
        let w_i = w as i32;
        let left_end = totals[0];
        let right_start = w_i - totals[2];
        let gap = (right_start - left_end).max(0);
        let n_expand: i32 = groups[1].iter().flatten().filter(|i| i.expand).count() as i32;
        let center_x = if n_expand > 0 {
            for (gi, g) in groups[1].iter().enumerate() {
                for (ii, it) in g.iter().enumerate() {
                    if it.expand {
                        widths[1][gi][ii] = ((gap - totals[1]) / n_expand).max(0);
                    }
                }
            }
            left_end
        } else {
            let ideal = (w_i - totals[1]) / 2;
            ideal.clamp(left_end, (right_start - totals[1]).max(left_end))
        };

        let mut canvas = Canvas::new(w, h, colors.bar_bg);
        // soft depth: lighter at the top, darker at the bottom, with a hairline
        canvas.round_rect_v(
            0,
            0,
            w_i,
            h as i32,
            0,
            mix(colors.bar_bg, 0xffffff, 0.055),
            mix(colors.bar_bg, 0x000000, 0.14),
        );
        canvas.fill(0, h as i32 - 1, w_i, 1, mix(colors.bar_bg, 0xffffff, 0.09));
        let mut hits = vec![];
        let mut tray_x = None;
        let starts = [0, center_x, right_start];
        for si in 0..3 {
            let mut x = starts[si];
            for (gi, g) in groups[si].iter().enumerate() {
                if gi > 0 && sep_w > 0 {
                    canvas.text(&mut self.font, x, &sep, colors.dim_fg);
                    x += sep_w;
                }
                for (ii, it) in g.iter().enumerate() {
                    let iw = widths[si][gi][ii];
                    if iw <= 0 {
                        continue;
                    }
                    let content_w = iw - 2 * pad;
                    let first_bg = it.segs.first().and_then(|s| s.bg);
                    // A single background across the item becomes one round pill.
                    let uniform_bg = first_bg.filter(|&bg| it.segs.iter().all(|s| s.bg == Some(bg)));
                    let pill_h = (h as i32 - 8).max(4);
                    let pill_r = pill_h / 2;
                    if let Some(bg) = uniform_bg {
                        canvas.round_glow(x + 2, 4, iw - 4, pill_h, pill_r, bg, 55, 5.0);
                        canvas.round_rect_v(
                            x + 2,
                            4,
                            iw - 4,
                            pill_h,
                            pill_r,
                            mix(bg, 0xffffff, 0.20),
                            mix(bg, 0x000000, 0.12),
                        );
                    }
                    let mut tx = x + pad;
                    if it.tray {
                        tray_x = Some(tx);
                    } else if it.expand {
                        let text: String = it.segs.iter().map(|s| s.text.as_str()).collect();
                        let t = self.font.truncate(&text, content_w);
                        let tw = self.font.text_width(&t);
                        let fg = it.segs.first().and_then(|s| s.fg).unwrap_or(colors.bar_fg);
                        canvas.text(&mut self.font, tx + (content_w - tw).max(0) / 2, &t, fg);
                    } else {
                        for s in &it.segs {
                            let sw = self.font.text_width(&s.text);
                            if let Some(bg) = s.bg.filter(|_| uniform_bg.is_none()) {
                                canvas.round_glow(tx - 3, 4, sw + 6, pill_h, pill_r.min(10), bg, 45, 4.0);
                                canvas.round_rect_v(
                                    tx - 3,
                                    4,
                                    sw + 6,
                                    pill_h,
                                    pill_r.min(10),
                                    mix(bg, 0xffffff, 0.20),
                                    mix(bg, 0x000000, 0.12),
                                );
                            }
                            canvas.text(&mut self.font, tx, &s.text, s.fg.unwrap_or(colors.bar_fg));
                            tx += sw;
                        }
                    }
                    if let Some(hit) = it.hit {
                        hits.push((x, x + iw, hit));
                    }
                    x += iw;
                }
            }
        }
        let m = &mut self.monitors[mi];
        m.hits = hits;
        canvas.put(&self.conn, m.bar, self.gc, self.depth);
        if mi == self.tray_monitor() {
            // off the bar when the tray widget isn't shown
            self.tray_place(tray_x.unwrap_or(w as i32 + 10));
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
