//! The system tray (issue #15): mlcde owns `_NET_SYSTEM_TRAY_S<screen>`
//! while a bar section lists the `tray` widget, and docks the icons apps send
//! (System Tray protocol + XEmbed) into the bar of one monitor.
//!
//! An icon is a window the app owns; we reparent it into the bar, size it to
//! the bar and move it to where the `tray` item is drawn. If another tray
//! (stalonetray, polybar...) already runs, mlcde leaves it alone.

use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, CreateWindowAux,
    EventMask, PropMode, SetMode, Window, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use crate::wm::Core;

const REQUEST_DOCK: u32 = 0;
const XEMBED_EMBEDDED_NOTIFY: u32 = 0;
const XEMBED_MAPPED: u32 = 1;
const SPACING: i32 = 4;

pub struct Tray {
    /// Holds the selection; never mapped.
    pub owner: Window,
    /// The bar window icons are docked in (NONE while there is no bar).
    pub parent: Window,
    pub icons: Vec<Icon>,
}

pub struct Icon {
    pub win: Window,
    /// The icon wants to be shown (`_XEMBED_INFO` mapped flag).
    pub mapped: bool,
    /// The parent we last put it in; a ReparentNotify to anything else means
    /// the app took the icon back.
    parent: Window,
    /// Where it was last placed, to skip configure requests that change nothing.
    at: Option<(i32, i32, i32)>,
}

impl Core {
    fn tray_wanted(&self) -> bool {
        let b = &self.cfg.bar;
        b.enabled && [&b.left, &b.center, &b.right].iter().any(|s| s.iter().any(|n| n == "tray"))
    }

    /// The monitor whose bar shows the tray.
    pub fn tray_monitor(&self) -> usize {
        (self.cfg.bar.tray_monitor as usize).saturating_sub(1).min(self.monitors.len().saturating_sub(1))
    }

    pub fn tray_icon_size(&self) -> i32 {
        match self.cfg.bar.tray_icon_size {
            0 => (self.bar_island().1 - 8).max(8).min(self.bar_height()),
            n => (n as i32).min(self.bar_height()),
        }
    }

    /// Width of the `tray` bar item (without padding), 0 if nothing to show.
    pub fn tray_width(&self) -> i32 {
        let n = self.tray.as_ref().map_or(0, |t| t.icons.iter().filter(|i| i.mapped).count()) as i32;
        if n == 0 { 0 } else { n * self.tray_icon_size() + (n - 1) * SPACING }
    }

    /// Takes or releases the tray to match the config, and keeps the icons
    /// in the right bar. Called whenever the bars are (re)created.
    pub fn tray_sync(&mut self) {
        match (self.tray_wanted(), self.tray.is_some()) {
            (true, false) => {
                if let Err(e) = self.tray_acquire() {
                    crate::log::warn!("tray", "{e}");
                }
            }
            (false, true) => self.tray_release(),
            _ => {}
        }
        let bar = self.monitors.get(self.tray_monitor()).map_or(NONE, |m| m.bar);
        let size = self.tray_icon_size().max(1) as u32;
        let Some(t) = self.tray.as_mut() else { return };
        if t.parent == bar {
            return;
        }
        t.parent = bar;
        let target = if bar == NONE { self.root } else { bar };
        for i in &mut t.icons {
            i.parent = target;
            i.at = None;
            let _ = self.conn.unmap_window(i.win);
            let _ = self.conn.reparent_window(i.win, target, -(size as i16) - 10, 0);
        }
        self.dirty_bar = true;
    }

    /// Before a bar window is destroyed: move the icons out, or they'd be
    /// destroyed with it.
    pub fn tray_park(&mut self, bar: Window) {
        let root = self.root;
        let Some(t) = self.tray.as_mut().filter(|t| t.parent == bar && bar != NONE) else { return };
        t.parent = NONE;
        for i in &mut t.icons {
            i.parent = root;
            i.at = None;
            let _ = self.conn.unmap_window(i.win);
            let _ = self.conn.reparent_window(i.win, root, -100, -100);
        }
    }

    fn tray_acquire(&mut self) -> Result<(), String> {
        let screen = self.conn.setup().roots.iter().position(|s| s.root == self.root).unwrap_or(0);
        let sel = self.intern(&format!("_NET_SYSTEM_TRAY_S{screen}"));
        let other = self.conn.get_selection_owner(sel).ok().and_then(|c| c.reply().ok()).map_or(NONE, |r| r.owner);
        if other != NONE {
            return Err(format!("another system tray (window 0x{other:x}) is running; not starting the built-in one"));
        }
        let owner = self.conn.generate_id().map_err(|e| e.to_string())?;
        let aux = CreateWindowAux::new().override_redirect(1).event_mask(EventMask::STRUCTURE_NOTIFY);
        self.conn
            .create_window(0, owner, self.root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux)
            .map_err(|e| e.to_string())?;
        let a = &self.atoms;
        // horizontal; icons should use our visual (they draw on the bar's background)
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            owner,
            a._NET_SYSTEM_TRAY_ORIENTATION,
            AtomEnum::CARDINAL,
            &[0],
        );
        let _ = self.conn.change_property32(
            PropMode::REPLACE,
            owner,
            a._NET_SYSTEM_TRAY_VISUAL,
            AtomEnum::VISUALID,
            &[self.visual],
        );
        let _ = self.conn.set_selection_owner(owner, sel, x11rb::CURRENT_TIME);
        let now = self.conn.get_selection_owner(sel).ok().and_then(|c| c.reply().ok()).map_or(NONE, |r| r.owner);
        if now != owner {
            let _ = self.conn.destroy_window(owner);
            return Err("could not take the system tray selection".into());
        }
        let ev = ClientMessageEvent::new(32, self.root, a.MANAGER, [x11rb::CURRENT_TIME, sel, owner, 0, 0]);
        let _ = self.conn.send_event(false, self.root, EventMask::STRUCTURE_NOTIFY, ev);
        crate::log::info!("tray", "system tray started (_NET_SYSTEM_TRAY_S{screen})");
        self.tray = Some(Tray { owner, parent: NONE, icons: vec![] });
        Ok(())
    }

    fn tray_release(&mut self) {
        let Some(t) = self.tray.take() else { return };
        for i in &t.icons {
            let _ = self.conn.unmap_window(i.win);
            let _ = self.conn.reparent_window(i.win, self.root, 0, 0);
            let _ = self.conn.change_save_set(SetMode::DELETE, i.win);
        }
        // destroying the owner gives up the selection
        let _ = self.conn.destroy_window(t.owner);
        crate::log::info!("tray", "system tray stopped");
        self.dirty_bar = true;
    }

    fn xembed_mapped(&self, win: Window) -> Option<bool> {
        let r = self.conn.get_property(false, win, self.atoms._XEMBED_INFO, self.atoms._XEMBED_INFO, 0, 2).ok()?;
        let v: Vec<u32> = r.reply().ok()?.value32()?.collect();
        Some(v.get(1).is_some_and(|f| f & XEMBED_MAPPED != 0))
    }

    /// True if `win` looks like a tray icon (it has `_XEMBED_INFO`).
    pub fn is_tray_icon(&self, win: Window) -> bool {
        self.tray.is_some() && self.xembed_mapped(win).is_some()
    }

    pub fn tray_dock(&mut self, win: Window) {
        let Some(t) = self.tray.as_ref() else { return };
        if t.icons.iter().any(|i| i.win == win) {
            return;
        }
        let parent = if t.parent == NONE { self.root } else { t.parent };
        let Ok(Ok(g)) = self.conn.get_geometry(win).map(|c| c.reply()) else { return };
        if self.clients.contains_key(&win) {
            // adopted as a window (e.g. after a restart) before it docked
            self.unmanage(win);
        }
        let mut aux =
            ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE);
        if g.depth == self.depth {
            aux = aux.background_pixel(self.cfg.colors.bar_bg);
        }
        let _ = self.conn.change_window_attributes(win, &aux);
        // if mlcde dies, the server puts the icon back on the root window
        let _ = self.conn.change_save_set(SetMode::INSERT, win);
        let size = self.tray_icon_size().max(1) as u32;
        let _ = self.conn.unmap_window(win);
        let _ = self.conn.reparent_window(win, parent, -(size as i16) - 10, 0);
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().width(size).height(size));
        // with no _XEMBED_INFO, assume the icon wants to be shown
        let mapped = self.xembed_mapped(win).unwrap_or(true);
        let ev = ClientMessageEvent::new(
            32,
            win,
            self.atoms._XEMBED,
            [x11rb::CURRENT_TIME, XEMBED_EMBEDDED_NOTIFY, 0, parent, 0],
        );
        let _ = self.conn.send_event(false, win, EventMask::NO_EVENT, ev);
        let name = self.text_prop(win, self.atoms._NET_WM_NAME);
        crate::log::info!("tray", "docked 0x{win:x} {name:?}");
        if let Some(t) = self.tray.as_mut() {
            t.icons.push(Icon { win, mapped, parent, at: None });
        }
        self.dirty_bar = true;
    }

    fn tray_forget(&mut self, win: Window) {
        let Some(t) = self.tray.as_mut() else { return };
        let n = t.icons.len();
        t.icons.retain(|i| i.win != win);
        if t.icons.len() != n {
            crate::log::debug!("tray", "icon 0x{win:x} gone");
            self.dirty_bar = true;
        }
    }

    /// Places the shown icons from `x` in the tray bar; unmaps the others.
    pub fn tray_place(&mut self, x: i32) {
        let size = self.tray_icon_size();
        let (top, h) = self.bar_island();
        let y = top + (h - size) / 2;
        let Some(t) = self.tray.as_mut() else { return };
        let mut x = x;
        for i in &mut t.icons {
            if !i.mapped {
                if i.at.take().is_some() {
                    let _ = self.conn.unmap_window(i.win);
                }
                continue;
            }
            if i.at != Some((x, y, size)) {
                let aux = ConfigureWindowAux::new().x(x).y(y).width(size as u32).height(size as u32);
                let _ = self.conn.configure_window(i.win, &aux);
                let _ = self.conn.map_window(i.win);
                i.at = Some((x, y, size));
            }
            x += size + SPACING;
        }
    }

    /// Handles tray-related events; true if the event was consumed.
    pub fn tray_event(&mut self, ev: &Event) -> bool {
        let Some(t) = self.tray.as_ref() else { return false };
        let is_icon = |w: Window| t.icons.iter().any(|i| i.win == w);
        match ev {
            Event::ClientMessage(e) if e.window == t.owner && e.type_ == self.atoms._NET_SYSTEM_TRAY_OPCODE => {
                let d = e.data.as_data32();
                if d[1] == REQUEST_DOCK {
                    self.tray_dock(d[2]);
                }
                true
            }
            Event::SelectionClear(e) if e.owner == t.owner => {
                // another tray took over: it re-docks the icons itself
                crate::log::info!("tray", "another system tray took over");
                if let Some(t) = self.tray.take() {
                    let _ = self.conn.destroy_window(t.owner);
                }
                self.dirty_bar = true;
                true
            }
            Event::DestroyNotify(e) if is_icon(e.window) => {
                self.tray_forget(e.window);
                true
            }
            Event::ReparentNotify(e) if is_icon(e.window) => {
                let ours = t.icons.iter().any(|i| i.win == e.window && i.parent == e.parent);
                if !ours {
                    self.tray_forget(e.window);
                }
                true
            }
            Event::UnmapNotify(e) if is_icon(e.window) => true,
            Event::MapRequest(e) if is_icon(e.window) => true,
            Event::ConfigureRequest(e) if is_icon(e.window) => true,
            Event::ConfigureNotify(e) if is_icon(e.window) => {
                // icons that resize themselves are put back to the tray size
                let size = self.tray_icon_size();
                if (e.width as i32, e.height as i32) != (size, size)
                    && let Some(i) = self.tray.as_mut().and_then(|t| t.icons.iter_mut().find(|i| i.win == e.window))
                {
                    i.at = None;
                    self.dirty_bar = true;
                }
                true
            }
            Event::PropertyNotify(e) if is_icon(e.window) => {
                if e.atom == self.atoms._XEMBED_INFO {
                    let mapped = self.xembed_mapped(e.window).unwrap_or(true);
                    if let Some(i) = self.tray.as_mut().and_then(|t| t.icons.iter_mut().find(|i| i.win == e.window))
                        && i.mapped != mapped
                    {
                        i.mapped = mapped;
                        self.dirty_bar = true;
                    }
                }
                true
            }
            _ => false,
        }
    }
}
