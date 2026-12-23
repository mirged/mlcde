//! Rules for fullscreen windows: who may become one unasked, what is stacked
//! above what, and which windows may take the focus from one.
//!
//! * A fullscreen window covers its monitor while it, or one of its own
//!   dialogs, has the focus, or while the focus is on another monitor. When
//!   something else on its monitor is focused it stays fullscreen but goes
//!   behind the other windows, and comes back when it is focused again.
//! * There is one per monitor (classic: per workspace). When another window
//!   becomes fullscreen there, the one before goes back to its normal place.
//! * An app in the background can't become fullscreen over the one in use: it
//!   is marked urgent.
//! * Its dialogs are above it, not hidden below.
//! * A window that opens by itself meanwhile doesn't take the keyboard: it is
//!   marked urgent. One you just launched, or from the same application, does.
//! * An app that opens already fullscreen is only obeyed if it looks like a
//!   game (`fullscreen_on_open`).

use std::time::{Duration, Instant};

use x11rb::protocol::xproto::{AtomEnum, PropMode, Window};
use x11rb::wrapper::ConnectionExt as _;

use crate::wm::Core;

/// A fullscreen request this soon after opening wasn't made by the user.
const OPENING: Duration = Duration::from_millis(700);
/// A window that opens this long after a launch is what was launched.
const LAUNCHING: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnOpen {
    Allow,
    /// Only windows that look like games.
    Games,
    Deny,
}

impl OnOpen {
    pub fn parse(s: &str) -> Option<OnOpen> {
        Some(match s {
            "allow" => OnOpen::Allow,
            "games" => OnOpen::Games,
            "deny" => OnOpen::Deny,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            OnOpen::Allow => "allow",
            OnOpen::Games => "games",
            OnOpen::Deny => "deny",
        }
    }
}

/// Steam/Proton, Wine and gamescope windows; other games are told by
/// `_NET_WM_BYPASS_COMPOSITOR = 1`, which SDL and GLFW set.
fn game_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("steam_app_") || c.ends_with(".exe") || c == "gamescope"
}

impl Core {
    /// Whether `win`, which just opened, may make itself fullscreen.
    fn may_open_fullscreen(&self, win: Window) -> bool {
        match self.cfg.fullscreen_on_open {
            OnOpen::Allow => true,
            OnOpen::Deny => false,
            OnOpen::Games => {
                self.prop32(win, self.atoms._NET_WM_BYPASS_COMPOSITOR, 1).first() == Some(&1)
                    || self.clients.get(&win).is_some_and(|c| game_class(&c.class) || game_class(&c.instance))
            }
        }
    }

    /// The client asks to be fullscreen (or not). `opening`: it was mapped
    /// with the state already set.
    pub fn fullscreen_request(&mut self, win: Window, on: bool, opening: bool) {
        let Some(c) = self.clients.get(&win) else { return };
        // windows found at startup keep the state they had
        let fresh = self.started && (opening || c.managed_at.elapsed() < OPENING);
        if on && fresh && !c.fullscreen && !self.may_open_fullscreen(win) {
            crate::log::info!("wm", "{win:#x} ({}) opened fullscreen by itself: refused", c.class);
            self.refuse_fullscreen(win);
            return;
        }
        if on && self.started && !c.fullscreen && !self.may_replace_fullscreen(win) {
            crate::log::info!("wm", "{win:#x} ({}) wants fullscreen in the background: refused", c.class);
            self.refuse_fullscreen(win);
            self.set_urgent(win, true);
            return;
        }
        self.set_fullscreen(win, on);
    }

    fn refuse_fullscreen(&mut self, win: Window) {
        let fs = self.atoms._NET_WM_STATE_FULLSCREEN;
        let Some(c) = self.clients.get_mut(&win) else { return };
        c.net_state.retain(|&a| a != fs);
        // written even if unchanged, so the client sees the answer
        let _ =
            self.conn.change_property32(PropMode::REPLACE, win, self.atoms._NET_WM_STATE, AtomEnum::ATOM, &c.net_state);
    }

    /// Whether `win` may take the place of the fullscreen window in use on its
    /// monitor, if there is one: it has the focus itself, or would get it.
    fn may_replace_fullscreen(&self, win: Window) -> bool {
        let Some(f) = self.focused.filter(|&f| f != win) else { return true };
        let mi = self.win_monitor(win);
        // (the focus may be on a dialog of the fullscreen window)
        let used = self.clients.keys().any(|&w| {
            w != win && self.win_monitor(w) == mi && self.fullscreen_in_front(w) && (w == f || self.belongs_to(f, w))
        });
        !used || self.may_focus_new(win)
    }

    /// Leaves one fullscreen window per monitor (classic: per workspace), the
    /// newest, and gives it the focus if that was on one it replaces. Called
    /// before the windows are laid out, so both change in one go.
    pub fn one_fullscreen_each(&mut self) {
        let mut fulls: Vec<(Window, usize, Instant)> = self
            .clients
            .values()
            .filter(|c| c.fullscreen)
            .map(|c| (c.win, if self.tectonic() { self.world_monitor(c.win).unwrap_or(0) } else { c.ws }, c.fs_at))
            .collect();
        if fulls.len() < 2 {
            return;
        }
        fulls.sort_by_key(|&(w, _, at)| (std::cmp::Reverse(at), self.focused != Some(w)));
        let mut kept: Vec<(Window, usize)> = vec![];
        for (w, place, _) in fulls {
            // (a fullscreen dialog leaves its own window as it is)
            let Some(&(by, _)) = kept.iter().find(|k| k.1 == place && !self.belongs_to(k.0, w)) else {
                kept.push((w, place));
                continue;
            };
            crate::log::info!("wm", "{w:#x} leaves fullscreen: {by:#x} takes its monitor");
            let focused = self.focused == Some(w);
            self.set_fullscreen(w, false);
            if focused {
                self.focus(Some(by));
            }
        }
    }

    /// The monitor a window is on, in either mode.
    pub fn win_monitor(&self, win: Window) -> Option<usize> {
        if self.tectonic() { self.world_monitor(win) } else { self.ws_monitor(self.clients.get(&win)?.ws) }
    }

    /// `win` belongs to `owner`: its dialog (of any depth), or a floating
    /// window of the same process.
    fn belongs_to(&self, win: Window, owner: Window) -> bool {
        let Some(c) = self.clients.get(&win) else { return false };
        let mut up = c.transient_for;
        for _ in 0..8 {
            match up {
                Some(p) if p == owner => return true,
                Some(p) => up = self.clients.get(&p).and_then(|c| c.transient_for),
                None => break,
            }
        }
        c.floating && !c.fullscreen && c.pid.is_some() && c.pid == self.clients.get(&owner).and_then(|o| o.pid)
    }

    /// Whether a fullscreen window is in front on its monitor.
    pub fn fullscreen_in_front(&self, win: Window) -> bool {
        if !self.clients.get(&win).is_some_and(|c| c.fullscreen) || !self.is_visible(win) {
            return false;
        }
        match self.focused {
            Some(f) if f != win && !self.belongs_to(f, win) => self.win_monitor(f) != self.win_monitor(win),
            _ => true,
        }
    }

    /// Splits the fullscreen windows into those behind everything and the top
    /// layer (each followed by its dialogs, which are taken out of `floats`).
    pub fn stack_fullscreen(&self, mut fulls: Vec<Window>, floats: &mut Vec<Window>) -> (Vec<Window>, Vec<Window>) {
        // most recently focused last
        let rank = |w: &Window| {
            let ws = self.clients.get(w).and_then(|c| self.workspaces.get(c.ws));
            ws.and_then(|ws| ws.history.iter().position(|h| h == w)).map_or(0, |i| i + 1)
        };
        fulls.sort_by_key(rank);
        let (front, back): (Vec<Window>, Vec<Window>) = fulls.into_iter().partition(|&w| self.fullscreen_in_front(w));
        let mut top = vec![];
        for w in front {
            top.push(w);
            let (own, rest) = floats.iter().partition(|&&f| self.belongs_to(f, w));
            *floats = rest;
            top.extend::<Vec<Window>>(own);
        }
        (back, top)
    }

    /// Whether a window that just opened may take the focus.
    pub fn may_focus_new(&self, win: Window) -> bool {
        let Some(f) = self.focused.filter(|&f| f != win && self.fullscreen_in_front(f)) else { return true };
        let (Some(c), Some(fc)) = (self.clients.get(&win), self.clients.get(&f)) else { return true };
        c.fullscreen
            || self.belongs_to(win, f)
            || (c.pid.is_some() && c.pid == fc.pid)
            || self.launched_at.is_some_and(|t| t.elapsed() < LAUNCHING)
    }

    /// A program is being started: by the user, if a key or a menu was used just now.
    pub fn note_launch(&mut self) {
        if self.input_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            self.launched_at = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn games_by_class() {
        for c in ["steam_app_570", "Game.exe", "gamescope"] {
            assert!(super::game_class(c), "{c}");
        }
        for c in ["firefox-esr", "Alacritty", "steam", "exe"] {
            assert!(!super::game_class(c), "{c}");
        }
    }
}
