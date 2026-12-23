//! Desktop notifications (issue #24): mlcde serves
//! `org.freedesktop.Notifications` on the session bus, unless another
//! daemon (dunst, mako, xfce4-notifyd...) already does, and shows popups in
//! a corner of the focused monitor.
//!
//! A thread owns the D-Bus connection (see `dbus.rs`): it answers the
//! methods, assigns ids, and hands each notification to the main loop
//! through a channel and the shared wake-up pipe. The main loop runs the
//! `notification` hooks (which can dismiss it), then draws the popups.
//! Signals (NotificationClosed, ActionInvoked) are sent from the main thread.
//!
//! We request the name with ALLOW_REPLACEMENT, so a daemon started later
//! with --replace (or that requests REPLACE_EXISTING) takes over cleanly.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use x11rb::NONE;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, StackMode, Window, WindowClass,
};

use crate::dbus::{self, Message, Writer};
use crate::draw::{Canvas, mix};
use crate::layout::Rect;
use crate::wallpaper::POPUP_RADIUS;
use crate::wm::{Arg, Core};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const HISTORY: usize = 50;

/// Why a notification closed (the spec's reason codes).
#[derive(Clone, Copy)]
pub enum Reason {
    Expired = 1,
    Dismissed = 2,
    Closed = 3,
}

#[derive(Clone, Debug)]
pub struct Note {
    pub id: u32,
    pub app: String,
    pub summary: String,
    pub body: String,
    /// 0 low, 1 normal, 2 critical.
    pub urgency: u8,
    /// (key, label) pairs.
    pub actions: Vec<(String, String)>,
    /// -1: the server's default, 0: never, else milliseconds.
    pub expire_ms: i32,
    pub at: std::time::SystemTime,
}

enum FromBus {
    /// We own the name; signals go out through this.
    Ready(dbus::Sender),
    Notify(Note),
    Close(u32),
    /// We lost (or never got) the name; the string says why.
    Gone(String),
}

pub struct Popup {
    pub note: Note,
    pub win: Window,
    pub h: i32,
    expires: Option<Instant>,
}

#[derive(Default)]
pub struct State {
    rx: Option<mpsc::Receiver<FromBus>>,
    bus: Option<dbus::Sender>,
    /// Waiting for the hooks to run before they are shown.
    incoming: Vec<Note>,
    pub popups: Vec<Popup>,
    pub history: Vec<Note>,
    pub running: bool,
    pub dirty: bool,
}

/// Body text: drop the simple markup some apps send (`<b>`, `<i>`, `<a href>`)
/// and decode the entities.
pub fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_tag {
            if c == '>' {
                in_tag = false;
            }
            continue;
        }
        if c == '<' {
            // Only a leading letter or '/' starts a markup tag; a bare '<'
            // (as in "1 < 2") is kept as text.
            if chars.peek().map(|&n| n.is_alphabetic() || n == '/').unwrap_or(false) {
                in_tag = true;
                continue;
            }
        }
        out.push(c);
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn bus_thread(tx: mpsc::Sender<FromBus>, wake: i32) {
    // false once the main loop stopped listening: then we exit, which closes
    // the connection and releases the name
    let send = |m: FromBus| {
        let ok = tx.send(m).is_ok();
        // SAFETY: one byte to the main loop's own wake-up pipe.
        unsafe { libc::write(wake, [1u8].as_ptr() as *const libc::c_void, 1) };
        ok
    };
    let mut conn = match dbus::Conn::session() {
        Ok(c) => c,
        Err(e) => {
            send(FromBus::Gone(format!("no session bus: {e}")));
            return;
        }
    };
    // ALLOW_REPLACEMENT | DO_NOT_QUEUE
    let gone = match conn.request_name(NAME, 0x1 | 0x4) {
        Ok(true) => None,
        Ok(false) => Some("another notification daemon is running".to_string()),
        Err(e) => Some(format!("RequestName: {e}")),
    };
    if let Some(why) = gone {
        send(FromBus::Gone(why));
        return;
    }
    if !send(FromBus::Ready(conn.writer.clone())) {
        return;
    }
    crate::log::info!("notify", "serving {NAME} as {}", conn.unique_name);
    let next_id = Arc::new(AtomicU32::new(1));
    loop {
        let m = match conn.read() {
            Ok(m) => m,
            Err(e) => {
                send(FromBus::Gone(e));
                return;
            }
        };
        if m.kind == dbus::SIGNAL {
            if m.member == "NameLost" && m.body().str().is_ok_and(|n| n == NAME) {
                send(FromBus::Gone("another notification daemon took over".into()));
                return;
            }
            continue;
        }
        if m.kind != dbus::METHOD_CALL {
            continue;
        }
        let reply = match handle_call(&m, &next_id) {
            Ok((reply, event)) => {
                if let Some(e) = event
                    && !send(e)
                {
                    return;
                }
                reply
            }
            Err(e) => Message::error(&m, "org.freedesktop.DBus.Error.InvalidArgs", &e),
        };
        if m.flags & dbus::NO_REPLY_EXPECTED == 0 {
            let _ = conn.writer.send(&reply);
        }
    }
}

fn handle_call(m: &Message, next_id: &AtomicU32) -> Result<(Message, Option<FromBus>), String> {
    let empty = || Message::method_return(m, "", Writer::default());
    match (m.interface.as_str(), m.member.as_str()) {
        ("org.freedesktop.Notifications" | "", "Notify") => {
            let mut r = m.body();
            let app = r.str()?;
            let replaces = r.u32()?;
            let _icon = r.str()?;
            let summary = r.str()?;
            let body = r.str()?;
            let flat = r.str_array()?;
            let mut urgency = 1;
            r.dict_sv(|k, r, sig| {
                if k == "urgency" && sig == "y" {
                    urgency = r.byte()?;
                    return Ok(true);
                }
                Ok(false)
            })?;
            let expire_ms = r.i32()?;
            let id = if replaces != 0 {
                // an id we never gave out must not collide with a later one
                next_id.fetch_max(replaces.saturating_add(1), Ordering::Relaxed);
                replaces
            } else {
                next_id.fetch_add(1, Ordering::Relaxed)
            };
            let actions = flat.as_chunks::<2>().0.iter().map(|[k, l]| (k.clone(), l.clone())).collect();
            let note = Note {
                id,
                app,
                summary,
                body: plain(&body),
                urgency: urgency.min(2),
                actions,
                expire_ms,
                at: std::time::SystemTime::now(),
            };
            let mut w = Writer::default();
            w.u32(id);
            Ok((Message::method_return(m, "u", w), Some(FromBus::Notify(note))))
        }
        ("org.freedesktop.Notifications" | "", "CloseNotification") => {
            let id = m.body().u32()?;
            Ok((empty(), Some(FromBus::Close(id))))
        }
        ("org.freedesktop.Notifications" | "", "GetCapabilities") => {
            let mut w = Writer::default();
            w.str_array(&["body", "actions", "persistence"]);
            Ok((Message::method_return(m, "as", w), None))
        }
        ("org.freedesktop.Notifications" | "", "GetServerInformation") => {
            let mut w = Writer::default();
            w.str("mlcde").str("mlcde").str(env!("CARGO_PKG_VERSION")).str("1.2");
            Ok((Message::method_return(m, "ssss", w), None))
        }
        ("org.freedesktop.DBus.Peer", "Ping") => Ok((empty(), None)),
        ("org.freedesktop.DBus.Introspectable", "Introspect") => {
            let mut w = Writer::default();
            w.str(INTROSPECT);
            Ok((Message::method_return(m, "s", w), None))
        }
        _ => Ok((
            Message::error(m, "org.freedesktop.DBus.Error.UnknownMethod", &format!("no method {}", m.member)),
            None,
        )),
    }
}

const INTROSPECT: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
 <interface name="org.freedesktop.Notifications">
  <method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method>
  <method name="CloseNotification"><arg type="u" direction="in"/></method>
  <method name="GetCapabilities"><arg type="as" direction="out"/></method>
  <method name="GetServerInformation"><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/></method>
  <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
  <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
 </interface>
</node>"#;

const PAD: i32 = 14;
const GAP: i32 = 10;
/// The round badge with the icon.
const BADGE: i32 = 34;

impl Core {
    /// Starts or stops the daemon to match the config.
    pub fn notify_sync(&mut self) {
        let want = self.cfg.notifications.enabled;
        if want && !self.notes.running {
            let (tx, rx) = mpsc::channel();
            let wake = self.shots.waker();
            if let Err(e) = std::thread::Builder::new().name("mlcde-dbus".into()).spawn(move || bus_thread(tx, wake)) {
                crate::log::warn!("notify", "cannot start: {e}");
                return;
            }
            self.notes.rx = Some(rx);
            self.notes.running = true;
        } else if !want && self.notes.running {
            self.notify_stop("turned off");
        }
    }

    fn notify_stop(&mut self, why: &str) {
        if let Some(b) = self.notes.bus.take() {
            // the thread's read fails and it exits, releasing the name
            b.close();
        }
        self.notes.rx = None;
        self.notes.running = false;
        for p in std::mem::take(&mut self.notes.popups) {
            let _ = self.conn.destroy_window(p.win);
        }
        crate::log::info!("notify", "not serving notifications: {why}");
    }

    /// Takes what the bus thread sent (called when the wake-up pipe is readable).
    pub fn notify_poll(&mut self) {
        let Some(rx) = &self.notes.rx else { return };
        let msgs: Vec<FromBus> = rx.try_iter().collect();
        for m in msgs {
            match m {
                FromBus::Ready(s) => self.notes.bus = Some(s),
                FromBus::Notify(n) => {
                    crate::log::debug!("notify", "#{} from {:?}: {:?}", n.id, n.app, n.summary);
                    let args = vec![
                        Arg::Str(n.app.clone()),
                        Arg::Str(n.summary.clone()),
                        Arg::Str(n.body.clone()),
                        Arg::Str(["low", "normal", "critical"][n.urgency as usize].into()),
                        Arg::Int(n.id as i64),
                    ];
                    self.emit("notification", args);
                    self.notes.incoming.push(n);
                    self.notes.dirty = true;
                }
                FromBus::Close(id) => self.notify_close(id, Reason::Closed),
                FromBus::Gone(why) => self.notify_stop(&why),
            }
        }
    }

    fn bus_signal(&self, member: &str, sig: &str, body: Writer) {
        if let Some(b) = &self.notes.bus {
            let _ = b.send(&Message::signal(PATH, NAME, member, sig, body));
        }
    }

    /// Closes a notification (popup and pending), telling the app why.
    pub fn notify_close(&mut self, id: u32, reason: Reason) {
        let before = self.notes.popups.len() + self.notes.incoming.len();
        if let Some(i) = self.notes.popups.iter().position(|p| p.note.id == id) {
            let p = self.notes.popups.remove(i);
            let _ = self.conn.destroy_window(p.win);
        }
        self.notes.incoming.retain(|n| n.id != id);
        if self.notes.popups.len() + self.notes.incoming.len() != before {
            let mut w = Writer::default();
            w.u32(id).u32(reason as u32);
            self.bus_signal("NotificationClosed", "uu", w);
            self.notes.dirty = true;
        }
    }

    /// From Lua: dismiss one (or all) notifications.
    pub fn notify_dismiss(&mut self, id: Option<u32>) {
        let ids: Vec<u32> = match id {
            Some(i) => vec![i],
            None => {
                self.notes.popups.iter().map(|p| p.note.id).chain(self.notes.incoming.iter().map(|n| n.id)).collect()
            }
        };
        for i in ids {
            self.notify_close(i, Reason::Dismissed);
        }
    }

    /// Shows what the hooks let through and lays out the popups. Runs after
    /// the hooks (in the drawing phase of the main loop).
    pub fn notify_update(&mut self) {
        if !self.notes.dirty {
            return;
        }
        self.notes.dirty = false;
        for n in std::mem::take(&mut self.notes.incoming) {
            self.notes.history.insert(0, n.clone());
            self.notes.history.truncate(HISTORY);
            let cfg = &self.cfg.notifications;
            let expires = match n.expire_ms {
                0 => None,
                _ if n.urgency == 2 && n.expire_ms < 0 => None,
                ms if ms > 0 => Some(Instant::now() + Duration::from_millis(ms as u64)),
                _ => Some(Instant::now() + Duration::from_secs_f64(cfg.timeout.max(0.5))),
            };
            // a replacement takes the old popup's place
            if let Some(p) = self.notes.popups.iter_mut().find(|p| p.note.id == n.id) {
                p.note = n;
                p.expires = expires;
                p.h = 0;
                continue;
            }
            self.notes.popups.insert(0, Popup { note: n, win: NONE, h: 0, expires });
        }
        let max = self.cfg.notifications.max_visible.max(1);
        while self.notes.popups.len() > max {
            let Some(p) = self.notes.popups.pop() else { break };
            let _ = self.conn.destroy_window(p.win);
            // still in the history; it just isn't shown
        }
        self.notify_layout();
    }

    /// The title and the wrapped body: (text, is the title).
    fn notify_lines(&mut self, n: &Note, width: i32) -> Vec<(String, bool)> {
        let mut lines = vec![];
        let title = if n.summary.is_empty() { n.app.clone() } else { n.summary.clone() };
        lines.push((self.bold.truncate(&title, width), true));
        for para in n.body.lines().filter(|l| !l.trim().is_empty()) {
            let mut cur = String::new();
            for word in para.split_whitespace() {
                let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
                if self.font.text_width(&cand) > width && !cur.is_empty() {
                    lines.push((std::mem::take(&mut cur), false));
                    cur = word.to_string();
                } else {
                    cur = cand;
                }
            }
            if !cur.is_empty() {
                lines.push((self.font.truncate(&cur, width), false));
            }
            if lines.len() > 6 {
                break;
            }
        }
        if lines.len() > 6 {
            lines.truncate(6);
            if let Some(l) = lines.last_mut() {
                l.0 = self.font.truncate(&format!("{}…", l.0), width);
            }
        }
        lines
    }

    fn notify_layout(&mut self) {
        let cfg = self.cfg.notifications.clone();
        let mi = self.mon.min(self.monitors.len().saturating_sub(1));
        let Some(area) = self.monitors.get(mi).map(|_| self.work_area(mi)) else { return };
        let w = cfg.width.clamp(120, area.w.max(120));
        let line_h = self.font.height + 3;
        let (right, bottom) = (cfg.position.ends_with("right"), cfg.position.starts_with("bottom"));
        let x = if right { area.x + area.w - w - GAP } else { area.x + GAP };
        let mut y = if bottom { area.y + area.h - GAP } else { area.y + GAP };
        let c = self.cfg.colors.clone();
        for i in 0..self.notes.popups.len() {
            let note = self.notes.popups[i].note.clone();
            let tx = PAD + BADGE + 12;
            let lines = self.notify_lines(&note, w - tx - PAD);
            // the app's name on top, unless it already is the title
            let app = if note.summary.is_empty() { String::new() } else { self.font.truncate(&note.app, w - tx - PAD) };
            let n_lines = lines.len() as i32 + !app.is_empty() as i32;
            let text_h = n_lines * line_h - 3;
            let h = text_h.max(BADGE) + 2 * PAD;
            let top = if bottom { y - h } else { y };
            if self.notes.popups[i].win == NONE {
                let Ok(win) = self.conn.generate_id() else { continue };
                let aux = CreateWindowAux::new()
                    .override_redirect(1)
                    .background_pixel(c.menu_bg)
                    .event_mask(EventMask::EXPOSURE | EventMask::BUTTON_PRESS);
                let _ = self.conn.create_window(
                    self.depth,
                    win,
                    self.root,
                    x as i16,
                    top as i16,
                    w as u16,
                    h as u16,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    self.visual,
                    &aux,
                );
                self.mark_popup(win);
                self.round_popup(win, w, h);
                let _ = self.conn.map_window(win);
                self.notes.popups[i].win = win;
            }
            let p = &mut self.notes.popups[i];
            p.h = h;
            let win = p.win;
            self.round_popup(win, w, h);
            let aux =
                ConfigureWindowAux::new().x(x).y(top).width(w as u32).height(h as u32).stack_mode(StackMode::ABOVE);
            let _ = self.conn.configure_window(win, &aux);
            let soft = mix(c.dim_fg, c.menu_fg, 0.30);
            let (hue, icon) = match note.urgency {
                2 => (c.urgent_bg, "alert"),
                0 => (soft, "bell"),
                _ => (c.accent_bg, "bell"),
            };
            let mut canvas = Canvas::new(w as usize, h as usize, c.menu_bg);
            let pane = self.pane(c.menu_bg, 0);
            self.glass.fill(&mut canvas, (x, top), Rect::new(0, 0, w, h), pane, 0.05);
            if note.urgency == 2 {
                canvas.round_outline(0, 0, w, h, POPUP_RADIUS, 1, hue);
            } else {
                canvas.round_edge(0, 0, w, h, POPUP_RADIUS, 0xffffff, 70, 24);
            }
            canvas.round_rect_alpha(PAD, PAD, BADGE, BADGE, BADGE / 2, hue, 46);
            let k = 18;
            crate::icons::draw(&mut canvas, icon, PAD + (BADGE - k) / 2, PAD + (BADGE - k) / 2, k, hue);
            let mut ty = (h - text_h) / 2;
            if !app.is_empty() {
                canvas.text_at(&mut self.font, tx, ty, &app, soft);
                ty += line_h;
            }
            for (text, title) in &lines {
                if *title {
                    canvas.text_at(&mut self.bold, tx, ty, text, c.menu_fg);
                } else {
                    canvas.text_at(&mut self.font, tx, ty, text, mix(c.menu_fg, c.dim_fg, 0.25));
                }
                ty += line_h;
            }
            canvas.put(&self.conn, win, self.gc, self.depth);
            y = if bottom { top - GAP } else { top + h + GAP };
        }
    }

    /// Popups whose time is up.
    pub fn notify_expire(&mut self) {
        let now = Instant::now();
        let due: Vec<u32> =
            self.notes.popups.iter().filter(|p| p.expires.is_some_and(|t| t <= now)).map(|p| p.note.id).collect();
        for id in due {
            self.notify_close(id, Reason::Expired);
        }
    }

    /// The popups' windows, bottom to top.
    pub fn notify_windows(&self) -> Vec<Window> {
        self.notes.popups.iter().map(|p| p.win).filter(|&w| w != NONE).collect()
    }

    /// True while we own the name on the bus.
    pub fn notify_serving(&self) -> bool {
        self.notes.bus.is_some()
    }

    pub fn notify_deadline(&self) -> Option<Instant> {
        self.notes.popups.iter().filter_map(|p| p.expires).min()
    }

    /// A click on a popup: left runs its default action, any button closes it.
    /// True if `win` was a popup.
    pub fn notify_click(&mut self, win: Window, button: u8) -> bool {
        let Some(p) = self.notes.popups.iter().find(|p| p.win == win) else { return false };
        let id = p.note.id;
        if button == 1 && p.note.actions.iter().any(|a| a.0 == "default") {
            let mut w = Writer::default();
            w.u32(id).str("default");
            self.bus_signal("ActionInvoked", "us", w);
        }
        self.notify_close(id, Reason::Dismissed);
        true
    }

    pub fn notify_expose(&mut self, win: Window) -> bool {
        if self.notes.popups.iter().any(|p| p.win == win) {
            self.notes.dirty = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn markup_is_stripped() {
        assert_eq!(super::plain("<b>Hi</b> &amp; <a href=\"x\">bye</a> 1 &lt; 2"), "Hi & bye 1 < 2");
    }
}
