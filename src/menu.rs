//! dmenu-like prompt drawn over the bar. Used from Lua via `de.menu{...}` to
//! build launchers, window switchers, power menus, etc.

use mlua::Function;
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::*;

use crate::draw::{Canvas, mix};
use crate::keys;
use crate::wm::{Arg, Core, Signal};

pub struct Menu {
    pub win: Window,
    pub mon: usize,
    pub prompt: String,
    pub items: Vec<String>,
    pub input: String,
    pub matches: Vec<usize>,
    pub sel: usize,
    pub page_start: usize,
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
        let r = self.monitors[mi].rect;
        let h = if self.bar_height() > 0 { self.bar_height() } else { self.font.height + 8 };
        let y = if self.cfg.bar.top || !self.cfg.bar.enabled { r.y } else { r.y + r.h - h };
        let win = self.conn.generate_id().map_err(|e| e.to_string())?;
        let aux = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(self.cfg.colors.menu_bg)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS);
        self.conn
            .create_window(
                self.depth,
                win,
                self.root,
                r.x as i16,
                y as i16,
                r.w as u16,
                h as u16,
                0,
                WindowClass::INPUT_OUTPUT,
                self.visual,
                &aux,
            )
            .map_err(|e| e.to_string())?;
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
        let _ = self.conn.destroy_window(m.win);
        match result {
            Some((text, idx)) => {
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

    pub fn draw_menu(&mut self) {
        let Some(mi) = self.menu.as_ref().map(|m| m.mon) else { return };
        let r = self.monitors[mi].rect;
        let h = if self.bar_height() > 0 { self.bar_height() } else { self.font.height + 8 };
        let c = self.cfg.colors.clone();
        let pad = self.cfg.bar.padding.max(4);
        let mut canvas = Canvas::new(r.w as usize, h as usize, c.menu_bg);
        canvas.round_rect_v(0, 0, r.w, h, 0, mix(c.menu_bg, 0xffffff, 0.055), mix(c.menu_bg, 0x000000, 0.14));
        canvas.fill(0, h - 1, r.w, 1, mix(c.menu_bg, 0xffffff, 0.09));
        let font = &mut self.font;
        let m = self.menu.as_mut().unwrap();

        let pill_h = (h - 8).max(4);
        let pill_r = pill_h / 2;
        let mut x = pad;
        if !m.prompt.is_empty() {
            let pw = font.text_width(&m.prompt) + 2 * pad;
            canvas.round_glow(2, 4, pw - 4, pill_h, pill_r, c.menu_sel_bg, 55, 5.0);
            canvas.round_rect_v(
                2,
                4,
                pw - 4,
                pill_h,
                pill_r,
                mix(c.menu_sel_bg, 0xffffff, 0.20),
                mix(c.menu_sel_bg, 0x000000, 0.12),
            );
            canvas.text(font, pad, &m.prompt, c.menu_sel_fg);
            x = pw + pad;
        }
        let input_w = (r.w / 4).max(100);
        let shown = font.truncate(&m.input, input_w - 8);
        let tw = canvas.text(font, x, &shown, c.menu_fg);
        canvas.round_rect(x + tw + 1, (h - font.height) / 2, 2, font.height, 1, c.accent_bg);
        x += input_w;

        let arrow_w = font.text_width("<") + 2 * pad;
        let avail = r.w - x - 2 * arrow_w;
        let widths: Vec<i32> =
            m.matches.iter().map(|&i| font.text_width(&m.items[i]).min(avail / 2) + 2 * pad).collect();
        // Keep sel and page_start inside the match list; an empty list (input that
        // matches nothing) used to index widths[0..=0] and panic.
        m.sel = m.sel.min(widths.len().saturating_sub(1));
        if m.sel < m.page_start {
            m.page_start = m.sel;
        }
        while !widths.is_empty() {
            let used: i32 = widths[m.page_start..=m.sel].iter().sum();
            if used <= avail || m.page_start >= m.sel {
                break;
            }
            m.page_start += 1;
        }
        if m.page_start > 0 {
            canvas.text(font, x + pad, "<", c.menu_fg);
        }
        x += arrow_w;
        let mut i = m.page_start;
        while i < m.matches.len() {
            if x + widths[i] > r.w - arrow_w {
                canvas.text(font, r.w - arrow_w + pad, ">", c.menu_fg);
                break;
            }
            let text = font.truncate(&m.items[m.matches[i]], widths[i] - 2 * pad);
            if i == m.sel {
                canvas.round_glow(x + 2, 4, widths[i] - 4, pill_h, pill_r, c.menu_sel_bg, 55, 5.0);
                canvas.round_rect_v(
                    x + 2,
                    4,
                    widths[i] - 4,
                    pill_h,
                    pill_r,
                    mix(c.menu_sel_bg, 0xffffff, 0.20),
                    mix(c.menu_sel_bg, 0x000000, 0.12),
                );
                canvas.text(font, x + pad, &text, c.menu_sel_fg);
            } else {
                canvas.text(font, x + pad, &text, c.menu_fg);
            }
            x += widths[i];
            i += 1;
        }
        canvas.put(&self.conn, m.win, self.gc, self.depth);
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
