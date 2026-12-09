//! Game mode (#41): less WM work while a game has the screen.
//!
//! On automatically while the focused window is fullscreen on its monitor
//! or asks for `_NET_WM_BYPASS_COMPOSITOR = 1`, or when forced from Lua with
//! `de.gamemode(true)`. While on:
//!
//! * the compositor is suspended (see `Core::comp_bypassed`), unless the
//!   game asked to be composited (`_NET_WM_BYPASS_COMPOSITOR = 2`);
//! * the bar on the game's monitor isn't redrawn (the game covers it) and
//!   bar widgets update `SLOWDOWN` times less often;
//! * telemetry lines are kept in memory and written when it ends;
//! * the `gamemode` hook runs with `(true, client)` and `(false)`, so a config
//!   can start `gamemoded`, change the CPU governor, mute notifications…

use x11rb::protocol::xproto::Window;

use crate::wm::{Arg, Core};

/// Widget timers run this many times slower in game mode.
pub const SLOWDOWN: u32 = 4;

#[derive(Default)]
pub struct Game {
    /// Forced on or off from Lua; None follows the focused window.
    pub forced: Option<bool>,
    /// The game mode in effect: its window (None when forced without one)
    /// and its monitor.
    pub active: Option<(Option<Window>, usize)>,
}

impl Core {
    /// The focused window, if it's a game by the automatic rules.
    fn game_window(&self) -> Option<Window> {
        let w = self.focused?;
        let c = self.clients.get(&w)?;
        if !self.is_visible(w) {
            return None;
        }
        let covers = c.fullscreen && self.monitors.iter().any(|m| c.geom.covers(&m.rect));
        (covers || c.bypass == 1).then_some(w)
    }

    /// Enters or leaves game mode to match the focused window (or the Lua
    /// override). Called once per main-loop turn; cheap when nothing changed.
    pub fn game_update(&mut self) {
        let want = match self.game.forced {
            Some(false) => None,
            Some(true) => Some(self.game_window().or(self.focused)),
            None => self.game_window().map(Some),
        };
        let mon = |c: &Core, w: Option<Window>| {
            w.and_then(|w| c.clients.get(&w)).and_then(|cl| c.ws_monitor(cl.ws)).unwrap_or(c.mon)
        };
        let next = want.map(|w| (w, mon(self, w)));
        if next == self.game.active {
            return;
        }
        let was = self.game.active.is_some();
        self.game.active = next;
        match next {
            Some((w, mi)) if !was => {
                crate::log::info!("wm", "game mode on (monitor {mi})");
                self.telemetry.hold = true;
                self.emit("gamemode", vec![Arg::Bool(true), w.map_or(Arg::Nil, Arg::Client)]);
            }
            Some(_) => {} // another game window, or it moved monitor
            None => {
                crate::log::info!("wm", "game mode off");
                self.telemetry.hold = false;
                self.telemetry.flush();
                self.dirty_bar = true; // the skipped bar is stale
                self.emit("gamemode", vec![Arg::Bool(false)]);
            }
        }
    }

    /// The monitor whose bar isn't drawn because a game covers it.
    pub fn game_monitor(&self) -> Option<usize> {
        self.game.active.map(|(_, mi)| mi)
    }

    /// Whether game mode wants the compositor out of the way.
    pub fn game_wants_bypass(&self) -> bool {
        match self.game.active {
            Some((Some(w), _)) => self.clients.get(&w).is_none_or(|c| c.bypass != 2),
            Some((None, _)) => true,
            None => false,
        }
    }
}
