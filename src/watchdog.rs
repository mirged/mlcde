//! Stops Lua code that runs too long (issue #1).
//!
//! Everything in Lua runs on the main loop thread, so a script that never
//! returns (`while true do end`) would freeze the whole session. Each entry
//! from Rust into Lua takes a [`guard`], which arms a deadline; an instruction
//! count hook raises an error once it has passed. The error goes through the
//! usual Lua error reporting (bar + log) and the session keeps running.

use std::cell::Cell;
use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, VmState};

/// How often (in Lua VM instructions) the hook checks the clock.
const CHECK_EVERY: u32 = 20_000;

thread_local! {
    static DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
    /// None = no limit.
    static LIMIT: Cell<Option<Duration>> = const { Cell::new(Some(Duration::from_secs(2))) };
    static TIGHT: Cell<bool> = const { Cell::new(false) };
}

pub fn install(lua: &Lua) -> mlua::Result<()> {
    set_hook(lua, false)
}

/// Normally the hook runs every [`CHECK_EVERY`] instructions. Once a deadline
/// has passed it runs on every instruction until the script is out: a loop
/// like `while true do pcall(f) end` catches the error inside `pcall`, and
/// only a check between two calls stops it.
fn set_hook(lua: &Lua, tight: bool) -> mlua::Result<()> {
    TIGHT.set(tight);
    let triggers = HookTriggers::new().every_nth_instruction(if tight { 1 } else { CHECK_EVERY });
    lua.set_global_hook(triggers, hook)?;
    lua.set_hook(triggers, hook)
}

fn hook(lua: &Lua, _: &mlua::debug::Debug) -> mlua::Result<VmState> {
    match DEADLINE.get() {
        Some(d) if Instant::now() > d => {
            if !TIGHT.get() {
                let _ = set_hook(lua, true);
            }
            let secs = LIMIT.get().map_or(0.0, |l| l.as_secs_f64());
            Err(mlua::Error::runtime(format!(
                "script ran for more than {secs} s and was stopped (de.config{{ lua_timeout = ... }})"
            )))
        }
        _ => {
            if TIGHT.get() {
                let _ = set_hook(lua, false);
            }
            Ok(VmState::Continue)
        }
    }
}

/// `secs <= 0` disables the limit.
pub fn set_limit(secs: f64) {
    LIMIT.set((secs > 0.0 && secs.is_finite()).then(|| Duration::from_secs_f64(secs)));
}

pub fn limit() -> f64 {
    LIMIT.get().map_or(0.0, |d| d.as_secs_f64())
}

/// Arms the deadline until dropped. Nested guards keep the outer deadline.
#[must_use]
pub struct Guard(bool);

impl Drop for Guard {
    fn drop(&mut self) {
        if self.0 {
            DEADLINE.set(None);
        }
    }
}

/// A guard for an ordinary call into Lua (hooks, timers, IPC, layouts).
pub fn guard() -> Guard {
    guard_scaled(1)
}

/// A guard allowing `factor` times the usual limit (config loading, which may
/// legitimately run slow commands at startup).
pub fn guard_scaled(factor: u32) -> Guard {
    if DEADLINE.get().is_some() {
        return Guard(false);
    }
    match LIMIT.get() {
        Some(l) => {
            DEADLINE.set(Some(Instant::now() + l * factor));
            Guard(true)
        }
        None => Guard(false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_runaway_loop() {
        let lua = Lua::new();
        install(&lua).unwrap();
        set_limit(0.05);
        let _g = guard();
        let e = lua.load("while true do end").exec().unwrap_err();
        assert!(e.to_string().contains("was stopped"), "{e}");
        let e = lua.load("while true do pcall(function() while true do end end) end").exec().unwrap_err();
        assert!(e.to_string().contains("was stopped"), "{e}");
        drop(_g);
        // Without a guard, nothing is limited.
        lua.load("for i = 1, 100000 do end").exec().unwrap();
        set_limit(2.0);
    }
}
