# Issues and improvement suggestions

Review of mlcde (2026-12-21). Issues are defects in existing behavior.
Suggestions are new features, polish, docs or tests.

## Issues

1. **Blocking shell commands can freeze the whole desktop.**
   `de.util.read` and `de.util.run` use `io.popen` on the main loop
   (`lua/settings.lua`, `lua/prelude.lua`). Built-in actions call them:
   volume keys (`de.audio.change`), keyboard apply, locker lookup, and all of
   `mlcde settings`. The Lua watchdog cannot stop a C call that is blocked.
   A stuck `pactl` or `xset` stops all window management.

2. **The menu and launcher ignore the mouse.**
   `on_button_press` returns immediately while a menu is open
   (`src/wm.rs:2452`). You cannot click an item, hover to select, or scroll
   the list. The launcher is keyboard-only.

3. **`Terminal=true` apps break on many terminals.**
   `de.launcher` runs `terminal .. " -e " .. exec` (`lua/prelude.lua:198`).
   The terminal command is not quoted, and `-e` is not accepted by every
   terminal in the default list (`gnome-terminal` uses `--`,
   `xfce4-terminal` uses `-x`). Entries with spaces in `Exec` also break.

4. **Symlink loops in `.desktop` directories.**
   `walk()` recurses when `p.is_dir()` is true (`src/apps.rs:215-230`).
   `is_dir()` follows symlinks, so a symlink cycle in an applications
   directory causes endless recursion and a stack overflow.

5. **Non-default notification actions are unreachable.**
   Actions are parsed (`src/notify.rs:193`), but only the `"default"`
   action can fire, and only on left click (`src/notify.rs:492`). Other
   actions that apps offer ("Next", "Mute", "Open") are never shown.

6. **Notification markup stripping drops text after a bare `<`.**
   `plain()` sets `in_tag = true` on every `<` and only clears it on `>`
   (`src/notify.rs:86-96`). A body such as `1 < 2` becomes `1 `.

7. **`mlcde screenshot` reports success when the file was not written.**
   The CLI polls for the file for `10 + delay` seconds, then prints the path
   and exits 0 even if it never appeared (`src/main.rs:143-157`). A failed
   encode or write is invisible to scripts.

8. **`de.workspace.next(wrap)` ignores `wrap`.**
   It always wraps with a modulo (`lua/prelude.lua:52`), although the
   signature is exposed as `next(wrap)` in `lua/types/de.lua:398`.

9. **Reset in `de.settings` does not restore defaults live.**
   `S.reset` only clears the saved table (`lua/settings.lua:530-534`); the
   old values stay applied until restart, so the file and the running
   session disagree.

10. **`de.util.have()` caches results for the whole session.**
    `have_cache` is never cleared (`lua/settings.lua:61-67`). Installing
    `pactl`, `setxkbmap` or a screen locker after login is not detected, and
    removing one is not noticed either.

11. **Settings sliders send a command on every drag step.**
    `Act::Live` is throttled to 70 ms (`src/settings.rs:1485`). Volume and
    pointer-speed sliders then call `pactl`/`xinput` through the WM on each
    step. Dragging lags and commands queue up.

12. **`de.input` API docs list only some properties.**
    `doc/api.md` shows `speed`, `accel_profile`, `natural_scroll`, `tap`,
    but the settings window and `PROPS` also support `left_handed`,
    `middle_emulation` and `disable_while_typing`.

13. **Notification history is lost on restart.**
    History is a fixed list of 50 in memory (`HISTORY` in `src/notify.rs`,
    never persisted). A reload or restart empties the history menu.

14. **Changing the wallpaper table replaces all fields.**
    `parse_wallpaper` builds a fresh `Wallpaper` (`src/config.rs:723-741`).
    `de.config{ wallpaper = { mode = "fit" } }` drops the existing `path`
    instead of updating only the mode, unlike `colors`, `bar` and
    `notifications`, which update fields.

15. **Runtime config changes can leave stale widget values.**
    `de.config{ bar = { right = { ... } } }` replaces the widget list, but
    removed widgets stay registered and keep running timers. The timers are
    only stopped at restart.

16. **No default-config source for `mlcde settings` UI keyboard text.**
    The settings window edits layouts/variants by hand. If `setxkbmap` is
    missing, `de.keyboard.get()` returns `us` (`lua/settings.lua:176-186`),
    and the window can save `us` over the user's real layout on another host
    or after a transient failure. Showing "unknown" is safer.

17. **`mlcde settings` windows do not raise the existing window's panel.**
    `S.open(panel)` focuses an existing settings window and returns
    (`lua/settings.lua:601-609`); the requested `panel` argument is ignored
    when the window is already open.

18. **Screenshot path with `~` is handled twice and inconsistently.**
    The CLI accepts `~/...` without making it absolute (`src/main.rs:180`),
    relying on the WM to expand it; Lua `de.screenshot{ file = "~/..." }`
    goes through a different path in `shot.rs`. Relative and `~` paths
    should use one documented rule.

19. **Game mode is not announced visually.**
    `gamma mode` disables the bar on the game monitor and slows widgets
    (`src/gamemode.rs`), but no widget shows that it is active, and the
    `gamemode` hook is the only signal. Users cannot tell why the clock is
    late.

20. **Telemetry report criteria are not documented in the CLI.**
    `mlcde telemetry-report` prints pass/fail per criterion, but the
    thresholds live only in `src/telemetry.rs`; `mlcde telemetry-report
    --help` and the man page do not list them.

## Features and improvements

1. **StatusNotifierItem host in the tray.**
   Support D-Bus StatusNotifierItem directly. This removes the need for
   `snixembed` and covers Discord, Steam, Nextcloud and similar apps.

2. **Show application icons and actions in the launcher.**
   `parse_desktop` already extracts `icon` and the `.desktop` parser ignores
   `Actions=`. Draw icons in the menu and add a submenu for
   "New Window" / "New Private Window".

3. **Honor full `.desktop` launch data.**
   Use `Path=` as the working directory, pass selected files for `%f/%u`,
   and map `Terminal=true` through one configurable terminal template.

4. **Fuzzy search and match highlighting in menus.**
   Accept initials and subsequences (for example `fir` -> Firefox), rank
   by frecency, and highlight the matched characters.

5. **Notification action buttons and rich content.**
   Draw action buttons for all actions, show app icons, and support the
   `image-data` hint.

6. **Do Not Disturb mode and per-app notification rules.**
   Add a quick toggle in the bar and rules in Lua: mute, route to a
   corner, change timeout per app.

7. **Persistent notification history.**
   Save the last N notifications to `~/.local/state/mlcde` so Mod+Shift+n
   still works after a restart.

8. **Event-driven watchdog for slow Lua blocking calls.**
   Replace `io.popen` based helpers in built-in settings with
   `de.spawn_read` style background jobs, and add a timeout to `de.util.run`.

9. **Per-monitor wallpapers and more formats.**
   Allow a different image and mode per output. Add WebP/BMP/XPM decoding
   (or fall back to an external tool when installed).

10. **Global undo for window moves and resizes.**
    The zoom view has undo (`Mod+z`). Expose a session-wide undo stack for
    Mod+drag moves, resizes, district sends and workspace moves.

11. **Hot reload of config without full restart.**
    `Mod+Shift+r` restarts in place. Apply key bindings, colors, bar and
    widgets live where possible, and keep the restart only for X state.

12. **OSD for volume, brightness and idle changes.**
    Show a temporary overlay when media keys change volume or brightness,
    because the bar may be hidden, covered, or in game mode.

13. **Idle inhibition from apps.**
    Honor `org.freedesktop.ScreenSaver.Inhibit` (video players, browsers,
    screen sharing) before locking or blanking. Today only X idle time is
    checked.

14. **Touchpad gestures beyond pinch.**
    `src/input.rs` only selects pinch events. Add three-finger swipe for
    workspace view switching and four-finger swipe for zoom.

15. **Settings: search, revert and keyboard focus polish.**
    Add a search box across panels, a "Reset panel" button that re-applies
    defaults live, and a visible focus ring. Also open the requested panel
    in an already-running settings window.

16. **Settings: live color picker and theme presets.**
    Color rows are plain hex text fields. Add a small palette, an
    eyedropper, and presets (for example Catppuccin, Nord).

17. **Screenshot annotations and quick actions.**
    In the picker, allow arrows, rectangles, blur and text before saving.
    Add "open folder" and "copy path" actions in the saved notice.

18. **Clipboard manager.**
    mlcde owns the screenshot clipboard while it runs. Keep a small text and
    image clipboard history, and re-offer image data after an in-place
    restart.

19. **Wayland support or an explicit Wayland-safe companion.**
    README notes there is no Wayland support. At minimum, detect a Wayland
    session and print clear guidance; longer term, add a Wayland backend
    for the same Lua API.

20. **More automated tests and documentation checks.**
    Add unit tests for `de.util.serialize`, menu filtering edge cases,
    `.desktop` parsing (escaping, actions, Path), and Xvfb tests for
    notifications, tray, screenshot picker and the settings window. Check
    that `doc/api.md`, `README.md` and `lua/types/de.lua` list the same
    options.
