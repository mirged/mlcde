# mlcde

A light desktop environment for X11 that you configure and script in Lua. It is
written in Rust and is a single 4.7 MB binary. A fresh session at 1920x1080,
with the default wallpaper, uses about 8 MB of RAM (proportional set size); it
grows to 10–20 MB once you open the launcher or change the wallpaper.

It includes:

- **Tectonic mode (the default): an endless 2D desk instead of workspaces.**
  Windows keep the size you give them and live at fixed spots on an unbounded
  plane; the monitors are a camera you pan over it. Windows never overlap:
  moving or resizing one pushes its neighbours aside like tectonic plates
  (and they slide there in ~120 ms, so you can follow them). See
  [Tectonic mode](#tectonic-mode).
- **Classic mode: a tiling and floating window manager.** Layouts: `tile`, `bstack`,
  `monocle`, `grid`, `centered`, `float`, and the Lua-defined `dwindle` and
  `columns`. You can add more layouts in Lua. It also has gaps, smart borders,
  rules, Mod+drag to move or resize, and urgency hints.
- **A status bar on each monitor.** Widgets are built in (`workspaces`,
  `layout`, `title`, `status`, and the tectonic `radar`:
  `3 here  6 away  1240, -320 ↖1 →3 ↓2`) or written in Lua, and can have
  icons, timers, colours and click handlers.
- **A system tray** (the `tray` widget) for nm-applet, Nextcloud, Steam,
  Discord and other apps that dock an icon (XEmbed). It shows on one
  monitor's bar (`bar.tray_monitor`). If another tray such as stalonetray is
  already running, mlcde leaves it alone; leave `tray` out of the bar to not
  start one. Apps that only speak StatusNotifierItem (D-Bus) need a bridge
  such as `snixembed` for now.
- **A zoom-out view** (Mod+o, Mod+scroll, pinch): the whole desktop at a
  glance with live window thumbnails, where you can drag windows around
  (neighbours make room), resize, multi-select, send windows to districts,
  close them, and undo. In classic mode it shows every workspace side by side.
  See [Zoom view](#zoom-view).
- **Settings** (`mlcde settings`, Mod+Shift+s): sound, mouse & touchpad,
  monitors (resolution, refresh rate, position, rotation, with a "keep these
  settings?" revert), keyboard layouts and repeat, appearance with live
  preview, and screen blanking/locking. Everything is saved to
  `settings.lua`, re-applied at login and when you plug a monitor or device
  in, and scriptable through `de.output`, `de.input`, `de.audio`,
  `de.keyboard` and `de.power`. See [Settings](#settings).
- **A frosted-glass look and eight built-in seamless wallpapers**, with no
  compositor needed. See [Wallpaper](#wallpaper) and [Glass](#glass).
- **Notifications**: a built-in `org.freedesktop.Notifications` daemon
  (popups in a corner, history on Mod+Shift+n, a Lua hook to filter or route
  them). It steps aside if dunst or another daemon is already running, and
  speaks D-Bus itself, without a D-Bus library.
- **A search palette** (keyboard or mouse) for the app launcher, window switcher, key-binding
  help, session menu, or any list you build in Lua. The launcher (Mod+p)
  lists installed applications by name (`.desktop` files, honouring
  `NoDisplay`, `Hidden`, `TryExec`, `OnlyShowIn` and your language), then
  the other commands on `$PATH`, with the ones you use most first (counted in
  `~/.local/state/mlcde/launcher-usage`). Both lists are cached and rescanned
  only when their directories change.
- **Multi-monitor support** through RandR, xmonad-style (each monitor shows
  one workspace).
- **EWMH/ICCCM support,** so `wmctrl`, `xdotool`, fullscreen requests,
  dialogs, docks/struts (polybar etc.) and `_NET_ACTIVE_WINDOW` all work.
- **IPC.** `mlcde msg '<lua>'` evaluates Lua inside the running session.
- **Restart in place.** Windows keep their workspace, floating state, world
  position and the camera, even after you replace the binary.
- **Telemetry for an honest A/B test** of tectonic vs classic mode
  (`mlcde telemetry-report`).

## Build and install

```sh
make                      # cargo build --release
sudo make install         # /usr/local: binary, man page, docs, xsession entry
sudo make uninstall
```

`PREFIX` and `DESTDIR` work as usual (`make install DESTDIR=/tmp/pkg
PREFIX=/usr`). The session entry always goes to `/usr/share/xsessions`, where
display managers look (`XSESSIONS=` to change it). On Debian and Ubuntu,
`cargo install cargo-deb && make deb` builds `target/debian/mlcde_*.deb`;
tagged releases on GitHub come with the binary and the .deb attached.

You can also start it from `~/.xinitrc` with `exec mlcde`. Lua 5.4 is vendored
(built in), so it has no runtime dependencies besides X11 and `fc-match` (used
for font lookup).

Text is shaped with rustybuzz (ligatures, kerning, combining marks, Arabic
and Indic scripts, emoji sequences), reordered for right-to-left scripts, and
drawn with fallback fonts found through fontconfig, including colour emoji
(e.g. Noto Color Emoji, loaded only once an emoji shows up). Shaping adds
about 0.6 MB; `cargo build --release --no-default-features` leaves it out
(4.0 MB) and draws glyph by glyph.

## Configuration

Your config lives at `~/.config/mlcde/init.lua`. If that file doesn't exist,
the built-in default is used. To get a copy you can edit:

```sh
mlcde default-config > ~/.config/mlcde/init.lua
```

Or keep the defaults and override only what you need (see `examples/init.lua`):

```lua
de.load_defaults()
de.config { gap = 10, bar = { position = "bottom" } }
de.key("Mod+e", function() de.spawn("thunar") end, "file manager")
```

If your config has an error, the error is shown in the bar and the default
config is loaded instead, so you never lose your key bindings. Reload with
**Mod+Shift+r**.

### Wallpaper

```lua
de.config { wallpaper = "preset:aurora" }                             -- built in (the default)
de.config { wallpaper = { path = "~/Pictures/wall.jpg", mode = "fill" } }  -- PNG or JPEG
de.config { wallpaper = false, background = "#1e1e2e" }               -- just a colour
```

Built-in presets: `aurora`, `dusk`, `tide`, `dunes`, `nebula`, `silk`, `topo`
and `mist`. They are computed at the size of your screen
(0.2–0.4 s at 1080p, in the background), and they are
seamless: each tile continues on every side, so a second monitor carries on
where the first one ends. Pick one in `mlcde settings appearance`, or write
them out as PNG tiles to use elsewhere:

```sh
mlcde wallpapers                        # list them
mlcde wallpapers ~/Pictures 3840x2160   # one seamless PNG per preset
```

Modes: `fill` (cover each monitor, cropping), `fit` (letterboxed in the
`background` colour, or `wallpaper.color`), `stretch`, `center` and `tile`.
The image is drawn per monitor on a worker thread, put in a root pixmap and
advertised in `_XROOTPMAP_ID`/`ESETROOT_PMAP_ID` for picom and
pseudo-transparent terminals. It is redrawn only when the file, the config or
the monitor layout changes; the decoded image isn't kept in memory. Set
`background = false` and no wallpaper to keep one set by `feh`/`xwallpaper`;
one they set later is kept too.

### Glass

The bar, the menus, the notifications, the zoom view and the settings app are
drawn as frosted glass: a blurred, tinted view of the wallpaper (not of the
windows in between, so it needs no compositor and costs nothing while idle).

```lua
de.config { glass = 0.62 }                 -- 0: clear ... 1 or false: solid colours
de.config { bar = { style = "full" } }     -- one strip instead of floating islands
```

Menus also work with the mouse: click to pick, scroll, click outside to close.

### Fullscreen

- Windows that make themselves fullscreen as they open are not obeyed, except
  games (Steam/Proton, Wine, SDL). `fullscreen_on_open` is `"games"`,
  `"allow"` or `"deny"`. F11 and the like work as
  usual in the window you are using.
- One window per monitor is fullscreen: when another becomes fullscreen there,
  the one before goes back to its normal place. Background apps can't take over.
- A fullscreen window's dialogs and notifications are shown above it.
- A window that opens by itself meanwhile is marked urgent and doesn't take
  the keyboard. One you launch does.


### Default keys, tectonic mode (Mod = Super)

| Key | Action |
| --- | --- |
| Mod+Return / Mod+p / Mod+/ | terminal (`$TERMINAL`, else the best installed: alacritty, kitty, … xterm) / launcher / key help |
| Mod+Tab | compass switcher: nearest windows first, with direction and distance |
| Mod+h / j / k / l | pan the camera 45% of the screen |
| Mod+Left / Down / Up / Right | focus the nearest window in that direction (the camera follows) |
| Mod+Shift+h / j / k / l | move the focused window (neighbours make room) |
| Mod+Control+h / l / k / j | narrower / wider / shorter / taller |
| Mod+space | centre the camera on the focused window |
| Mod+1..9 | go to district n (an unset one is saved from the current view) |
| Mod+Shift+1..9 | save the current view as district n and name it |
| Mod+Control+1..9 | send the focused window to district n and follow it |
| Mod+o / Mod+scroll / Mod+minus, Mod+equal | zoom out to see everything / zoom around the pointer (also: click the radar in the bar) |
| Mod+s | settle plates (resolve any overlap) |
| Mod+Shift+p | pin the window to the screen (it stays put while the world pans) |
| Mod+Shift+space / Mod+f | toggle floating (above the plates, no pushing) / fullscreen |
| drag or scroll empty desktop | pan (Shift+scroll: sideways); Mod+Shift+drag pans from anywhere |
| Mod+drag left/right | move/resize; on release the window becomes the anchor and the rest settles |
| Mod+Shift+s / Mod+Shift+v | settings / quick settings (volume, sound output) |
| Print / Shift+Print / Alt+Print | screenshot: region or window / whole screen / focused window (Control+Print: region to clipboard only) |
| Mod+Shift+q / Mod+Shift+b | close window / toggle bar |
| Mod+Shift+n / Mod+Ctrl+n | notification history / dismiss notifications |
| Mod+Shift+x / Mod+Shift+r | lock the screen / reload the config |
| Mod+Shift+e | session menu, including "switch mode" |

### Default keys, classic mode

| Key | Action |
| --- | --- |
| Mod+Return | terminal (`$TERMINAL`, else the best installed one) |
| Mod+p / Mod+Tab / Mod+/ | launcher / window switcher / key help |
| Mod+j / Mod+k | focus next/prev; add Shift to swap |
| Mod+space | swap focused window with master |
| Mod+h / Mod+l | shrink/grow master |
| Mod+i / Mod+d | more/fewer master windows |
| Mod+t, b, m, g, c, s / Mod+n | set layout / cycle layouts |
| Mod+Shift+space / Mod+f | toggle floating / toggle fullscreen |
| Mod+1..9 | view workspace; with Shift: move window there; with Ctrl: move it and follow |
| Mod+, / Mod+. | focus prev/next monitor; add Shift to send the window there |
| Mod+` / Mod+Left / Mod+Right | last / previous / next workspace |
| Mod+Shift+q | close window |
| Mod+Shift+b | toggle bar |
| Mod+Shift+n / Mod+Ctrl+n | notification history / dismiss notifications |
| Mod+Shift+x / Mod+Shift+r | lock the screen / reload the config |
| Mod+o / Mod+scroll | exposé: every workspace at a glance (drag windows between them) |
| Mod+Shift+s / Mod+Shift+v | settings / quick settings |
| Mod+Shift+e | session menu (reload, settings, quit, lock, suspend, power) |
| Mod+drag left/right | move/resize (makes the window floating) |

Volume and mute keys work in both modes, and the `volume` bar widget changes
the volume on scroll, mutes on click, and opens the sound settings on right
click.

## Tectonic mode

```lua
de.config {
  mode = "tectonic",              -- or "classic"; MLCDE_MODE=classic also works with the default config
  tectonic = {
    gap = 16,                     -- space kept between windows
    spawn = "free",               -- "free": nearest empty spot, nothing moves, the camera follows
                                  -- "push": middle of the view, neighbours pushed aside
    animation_ms = 120,           -- 0 = instant
    pan_step = 0.45,
    push_radius = 0,              -- only windows this close to the moved one get pushed (0 = all)
    iterations = 16,              -- solver passes
    min_width = 320, min_height = 200,
  },
}
```

- **Coordinates.** Each window has a world rect (i32, never clamped). On screen
  it is at `world - camera`. All monitors share one camera, offset by their
  RandR position. X11 positions are 16-bit, so anything far away is parked
  at ±16000 instead of wrapping around onto the screen.
- **The solver.** Overlapping windows are pushed apart along the axis that
  needs the shorter move. The window you just moved, resized or opened is the
  anchor and never moves. Two other windows split the push 50/50. If 16
  passes don't settle a dense pile, a last "ripple" pass pushes windows
  outward from the anchor one at a time, so no overlap is ever left. Window
  sizes never change.
- **What takes part.** Floating windows and dialogs (placed over their
  parent) sit above the plates without pushing. Pinned and fullscreen windows
  live in screen space.
- **Focus while moving.** EnterNotify is ignored while the camera or the
  plates glide. When a pan you made lands, the window under the pointer gets
  focus (with focus-follows-mouse). Focusing a half-visible window with a
  click, the switcher or the keyboard pans the camera just far enough to show
  all of it.
- **Switching modes** (Mod+Shift+e → switch mode) restarts in place. Going
  tectonic, workspace n becomes district n (bookmark n, one screen-width
  apart going east) and the windows on screen stay put. Going classic, each
  window goes to the workspace of the district it is in (the one whose
  screen it overlaps most, or the nearest within half a screen; bookmarks
  1-9 are workspaces 1-9), others to workspace 1, and the monitor shows the
  district you were at. So a round trip keeps your arrangement.

## Zoom view

Mod+o fits everything on screen; Mod+scroll (or Mod+minus / Mod+equal, or a
touchpad pinch) zooms smoothly around the pointer, and zooming back in to 100%
lands the camera where you zoomed. Windows show thumbnails taken through
XComposite (no compositor needed, and it also works for windows far off
screen); without XComposite they are drawn as wireframes.

| In the view | |
| --- | --- |
| scroll | zoom around the pointer |
| drag a window / its edges | move / resize it; on release the neighbours settle, exactly like Mod+drag |
| Shift+click, Shift+drag | add to the selection / rubber-band select; dragging a selected window moves the group |
| click a window | fly in to it and focus it |
| middle click | close the window |
| drag empty space | pan |
| drop a window on a district label | send it there; drag a label to move the district |
| double-click empty space | save a new district there |
| arrows / Shift+arrows / Tab | pick a window / move it / next window |
| Return, x, 1..9 | go there, close it, send it to district n |
| Mod+z (or u) | undo the last move, resize or send |
| Esc, q, right click, Mod+o | back to where you were |

In classic mode the view is an exposé: each workspace is a tile showing its
windows where they are tiled. Drag a window onto another tile to move it
there, click a tile to switch to it.

```lua
de.config { zoom = { thumbnails = true, min_scale = 0.05, step = 1.25, animation_ms = 150, refresh_ms = 1000 } }
de.zoom.toggle()  de.zoom.fit()  de.zoom.set(0.3, {animate=true})  de.zoom.get()  de.zoom.step(-1)
de.on("zoom", function(scale) ... end)     -- 1.0 when the view closes
```

## Compositor (experimental)

mlcde has a built-in OpenGL compositor. It is off by default; turn it on with

```lua
de.config { compositor = { backend = "gl", vsync = true, unredirect_fullscreen = true,
                           corner_radius = 12, shadows = true } }
```

It gives windows rounded corners (`corner_radius`, 0 for square ones) and soft
shadows (`shadows`). It redirects all windows, draws them through GLX with
`GLX_EXT_texture_from_pixmap` (no copies), repaints only when XDamage reports
a change, and VSyncs its frames. A window covering the whole screen in
fullscreen (a game, a video) suspends compositing until it leaves, and so
does a fullscreen or focused window that asks for it with
`_NET_WM_BYPASS_COMPOSITOR = 1` (SDL, Wine/Proton and mpv set it). A window
that sets it to 2 keeps being composited even fullscreen. If anything
is missing (no GLX, no texture_from_pixmap, another compositor such as picom
running) mlcde says so in the bar and carries on without one.
`de.compositor.info()` returns `{ active, suspended, renderer, frames, error }`. It can also be
switched on in `mlcde settings appearance`, with its VSync, fullscreen, corner
and shadow options. The wallpaper (or any
`_XROOTPMAP_ID` another tool sets) is drawn under the windows.

The compositor runs in a process of its own (`mlcde-comp` in `ps`, a
child of the WM), with its own X connections. A VSync'd frame (which can block
for a whole refresh, notably on NVIDIA) never delays input or window
management, and a crash in the GPU driver only stops compositing: the X
server un-redirects the windows by itself, mlcde reports the crash (the
child's backtrace goes to `~/.local/state/mlcde/compositor-crash.log`) and
starts it again after 1, 2, 4, 8 s. After five crashes in ten minutes it
stays off until you turn it off and on again. GL setup happens in the child
too, so turning the compositor on never stalls the WM. It renders on whatever
GPU the X server runs on.

Cost: about 200 KB of binary. Memory depends on the GL driver, not on mlcde,
and is all in the child process, so `ps` or `smem` show it separately:
expect 25–50 MB (proportional set size; 29 MB on an RTX 4050 at 1080p; Mesa and NVIDIA load their whole
driver into the process), much of it library pages shared with every other
GL program.

**Hybrid (Intel + NVIDIA) laptops.** By default X runs on the Intel GPU. If
your monitor hangs off the NVIDIA card (often the HDMI port), every frame is
drawn on Intel and copied across. To render and scan out on NVIDIA instead,
make it the primary GPU (`/etc/X11/xorg.conf.d/10-nvidia-primary.conf`, then
log out and back in):

```
Section "OutputClass"
    Identifier "nvidia-primary"
    MatchDriver "nvidia-drm"
    Driver "nvidia"
    Option "PrimaryGPU" "yes"
EndSection

Section "OutputClass"
    Identifier "intel"
    MatchDriver "i915"
    Driver "modesetting"
EndSection
```

This renames the outputs (e.g. `HDMI-1-0` becomes `HDMI-0`), so a monitor
layout saved by `mlcde settings` under the old names no longer applies: set it
again (refresh rate included). Delete the file to go back to Intel-primary,
which is better for battery life.

Blur behind windows and fades are planned for a separate `--features kast`
build (issue #27).

## Game mode

While the focused window is fullscreen on its monitor, or asks for it with
`_NET_WM_BYPASS_COMPOSITOR = 1`, mlcde does less: the compositor is
suspended (unless the game asked to stay composited), the bar on the game's
monitor isn't redrawn, the other bars' widgets update four times less often,
and telemetry is kept in memory and written when the game loses focus.

```lua
de.gamemode(true)      -- force it on (false: off; "auto": back to the rules above)
local on, game = de.gamemode()
de.on("gamemode", function(on, client)
  de.spawn(on and "gamemoded -r" or "true")   -- or change the CPU governor, …
end)
```

## Screenshots

Print freezes the screen and dims it: drag a rectangle, or click a window to
take just that window. Enter takes the highlighted window (or the whole monitor),
Esc or right click cancels. The image is saved as a PNG to
`$XDG_PICTURES_DIR/Screenshots` and copied to the clipboard as `image/png`
(mlcde itself owns the clipboard, so no helper has to keep running).

Freezing and dimming happen inside the X server, so the picker opens at once
even while a game keeps the GPU busy. The picker doesn't take the keyboard:
the focused window (say a fullscreen game that minimises when it loses focus)
keeps it, and only Esc, Enter and space are intercepted. If a game holds the
mouse, the picker still works from the keyboard (Enter takes the window
under the pointer, or the monitor). Only the chosen area is read back, and the
PNG is encoded and written on a background thread: `de.screenshot` returns the
path straight away, and the `screenshot` hook fires once the file exists
(`mlcde screenshot` waits for it before printing the path). Pixels are read
through MIT-SHM when the server has it.

A window (window mode, or a click on a window in the picker) is captured from
its own contents: nothing that overlaps it, and also the part that hangs off
the screen. The same goes for an area covered by a fullscreen window, so a
game that flips pages is read from a complete frame rather than the front
buffer, which without a compositor can be black, stale or torn. Without the
compositor this briefly redirects the window and waits (up to 0.6 s) for it
to repaint; with it the capture is immediate.

```sh
mlcde screenshot                    # pick a region or window
mlcde screenshot screen -o ~/a.png  # also: window, monitor; --no-save, --no-clipboard
mlcde screenshot window -d 3        # in 3 seconds, counting down in the bar
```

```lua
de.config { screenshot = { dir = "~/Pictures/Screenshots", save = true, clipboard = true } }
de.screenshot()                     -- region; or "screen" | "monitor" | "window"
de.screenshot{ mode = "window", file = "/tmp/w.png", clipboard = false }  -- returns the path
de.screenshot{ mode = "screen", delay = 3 }                                -- countdown, then capture
de.on("screenshot", function(path, w, h) de.spawn(("notify-send Screenshot %q"):format(path)) end)
```

## Settings

`mlcde settings [sound|mouse|monitors|keyboard|appearance|power]` (also
Mod+Shift+s, the session menu, and right-clicking the volume widget) opens a
small window drawn with mlcde's own renderer. It keeps no logic of its own: it
reads and changes everything through the `de` API over the IPC socket, so
whatever it can do, your init.lua can do too.

- **Sound** (PulseAudio or PipeWire through `pactl`): output and input device,
  volume and mute, per-application volume.
- **Mouse & touchpad** (libinput properties through XInput2): pointer speed,
  acceleration profile, natural scrolling, tap to click, disable while typing
  (turn it off if the touchpad seems dead while you hold keys, as in games),
  left-handed, middle-button emulation.
- **Monitors** (RandR): drag to arrange, resolution, refresh rate, rotation,
  primary, on/off. Apply shows "Keep these settings?" and mlcde itself reverts
  after 15 s if you don't confirm. Layouts are saved per set of connected
  monitors, so the laptop alone and the laptop at the desk each get their own.
- **Keyboard**: layouts and variants, the layout switch key, what Caps Lock
  does, key repeat delay and rate.
- **Appearance**: wallpaper gallery, glass, font, colors, borders, gaps, bar,
  compositor, tectonic and zoom options, applied live.
- **Power & screen**: blank and turn off the screen after a while, and lock
  after a while (mlcde watches idle time and runs the lock command; empty
  means the first installed locker: xsecurelock, i3lock, slock, xlock, or a
  running light-locker/xscreensaver). The same from init.lua:
  `de.config{ idle = { lock_after = 600, dpms_after = 900, locker = "i3lock -n" } }`.
  `Mod+Shift+x` and the session menu's lock use `de.lock()`; if no locker is
  installed it asks logind and warns that nothing may listen. Suspend locks first.

Changes are applied at once and written to `~/.config/mlcde/settings.lua`
(machine-managed; your `init.lua` is never touched). mlcde applies that file
after init.lua at login, re-applies the monitor layout when a monitor is
plugged in or out, and the mouse and keyboard settings when an input device
is added. If a monitor without a saved layout is unplugged, it is switched
off so no window is left on a screen nobody sees. Set
`de.settings.enabled = false` in init.lua to ignore the file.

```lua
de.output.list()   -- { name, connected, enabled, primary, x, y, w, h, rate, rotation, modes = {...} }
de.output.set{ name = "DP-1", mode = "2560x1440", rate = 240, x = 1920, y = 0, primary = true }
de.output.apply{ { name = "eDP-1", enabled = false }, { name = "DP-1", enabled = true } }
-- In init.lua: applied at startup and whenever that monitor is plugged in.
de.config{ outputs = { ["HDMI-1-0"] = { mode = "auto", rate = 240, right_of = "eDP-1" } } }
--   mode = "auto" | "WxH", rate, right_of | left_of | above | below | x, y, rotation, primary, enabled
de.on("output", function(name, state) end)   -- state: "connected" | "disconnected"
de.input.list()    -- { id, name, type = "pointer"|"touchpad"|"keyboard", settings = { speed, tap, ... } }
de.input.set{ device = "Logitech USB Optical Mouse", speed = 0.3, accel_profile = "flat", natural_scroll = true }
de.audio.sinks() sources() apps() default(kind) set_default(kind, name)
         set_volume(kind, target, pct) set_mute(kind, target, on|"toggle") volume() change(d) toggle_mute()
de.keyboard.get() set{ layouts = "us,ru", options = "grp:alt_shift_toggle,caps:escape", repeat_delay = 250, repeat_rate = 40 }
de.power.get() set{ blank = 600, off = 900, lock = 900, lock_cmd = "loginctl lock-session" }
de.settings.set(section, key, value)      -- apply + save: "input" (key = device), "keyboard", "audio",
                                          -- "appearance", "power" (key = nil)
de.settings.try_outputs(layout, 15) confirm_outputs() revert_outputs()
de.settings.open([panel])  de.settings.state([section])  de.settings.apply([section])
de.on("output", fn(name, "connected"|"disconnected"))  de.on("input_device", fn(name, id, kind))
de.widgets.volume()  de.quick_settings()  de.get_config()
```

### Telemetry

Telemetry is off by default. With `telemetry = true`, mlcde appends events to
`~/.local/share/mlcde/telemetry.csv` (`telemetry_file` overrides) and says so
in the bar when recording starts. Past 10 MB the file moves to
`telemetry.csv.1`; if writing fails, recording stops with an error in the bar. It records
window ids and action names only, never titles or classes. It logs focus
changes with dwell time, "WM tax" (pans, jumps, moves, resizes, swaps,
workspace switches, layout changes, manual settles), thrash (3 focus changes
in a row each under 2.5 s), every solver push, and rescues (going back to a
pushed window within 10 s). Use each mode for a few days, then:

```sh
mlcde telemetry-report        # thrash/hr, tax/hr, rescue rate, median dwell, pass/fail per criterion
```

## Lua API

The full reference, with every option, argument and examples, is
[doc/api.md](doc/api.md); `man mlcde` covers the command line. In short:

Workspaces, monitors and districts are numbered from 1.

```lua
de.config{...}                       -- all options: see `mlcde default-config`
de.key("Mod+Shift+x", fn, "desc")    de.unkey(spec)    de.keys()
de.button("Mod+1", "move"|"resize"|fn(client), {root=bool})
de.on(event, fn)   -- startup manage unmanage focus workspace layout title urgent bar_click monitors
                   -- camera_move(x, y) geometry_change(client) zoom(scale) output(name, state)
                   -- input_device(name, id, kind) idle(state)
de.timer(secs, fn, repeat)  de.every(secs, fn)  de.after(secs, fn)  de.cancel(id)
de.lock()  de.suspend()   -- lock with the first installed locker (idle = { locker = ... } overrides)
de.emit(event, ...)     -- run an event's hooks; event "idle" gets "idle" | "active" | "lock"
de.spawn_read(cmd, fn(stdout, status), {timeout=secs})   -- runs in the background, never blocks
de.spawn(cmd)  de.spawn_once(cmd)  de.quit()  de.restart()  de.notify(msg)  de.log(...)

de.focused()  de.clients([ws])  de.client(id)
de.focus("next"|"prev"|client)  de.swap("next"|"prev")  de.zoom()   -- classic: swap with master
-- client fields: id class instance title workspace floating fullscreen urgent focused visible geometry
--                pinned on_screen world_geometry (tectonic: world x,y of the outer corner, client w,h)
--                pid responding (answers _NET_WM_PING) sticky hidden states ({"fullscreen", "above", ...})
-- client methods: close kill focus move_to(ws) set_floating toggle_floating set_fullscreen
--                 toggle_fullscreen set_geometry{x,y,w,h} center raise zoom set_border_color
--                 tectonic: set_world_geometry({x,y,w,h}, {settle=true}) nudge(dx,dy) resize_by(dw,dh)
--                           set_pinned(b) toggle_pinned() reveal()
--                 set_sticky(b)   (classic: follows its monitor's workspace; tectonic: pinned)

de.workspace.view(n) current() count() name(n) rename(n,s) previous() next() prev()
             move_focused(n) take_focused(n)
de.layout.set(name) cycle(d) current() list() inc_ratio(d) inc_master(d)
de.layout.register(name, symbol, function(ctx) return { {x,y,w,h}, ... } end)
      -- ctx: x y w h n master_count master_ratio workspace monitor clients
de.monitor.focus(d) count() current() geometry(i) workarea(i) send_focused(d)

de.mode()                                  -- "classic" | "tectonic"
de.camera.get() -> x, y   set(x, y, {animate=true})   pan(dx, dy, {animate=true})
          pan_dir("left"|"right"|"up"|"down")   viewport([mon]) -> world rect   reveal(c)
de.bookmark.save(n, [name]) jump(n) get(n) list() clear(n) current()
de.tectonic.settle([anchor]) focus_dir(dir) center_on([c]) jump_or_save(n) save_bookmark(n)
            send_to_bookmark(n)
de.zoom.toggle() fit() set(scale, {animate=true}) get() step(n) is_open()   -- see Zoom view
de.toggle_mode()

de.bar.widget{ name=, text=, update=fn, interval=secs, on_click=fn(button) }
de.bar.set(name, value)  de.bar.update(name)  de.bar.toggle()
   -- a value is a "string", {text=, icon=, fg=, bg=}, or a list of those
de.menu{ prompt=, items={...}, on_select=fn(text, index), on_cancel=fn, allow_custom=bool }
de.launcher{terminal=, commands=false}  de.window_switcher()  de.keys_help()  de.choose(prompt, {label = fn|cmd})
de.rule{ match={class=, instance=, title=}, workspace=, floating=, fullscreen=, center=, geometry=, follow=, callback= }
de.widgets.clock(fmt) cpu() mem() battery(name) volume() command(name, cmd, interval)
           async(name, cmd, interval, format(out, status))   -- command/volume run in the background
de.util.read(cmd) run(cmd)   -- these two block the WM while cmd runs: prefer de.spawn_read read_file(path) executables() apps() usage() count_use(key) trim(s) shell_quote(s) serialize(v) idle_ms() exe()
-- sound, monitors, input devices, keyboard, power, settings: see Settings
```

`require` also searches the config directory, so you can split your config
into modules.

Lua runs on the WM's main loop. A single call into Lua (a hook, timer, key
binding, widget update or `mlcde msg`) that runs longer than `lua_timeout`
seconds (default 2; loading the config gets 10x that) is stopped with an error
in the bar, so a runaway loop can't freeze the session. `de.config{
lua_timeout = 0 }` turns the limit off.

### Editor support

`mlcde lua-stubs` prints [LuaLS](https://luals.github.io/) type annotations
for the whole `de` API (functions, client fields and methods, every
`de.config` option). Put them next to your config for completion and type
checks:

```sh
mlcde lua-stubs > ~/.config/mlcde/de.meta.lua
```

and add `~/.config/mlcde/.luarc.json`:

```json
{ "runtime.version": "Lua 5.4", "workspace.library": ["de.meta.lua"] }
```

Regenerate the file after upgrading mlcde. The source is `lua/types/de.lua`.

### Scripting from outside

```sh
mlcde msg 'de.focused().title'
mlcde msg 'de.layout.set("grid")'
mlcde msg 'de.bar.set("mail", { text = "3 new", fg = "#f9e2af" })'
xsetroot -name "anything"          # shown by the built-in "status" widget
```

## Logging

mlcde logs to `~/.local/state/mlcde/mlcde.log` (`$XDG_STATE_HOME`), with
timestamps, levels and a subsystem per line (`wm`, `x11`, `lua`, `compositor`,
`notice`, ...). Each new session moves the previous log to `mlcde.log.1`
(three are kept, and big files rotate). Only warnings and errors go to stderr,
which gdm puts in the journal.

A bug that panics while handling an event, timer, Lua call or `mlcde msg`
doesn't end the session: the step is abandoned, the bar shows "internal
error", and the panic with its backtrace goes to the log (`de.debug.panic()`
tests this).

**Responsiveness.** `mlcde stats` shows how long the WM's main-loop turns
take (working, not waiting) and, for the slow ones, which step was slowest:
a Lua hook or timer (with its file and line), a bar widget, an X event, IPC,
drawing. Per minute it keeps the worst turn for the last hour, so "it was
laggy while the game ran" can be checked afterwards: a slow step in mlcde
shows up by name; slow turns with nothing slow inside point at the X server
or GPU. Turns over 50 ms are also logged, and over 100 ms recorded in
telemetry (if on) as `stall`. From Lua: `de.debug.stats()`.

If mlcde crashes (a panic outside the main loop, or a signal such as SIGSEGV inside a GPU driver),
the crash, the thread it happened on and the last 2000 log lines (debug level)
are written to `~/.local/state/mlcde/crash.log`, and the next session tells you
in the bar. For a full backtrace, install `systemd-coredump` and run
`coredumpctl gdb mlcde`.

```sh
MLCDE_LOG=info,compositor=debug,x11=debug mlcde   # per-subsystem levels at startup
mlcde msg 'de.log.level("x11", "debug")'           # change a level at runtime
mlcde msg 'de.log.tail(50)'                        # last lines, from memory
```

```lua
de.config { log = { level = "info", stderr = "warn", targets = { compositor = "debug" } } }
de.log("hello")                  -- info under "lua" (so does print)
de.log.warn("something odd")     -- also error, info, debug, trace
```

Attach `mlcde.log` (and `crash.log` if there is one) to bug reports.

## Architecture

| File | Contents |
| --- | --- |
| `src/wm.rs` | X11 core: managing windows, focus, workspaces, monitors, EWMH, events |
| `src/app.rs` | main loop (`poll` on X + IPC + timers), runs queued Lua work, layout passes |
| `src/lua_api.rs` | the `de` module |
| `src/bar.rs`, `src/menu.rs`, `src/draw.rs` | bar, menu, software text rendering (ab_glyph) |
| `src/glass.rs`, `src/icons.rs` | frosted-glass panes and line icons (unit tested) |
| `src/wallpaper.rs`, `src/scenery.rs` | wallpaper files, built-in seamless presets (unit tested) |
| `src/fullscreen.rs` | who may be fullscreen, stacking and focus around it |
| `src/notify.rs`, `src/tray.rs`, `src/shot.rs` | notifications, system tray, screenshots |
| `src/compositor.rs`, `src/comp_proc.rs` | the OpenGL compositor and its process |
| `src/layout.rs` | built-in layouts + gap logic (unit tested) |
| `src/world/space.rs`, `anim.rs` | world model: camera, bookmarks, easing (unit tested) |
| `src/world/tectonic.rs` | collision solver and free-spot placement (pure, unit tested) |
| `src/world/core.rs` | tectonic mode in the WM: placement, settling, reveal, drags, arrangement, mode switch, persistence |
| `src/zoom.rs` | the zoom view: world↔screen transform (unit tested), drawing, drag/resize/select/undo |
| `src/thumbs.rs` | window thumbnails through XComposite + XRender |
| `src/outputs.rs` | RandR monitor configuration; the layout planner is pure and unit tested |
| `src/input.rs` | XInput2: libinput device properties, hotplug and pinch events |
| `src/settings.rs` | the `mlcde settings` window (a client of the `de` API over IPC) |
| `src/telemetry.rs` | the CSV flight recorder and `telemetry-report` |
| `lua/prelude.lua` | the Lua-side standard library (rules, menus, widgets, Lua layouts) |
| `lua/settings.lua` | `de.audio`, `de.keyboard`, `de.power` and the `de.settings` store |
| `lua/default.lua` | the default config |

The core never calls Lua while its state is borrowed. Instead, hooks, key
presses, timers and Lua layouts are queued as signals and run by the main loop
before the frame is flushed. This means Lua callbacks can safely call any `de`
function.

## Testing without logging out

```sh
Xephyr :2 -screen 1280x800 &   # mlcde waits up to 3s for the display
DISPLAY=:2 ./target/release/mlcde
```

Apps launched from a nested mlcde open inside it even when your desktop is a
Wayland session: mlcde drops `WAYLAND_DISPLAY` and sets `XDG_SESSION_TYPE=x11`
for everything it starts. (`gnome-terminal` can still open on the host,
because it asks an already-running server on the session bus to make the window.)

## Development

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Integration tests (`tests/xvfb.rs`) start their own Xvfb and run mlcde in a
private HOME: windows opening and closing, menus, a mode-switch round trip,
restart in place, monitors coming and going, fullscreen on one and two
monitors. They need Xvfb:

```sh
cargo test --features xtest --test xvfb
```

CI (`.github/workflows/ci.yml`) runs all of this on every push and pull request,
plus clippy without default features and a release build whose size goes in
the job summary.

## Not yet implemented

There's no StatusNotifierItem host (run `snixembed` for apps that only do
SNI) and no Wayland support.

## License

MIT, see [LICENSE](LICENSE).
