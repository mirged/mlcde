# mlcde Lua API reference

Your config (`~/.config/mlcde/init.lua`) and `mlcde msg` run Lua 5.4 with a
global `de` table. This page lists it module by module. Workspaces, monitors
and districts count from 1. For editor completion, see `mlcde lua-stubs`;
those stubs (`lua/types/de.lua`) carry the same information as types.

Lua runs on the window manager's main loop: a call that runs longer than
`lua_timeout` seconds (default 2, ten times that while loading the config)
is stopped with an error. Use `de.spawn_read` rather than `de.util.read`
for anything slow.

- [Configuration](#configuration)
- [Keys and mouse buttons](#keys-and-mouse-buttons)
- [Events](#events)
- [Timers](#timers)
- [Processes and the session](#processes-and-the-session)
- [Clients (windows)](#clients-windows)
- [Rules](#rules)
- [de.workspace](#deworkspace)
- [de.layout](#delayout)
- [de.monitor](#demonitor)
- [Tectonic mode: de.camera, de.bookmark, de.tectonic](#tectonic-mode)
- [de.zoom](#dezoom)
- [de.bar and widgets](#debar-and-widgets)
- [Menus](#menus)
- [Screenshots](#screenshots)
- [Settings: de.audio, de.output, de.input, de.keyboard, de.power, de.settings](#settings)
- [de.notifications](#denotifications)
- [de.compositor](#decompositor)
- [Logging: de.log, de.debug](#logging)
- [de.util](#deutil)

## Configuration

`de.config(t)` changes options; anything left out keeps its value. Calling it
again later (from a key binding, or `mlcde msg`) applies the change live.
`de.get_config()` returns the current options in the same shape, and
`mlcde default-config` prints them all with comments.

| Option | Default | Meaning |
|---|---|---|
| `mode` | `"tectonic"` | `"tectonic"` or `"classic"` |
| `modkey` | `"Mod4"` | what `Mod` means in key specs |
| `border_width` | 2 | window border, pixels |
| `gap` / `gap_inner` / `gap_outer` | 6 | space between windows / at the screen edge |
| `smart_borders`, `smart_gaps` | true, false | no border / gap for a lone window |
| `focus_follows_mouse` | true | focus the window under the pointer |
| `click_to_focus` | true | a click focuses (and is passed on) |
| `fullscreen_on_open` | `"games"` | windows that open fullscreen by themselves: `"allow"`, `"games"` (only games), `"deny"` |
| `focus_stealing` | `"urgent"` | an app asking for focus: `"allow"`, `"urgent"` (mark it), `"deny"` |
| `master_ratio`, `master_count` | 0.55, 1 | classic tiling |
| `default_layout` | `"tile"` | classic layout of new workspaces |
| `workspaces` | `{"1",…,"9"}` | names |
| `font`, `font_size` | `{"sans","monospace"}`, 14 | fontconfig names or paths; later ones are fallbacks |
| `background` | `"#1e1e2e"` | desktop colour; `false` leaves the root window alone |
| `glass` | 0.62 | how solid the bar, menus and popups are: 0 clear … 1 (or `false`) a plain colour |
| `wallpaper` | none; `"preset:aurora"` with `load_defaults()` | `"preset:NAME"` (`aurora dusk tide dunes nebula silk topo mist`), `"~/wall.jpg"` or `{ path=, mode="fill"\|"fit"\|"stretch"\|"center"\|"tile", color= }` |
| `colors` | Catppuccin | `border_normal border_focus border_urgent bar_bg bar_fg accent_bg accent_fg dim_fg urgent_bg urgent_fg menu_bg menu_fg menu_sel_bg menu_sel_fg` |
| `bar` | | `enabled position("top"/"bottom") style("floating"/"full") height padding left center right separator hide_empty_workspaces tray_monitor tray_icon_size` |
| `tectonic` | | `gap iterations animation_ms pan_step push_radius min_width min_height spawn` |
| `zoom` | | `thumbnails min_scale step animation_ms refresh_ms` |
| `screenshot` | | `dir save clipboard` |
| `compositor` | | `backend("none"/"gl") vsync unredirect_fullscreen corner_radius shadows` |
| `idle` | | `lock_after dpms_after locker` (seconds; 0 = never) |
| `outputs` | | per-output rules, see [de.output](#settings) |
| `log` | | `level stderr targets` |
| `lua_timeout` | 2 | seconds; 0 = no limit |
| `telemetry`, `telemetry_file` | false | opt-in focus-change log for `mlcde telemetry-report` |

```lua
de.load_defaults()                -- the built-in config; then override
de.config {
  gap = 10,
  focus_follows_mouse = false,
  bar = { position = "bottom", right = { "tray", "volume", "clock" } },
  wallpaper = { path = "~/Pictures/wall.jpg", mode = "fill" },
}
print(de.get_config().bar.position)   --> bottom
print(de.mode())                      --> tectonic
de.toggle_mode()                      -- classic <-> tectonic
```

## Keys and mouse buttons

| Function | |
|---|---|
| `de.key(spec, fn, desc?)` | bind a key; `spec` like `"Mod+Shift+Return"`, `"XF86AudioRaiseVolume"` |
| `de.unkey(spec)` | remove a binding |
| `de.keys()` | `{ {key=, desc=, fn=}, … }` |
| `de.keys_help()` | the bindings in a menu (Mod+/) |
| `de.button(spec, action, {root=bool}?)` | mouse binding on windows (or the root): `action` is `"move"`, `"resize"` or `fn(client)` |

```lua
de.key("Mod+e", function() de.spawn("thunar") end, "file manager")
de.key("Mod+Shift+s", function() de.screenshot() end, "screenshot")
de.button("Mod+3", "resize")
```

## Events

`de.on(event, fn)` adds a hook; `de.emit(event, ...)` runs an event's hooks
(handy for your own events).

| Event | Arguments |
|---|---|
| `startup` | after the config ran |
| `manage`, `unmanage` | client |
| `focus` | client or nil |
| `workspace` | workspace number |
| `layout` | layout name |
| `title`, `urgent` | client |
| `bar_click` | target (`"workspace:3"`, `"layout"`, `"title"`, `"radar"`, a widget name, or nil), button, monitor |
| `monitors` | monitor count |
| `camera_move` | x, y |
| `geometry_change` | client |
| `zoom` | scale |
| `output` | output name, `"connected"` or `"disconnected"` |
| `input_device` | name, id, kind |
| `idle` | `"idle"`, `"active"` or `"lock"` |
| `screenshot` | path, width, height |
| `gamemode` | `true, client` when game mode starts, `false` when it ends |
| `notification` | app, summary, body, urgency (`"low"`/`"normal"`/`"critical"`), id: before its popup shows |

```lua
de.on("manage", function(c)
  if c.class == "mpv" then c:set_floating(true) c:center() end
end)
de.on("output", function(name, state)
  de.notify(name .. " " .. state)
end)
```

## Timers

| Function | |
|---|---|
| `de.timer(secs, fn, repeat?)` | returns an id |
| `de.every(secs, fn)`, `de.after(secs, fn)` | shorthands |
| `de.cancel(id)` | |

```lua
local id = de.every(60, function() de.bar.update("weather") end)
de.after(3, function() de.screenshot("screen") end)
```

## Processes and the session

| Function | |
|---|---|
| `de.spawn(cmd)` | run a shell command, detached |
| `de.spawn_once(cmd)` | unless already running (autostart) |
| `de.spawn_read(cmd, fn(stdout, status), {timeout=secs}?)` | run in the background and get the output; never blocks. With a timeout the command is killed after it (status -1); without, it may run as long as it likes |
| `de.quit()`, `de.restart()` | `restart` re-executes in place, keeping windows and the desk |
| `de.lock()`, `de.suspend()` | with `idle.locker` or the first installed locker |
| `de.notify(msg)` | a message in the bar |
| `de.status()` | the root window name (`xsetroot -name`) |
| `de.version`, `de.is_restart` | fields |

```lua
de.spawn_once("nm-applet")
de.spawn_read("curl -s wttr.in/?format=3", function(out, status)
  if status == 0 then de.bar.set("weather", out) end
end, { timeout = 5 })
```

## Clients (windows)

`de.focused()`, `de.clients(ws?)`, `de.client(id)` return client objects.
`de.focus("next"|"prev"|client)`, `de.swap("next"|"prev")`.

Fields: `id class instance title workspace floating fullscreen urgent fixed
transient focused visible geometry pinned on_screen world_geometry pid
bypass_compositor responding sticky hidden states`. `geometry` and `world_geometry` are
`{x, y, w, h}`; `world_geometry` (tectonic) is the world position of the
outer corner with the client size; `states` lists `_NET_WM_STATE` names like
`"fullscreen"`, `"above"`.

Methods: `close kill focus move_to(ws) set_floating(b) toggle_floating
set_fullscreen(b) toggle_fullscreen set_geometry{x,y,w,h} center raise zoom
set_border_color(color) set_sticky(b)`; tectonic:
`set_world_geometry({x,y,w,h}, {settle=true}) nudge(dx,dy) resize_by(dw,dh)
set_pinned(b) toggle_pinned reveal`.

```lua
for _, c in ipairs(de.clients()) do
  if not c.responding then de.notify(c.title .. " is not responding") end
end
local c = de.focused()
if c then c:move_to(3) end
```

## Rules

`de.rule{ match = {class=, instance=, title=}, workspace=, floating=,
fullscreen=, center=, geometry={x,y,w,h}, follow=, callback=fn(c) }`.
Match values are Lua patterns.

```lua
de.rule { match = { class = "^firefox$" }, workspace = 2 }
de.rule { match = { title = "Picture.in.Picture" }, floating = true, center = true }
```

## de.workspace

`view(n) current() count() name(n) rename(n, name) previous() next(wrap?)
prev() move_focused(n) take_focused(n)` (take = move and follow).

```lua
for i = 1, 9 do
  de.key("Mod+" .. i, function() de.workspace.view(i) end)
  de.key("Mod+Shift+" .. i, function() de.workspace.move_focused(i) end)
end
```

## de.layout

`set(name) cycle(d?) current() list() inc_ratio(d) inc_master(d)
register(name, symbol, fn(ctx))`. Built in: `tile monocle grid centered
float`, and `dwindle`, `columns` written in Lua. A layout function gets
`ctx = {x, y, w, h, n, master_count, master_ratio, workspace, monitor,
clients}` and returns one `{x, y, w, h}` per client.

```lua
de.layout.register("rows", "☰", function(ctx)
  local r = {}
  for i = 1, ctx.n do
    local y0 = ctx.y + math.floor(ctx.h * (i - 1) / ctx.n)
    local y1 = ctx.y + math.floor(ctx.h * i / ctx.n)
    r[i] = { x = ctx.x, y = y0, w = ctx.w, h = y1 - y0 }
  end
  return r
end)
```

## de.monitor

`focus(d?) count() current() geometry(i?) workarea(i?) send_focused(d?)`.
`workarea` excludes the bar and docks.

## Tectonic mode

**de.camera**: `get() -> x, y`, `set(x, y, {animate=true})`,
`pan(dx, dy, {animate=true})`, `pan_dir("left"|"right"|"up"|"down")`,
`viewport(mon?) -> {x,y,w,h}` (world rect on screen), `reveal(client)`.

**de.bookmark** (districts): `save(n, name?) jump(n) get(n) list() clear(n)
current()`.

**de.tectonic**: `settle(anchor?)` (resolve overlaps), `focus_dir(dir)`,
`center_on(c?)`, `jump_or_save(n)`, `save_bookmark(n)`, `send_to_bookmark(n)`.

```lua
de.key("Mod+Home", function() de.camera.set(0, 0) end, "back to the origin")
de.bookmark.save(5, "mail")
de.on("camera_move", function(x, y) de.bar.update("radar") end)
```

## de.zoom

`toggle() fit() set(scale, {animate=true}) get() step(n) is_open()
swap_master()`; `de.overview()` is `toggle`.

## de.bar and widgets

Built-in widgets: `workspaces layout title status radar tray`. Your own:

`de.bar.widget{ name=, text=, update=fn, interval=secs, on_click=fn(button) }`,
`de.bar.set(name, value)`, `de.bar.update(name)`, `de.bar.toggle()`,
`de.bar.redraw()`. A value is a string, `{text=, fg=, bg=}`, or a list of
those.

Ready-made: `de.widgets.clock(fmt?) cpu() mem() battery(name?) volume()
command(name, cmd, interval) async(name, cmd, interval, format(out, status))`.

```lua
de.bar.widget(de.widgets.async("weather", "curl -s 'wttr.in/?format=%t'", 900))
de.bar.widget {
  name = "load",
  interval = 5,
  update = function()
    local l = de.util.read_file("/proc/loadavg"):match("^(%S+)")
    return { text = "load " .. l, fg = tonumber(l) > 4 and "#f38ba8" or nil }
  end,
  on_click = function(button) de.spawn("alacritty -e htop") end,
}
de.config { bar = { right = { "tray", "load", "weather", "clock" } } }
```

A segment can have an `icon`, drawn before its text: `cpu memory battery[:LEVEL]
charging volume muted clock search mouse monitor keyboard palette power bell
alert camera check` or a layout name, e.g. `{ icon = "bell", text = "3" }`.

## Menus

`de.menu{ prompt=, items={...}, on_select=fn(text, index), on_cancel=fn,
allow_custom=bool }`: a search palette in the middle of the screen, for keyboard and mouse. `index` is nil for
typed text (Shift+Return, or no match with `allow_custom`).

`de.launcher{ prompt=, terminal=, commands=false }`: applications from
`.desktop` files, then `$PATH` commands, most used first.
`de.window_switcher()`, `de.choose(prompt, { label = fn or "command" })`,
`de.quick_settings()`.

```lua
de.key("Mod+x", function()
  de.choose("session", {
    lock = de.lock,
    logout = de.quit,
    reboot = "systemctl reboot",
  })
end)
```

## Screenshots

`de.screenshot(what?)` where `what` is `"region"` (default), `"screen"`,
`"monitor"`, `"window"`, or `{ mode=, file=, clipboard=, save=, delay= }`;
returns the path. `delay` (seconds) counts down in the bar first; for a region
the picker opens when it's up. Options: `de.config{ screenshot = { dir=, save=, clipboard= } }`.

```lua
de.on("screenshot", function(path) de.spawn(("notify-send Saved %q"):format(path)) end)
```

## Settings

The settings app (`mlcde settings`) saves to `~/.config/mlcde/settings.lua`.
The same is scriptable:

- **de.audio** (pactl): `available() sinks() sources() apps() default(kind)
  set_default(kind, name) set_volume(kind, target?, pct) set_mute(kind,
  target?, on|"toggle") volume() -> pct, muted change(delta) toggle_mute()`;
  kind is `"sink"` or `"source"`.
- **de.output** (RandR): `list()` → `{ name, connected, enabled, primary, x,
  y, w, h, rate, rotation, modes }`; `set{ name=, mode="WxH", rate=, x=, y=,
  primary=, enabled=, rotation= }`; `apply{ {...}, {...} }` (several at
  once). Rules applied at startup and on hotplug:
  `de.config{ outputs = { ["HDMI-1"] = { mode="auto", rate=144, right_of="eDP-1" } } }`.
- **de.input** (XInput2): `list()`, `set{ device=, speed=, accel_profile=,
  natural_scroll=, tap= }`.
- **de.keyboard**: `get()`, `set{ layouts="us,ru", options=, repeat_delay=,
  repeat_rate= }`.
- **de.power**: `get()`, `set{ blank=, off=, lock=, lock_cmd= }`, `locker()`.
- **de.settings**: `enabled` (set false to ignore the file), `path`, `data`,
  `load() save() set(section, key, value) reset(section, key?) state(section?)
  apply(section?) open(panel?) profile() current_layout() try_outputs(layout,
  secs) confirm_outputs() revert_outputs() pending_outputs()`.

```lua
de.key("XF86AudioRaiseVolume", function() de.audio.change(5) end)
de.key("XF86AudioMute", de.audio.toggle_mute)
de.input.set { device = "Logitech USB Optical Mouse", accel_profile = "flat" }
```

## de.notifications

mlcde serves `org.freedesktop.Notifications` (what `notify-send`, browsers
and chat apps use) unless another daemon already does, and shows popups in a
corner of the focused monitor. Left click runs the default action and closes
a popup, any other button just closes it. Options: `de.config{ notifications
= { enabled=, timeout=, width=, position=, max_visible= } }`.

`dismiss(id?)` (all without an id), `history()` and `shown()` (lists of
`{ id, app, summary, body, urgency, time }`), `serving()`, `menu()`
(Mod+Shift+n). A hook can filter or route:

```lua
de.on("notification", function(app, summary, body, urgency, id)
  if app == "Spotify" then
    de.notifications.dismiss(id)        -- no popup
    de.bar.set("music", summary)
  end
end)
```

## Game mode

`de.gamemode(what?)` returns `active, client`. `true` forces game mode on,
`false` off, `"auto"` goes back to automatic (a focused fullscreen window, or
one with `_NET_WM_BYPASS_COMPOSITOR = 1`). While it's on the compositor is
suspended, the game's monitor's bar isn't drawn, widgets tick 4× slower and
telemetry is buffered. Hook: `gamemode` with `(true, client)` / `(false)`.

## de.compositor

`active()`, `info()` → `{ active, suspended, renderer, frames, error }`. Turn
it on with `de.config{ compositor = { backend = "gl" } }`.

## Logging

`de.log(...)` (and `print`) log at info under the target `"lua"`;
`de.log.error/warn/info/debug/trace(...)` pick the level;
`de.log.level("debug")` or `de.log.level("compositor", "debug")` change
levels at runtime; `de.log.tail(n)` returns the last lines; `de.log.file()`
the path. `de.debug.panic()` panics inside the WM to test that it recovers.

`de.debug.stats()` measures responsiveness: `{ turns, busy_ms, uptime,
histogram, worst, minutes, slow }`, where a stall is `{ ms, what, step_ms, ago }`
and `what` names the slowest step of the turn (`hook focus`, `widget clock`,
`Lua function at init.lua:40`, `X ConfigureRequest`, `IPC`, `drawing`, …).
`minutes` holds the worst turn of each of the last 60 minutes. `stats_text()`
is the same as a report (`mlcde stats`), `stats_reset()` starts over.

## de.util

| Function | |
|---|---|
| `read(cmd)`, `run(cmd) -> ok, output` | run and wait: **block the WM**, prefer `de.spawn_read` |
| `read_file(path)` | contents or nil |
| `have(cmd)` | is it on `$PATH` |
| `executables()` | commands on `$PATH` (cached) |
| `apps()` | `.desktop` applications: `{ id, name, generic, comment, keywords, exec, terminal, icon }` (cached) |
| `usage()`, `count_use(key)` | launcher use counts |
| `trim(s)`, `shell_quote(s)`, `serialize(v)` | strings |
| `idle_ms()` | time since the last input |
| `exe()` | path of the running binary |
| `arrow(dx, dy)` | a compass arrow for a direction |

`require` also searches the config directory, so you can split your config
into modules.
