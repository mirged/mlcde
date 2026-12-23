//! A palette in the middle of the screen: a search field over a list. Used
//! from Lua via `de.menu{...}` to build launchers, window switchers, power
//! menus, etc. Works with the keyboard and the mouse.

use mlua::Function;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;
use x11rb::{CURRENT_TIME, NONE};

use crate::draw::{Canvas, mix};
use crate::keys;
use crate::layout::Rect;
use crate::wallpaper::POPUP_RADIUS;
use crate::wm::{Arg, Core, Signal};

/// List rows shown at once.
const ROWS: usize = 9;
const PAD: i32 = 10;

pub struct Menu {
    pub win: Window,
    pub mon: usize,
    pub prompt: String,
    pub items: Vec<String>,
    pub input: String,
    pub matches: Vec<usize>,
    pub sel: usize,
    pub page_start: usize,
    /// Where it is on the screen, as last drawn.
    pub rect: Rect,
    pub on_select: Function,
    pub on_cancel: Option<Function>,
    pub allow_custom: bool,
}

pub fn filter(items: &[String], input: &str) -> Vec<usize> {
    let q = input.to_lowercase();
    let mut exact = vec![];
    let mut prefix = vec![];
    let mut sub = vec![];
    for (i, it) in items.iter().enumerate() {
        let l = it.to_lowercase();
        if l == q {
            exact.push(i);
        } else if l.starts_with(&q) {
            prefix.push(i);
        } else if q.split_whitespace().all(|t| l.contains(t)) {
            sub.push(i);
        }
    }
    exact.extend(prefix);
    exact.extend(sub);
    exact
}

impl Core {
    pub fn open_menu(
        &mut self,
        prompt: String,
        items: Vec<String>,
        on_select: Function,
        on_cancel: Option<Function>,
        allow_custom: bool,
    ) -> Result<(), String> {
        if let Some(old) = self.menu.take() {
            let _ = self.conn.destroy_window(old.win);
        }
        let mi = self.mon;
        let rect = self.menu_rect(mi, items.len());
        let win = self.conn.generate_id().map_err(|e| e.to_string())?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(self.cfg.colors.menu_bg)
            .cursor(self.cursor)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS);
        self.conn
            .create_window(
                self.depth,
                win,
                self.root,
                rect.x as i16,
                rect.y as i16,
                rect.w as u16,
                rect.h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                self.visual,
                &aux,
            )
            .map_err(|e| e.to_string())?;
        self.mark_popup(win);
        self.round_popup(win, rect.w, rect.h);
        let _ = self.conn.map_window(win);
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        // Grab the keyboard; retry briefly in case a key is still held from the binding.
        let mut grabbed = false;
        for _ in 0..200 {
            if let Ok(Ok(r)) = self
                .conn
                .grab_keyboard(true, self.root, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
                .map(|c| c.reply())
                && r.status == GrabStatus::SUCCESS
            {
                grabbed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if !grabbed {
            let _ = self.conn.destroy_window(win);
            return Err("could not grab keyboard for menu".into());
        }
        // The pointer too, so a click outside closes the menu. Without it (some
        // app holds the pointer) the keyboard still works.
        let _ = self.conn.grab_pointer(
            false,
            win,
            EventMask::BUTTON_PRESS | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            NONE,
            self.cursor,
            CURRENT_TIME,
        );
        let matches = filter(&items, "");
        self.menu = Some(Menu {
            win,
            mon: mi,
            prompt,
            items,
            input: String::new(),
            matches,
            sel: 0,
            page_start: 0,
            rect,
            on_select,
            on_cancel,
            allow_custom,
        });
        self.draw_menu();
        Ok(())
    }

    pub fn close_menu(&mut self, result: Option<(String, Option<usize>)>) {
        let Some(m) = self.menu.take() else { return };
        let _ = self.conn.ungrab_keyboard(CURRENT_TIME);
        let _ = self.conn.ungrab_pointer(CURRENT_TIME);
        let _ = self.conn.destroy_window(m.win);
        match result {
            Some((text, idx)) => {
                self.input_at = Some(std::time::Instant::now());
                let idx = idx.map(|i| Arg::Int(i as i64 + 1)).unwrap_or(Arg::Nil);
                self.signals.push_back(Signal::Call(m.on_select, vec![Arg::Str(text), idx]));
            }
            None => {
                if let Some(f) = m.on_cancel {
                    self.signals.push_back(Signal::Call(f, vec![]));
                }
            }
        }
        self.focus(self.focused);
    }

    pub fn menu_key(&mut self, code: u8, state: KeyButMask) {
        let raw = u16::from(state);
        let shift = raw & keys::SHIFT != 0;
        let ctrl = raw & keys::CONTROL != 0;
        let lock = raw & keys::LOCK != 0;
        let sym = self.keymap.keysym(code, if shift { 1 } else { 0 });
        let base = self.keymap.keysym(code, 0);
        let Some(m) = self.menu.as_mut() else { return };
        let n = m.matches.len();
        let mut refilter = false;
        match base {
            0xff1b => return self.close_menu(None), // Escape
            0xff0d | 0xff8d => {
                // Return
                let res = if shift || m.matches.is_empty() {
                    m.allow_custom.then(|| (m.input.clone(), None))
                } else {
                    let i = m.matches[m.sel.min(n - 1)];
                    Some((m.items[i].clone(), Some(i)))
                };
                match res {
                    Some(r) => return self.close_menu(Some(r)),
                    None => return,
                }
            }
            0xff09 => {
                // Tab: complete
                if let Some(&i) = m.matches.get(m.sel) {
                    m.input = m.items[i].clone();
                    refilter = true;
                }
            }
            0xff08 => {
                m.input.pop();
                refilter = true;
            }
            0xff51 | 0xff52 => m.sel = m.sel.saturating_sub(1),
            0xff53 | 0xff54 => m.sel = (m.sel + 1).min(n.saturating_sub(1)),
            0xff55 => m.sel = m.sel.saturating_sub(ROWS), // Page Up
            0xff56 => m.sel = (m.sel + ROWS).min(n.saturating_sub(1)),
            0xff50 => m.sel = 0,
            0xff57 => m.sel = n.saturating_sub(1),
            _ if ctrl => match base {
                0x75 => {
                    m.input.clear();
                    refilter = true;
                }
                0x77 => {
                    let t = m.input.trim_end().len();
                    let cut = m.input[..t].rfind(' ').map(|i| i + 1).unwrap_or(0);
                    m.input.truncate(cut);
                    refilter = true;
                }
                0x6e | 0x6a => m.sel = (m.sel + 1).min(n.saturating_sub(1)),
                0x70 | 0x6b => m.sel = m.sel.saturating_sub(1),
                0x63 | 0x67 => return self.close_menu(None),
                _ => {}
            },
            _ => {
                if let Some(mut c) = keys::keysym_to_char(sym) {
                    if lock && c.is_alphabetic() {
                        c = if shift { c.to_ascii_lowercase() } else { c.to_ascii_uppercase() };
                    }
                    m.input.push(c);
                    refilter = true;
                }
            }
        }
        if refilter {
            m.matches = filter(&m.items, &m.input);
            m.sel = 0;
            m.page_start = 0;
        }
        self.draw_menu();
    }

    fn menu_row_h(&self) -> i32 {
        self.font.height + 14
    }

    /// Height of the search field above the list.
    fn menu_head_h(&self) -> i32 {
        self.font.height + 26
    }

    fn menu_rect(&self, mi: usize, matches: usize) -> Rect {
        let m = self.monitors[mi].rect;
        let w = (self.font.height * 34).clamp(320, 900).min(m.w - 32).max(1);
        let row = self.menu_row_h();
        // the top stays put while the list grows and shrinks
        let y = m.h / 5;
        let fit = ((m.h - y - self.menu_head_h() - 2 * PAD) / row).max(1) as usize;
        let rows = matches.min(ROWS).min(fit) as i32;
        let h = self.menu_head_h() + if rows > 0 { rows * row + 2 * PAD } else { 0 };
        Rect::new(m.x + (m.w - w) / 2, m.y + y, w, h)
    }

    /// The match under a point of the menu window.
    fn menu_hit(&self, x: i32, y: i32) -> Option<usize> {
        let m = self.menu.as_ref()?;
        let top = self.menu_head_h() + PAD;
        if x < 0 || x >= m.rect.w || y < top {
            return None;
        }
        let i = ((y - top) / self.menu_row_h()) as usize;
        let shown = ((m.rect.h - top - PAD) / self.menu_row_h()).max(0) as usize;
        (i < shown && m.page_start + i < m.matches.len()).then_some(m.page_start + i)
    }

    /// Pointer moved to (`x`, `y`) in the menu window.
    pub fn menu_motion(&mut self, x: i32, y: i32) {
        let Some(i) = self.menu_hit(x, y) else { return };
        let Some(m) = self.menu.as_mut().filter(|m| m.sel != i) else { return };
        m.sel = i;
        self.draw_menu();
    }

    pub fn menu_press(&mut self, x: i32, y: i32, button: u8) {
        let hit = self.menu_hit(x, y);
        let Some(m) = self.menu.as_mut() else { return };
        let inside = x >= 0 && y >= 0 && x < m.rect.w && y < m.rect.h;
        match button {
            1 | 3 if !inside => self.close_menu(None),
            1 => {
                if let Some(&i) = hit.and_then(|h| m.matches.get(h)) {
                    let r = (m.items[i].clone(), Some(i));
                    self.close_menu(Some(r));
                }
            }
            4 | 5 => {
                let last = m.matches.len().saturating_sub(1);
                m.sel = if button == 4 { m.sel.saturating_sub(1) } else { (m.sel + 1).min(last) };
                self.draw_menu();
            }
            _ => {}
        }
    }

    pub fn draw_menu(&mut self) {
        let Some((mi, n)) = self.menu.as_ref().map(|m| (m.mon, m.matches.len())) else { return };
        // (the monitor may be gone since)
        let mi = mi.min(self.monitors.len().saturating_sub(1));
        let r = self.menu_rect(mi, n);
        let c = self.cfg.colors.clone();
        let (head, row) = (self.menu_head_h(), self.menu_row_h());
        let win = self.menu.as_ref().map_or(NONE, |m| m.win);
        if self.menu.as_ref().is_some_and(|m| m.rect != r) {
            let aux = ConfigureWindowAux::new().x(r.x).y(r.y).width(r.w as u32).height(r.h as u32);
            let _ = self.conn.configure_window(win, &aux);
            self.round_popup(win, r.w, r.h);
        }
        let mut cv = Canvas::new(r.w as usize, r.h as usize, c.menu_bg);
        let pane = self.pane(c.menu_bg, 0);
        self.glass.fill(&mut cv, (r.x, r.y), Rect::new(0, 0, r.w, r.h), pane, 0.05);
        cv.round_edge(0, 0, r.w, r.h, POPUP_RADIUS, 0xffffff, 70, 24);
        let soft = mix(c.dim_fg, c.menu_fg, 0.30);
        let font = &mut self.font;
        let Some(m) = self.menu.as_mut() else { return };
        m.rect = r;

        // search field: icon, what the menu is for, the text, how many match
        let fh = font.height;
        let ty = (head - fh) / 2;
        let icon = fh * 6 / 5;
        crate::icons::draw(&mut cv, "search", 18, (head - icon) / 2, icon, c.accent_bg);
        let mut x = 18 + icon + 12;
        let count = if m.input.is_empty() { n.to_string() } else { format!("{n} of {}", m.items.len()) };
        let cw = font.text_width(&count);
        cv.text_at(font, r.w - 20 - cw, ty, &count, soft);
        if !m.prompt.is_empty() {
            let p = font.truncate(&m.prompt, r.w / 3);
            let pw = font.text_width(&p);
            cv.round_rect_alpha(x, ty - 4, pw + 18, fh + 8, (fh + 8) / 2, c.menu_fg, 26);
            cv.text_at(font, x + 9, ty, &p, c.menu_fg);
            x += pw + 18 + 12;
        }
        let room = (r.w - 20 - cw - 16 - x).max(0);
        // a long text shows its end, where the typing happens
        let mut shown = m.input.as_str();
        while font.text_width(shown) > room {
            let Some((i, _)) = shown.char_indices().nth(1) else { break };
            shown = &shown[i..];
        }
        let tw = cv.text_at(font, x, ty, shown, c.menu_fg);
        cv.round_rect(x + tw + 1, ty, 2, fh, 1, c.accent_bg);

        // the list
        let rows = (((r.h - head - 2 * PAD) / row).max(0) as usize).min(n);
        m.sel = m.sel.min(n.saturating_sub(1));
        m.page_start = m.page_start.min(m.sel).max((m.sel + 1).saturating_sub(rows)).min(n - rows);
        if rows > 0 {
            cv.shade(0, head, r.w, 1, 0xffffff, 24);
        }
        for k in 0..rows {
            let i = m.page_start + k;
            let y = head + PAD + k as i32 * row;
            let text = font.truncate(&m.items[m.matches[i]], r.w - 2 * PAD - 32);
            let fg = if i == m.sel {
                cv.round_rect(PAD, y, r.w - 2 * PAD, row, 10, c.menu_sel_bg);
                c.menu_sel_fg
            } else {
                c.menu_fg
            };
            cv.text_at(font, PAD + 14, y + (row - fh) / 2, &text, fg);
        }
        if n > rows && rows > 0 {
            // where in the list we are
            let track = rows as i32 * row - 8;
            let len = (track * rows as i32 / n as i32).max(20);
            let at = (track - len) * m.page_start as i32 / (n - rows) as i32;
            cv.round_rect_alpha(r.w - 7, head + PAD + 4 + at, 3, len, 1, c.menu_fg, 90);
        }
        cv.put(&self.conn, win, self.gc, self.depth);
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn filter_orders_exact_prefix_substring() {
        let items: Vec<String> = ["xterm", "term", "terminator", "st"].iter().map(|s| s.to_string()).collect();
        assert_eq!(super::filter(&items, "term"), vec![1, 2, 0]);
        assert_eq!(super::filter(&items, "").len(), 4);
    }
}
