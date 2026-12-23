---@meta
-- LuaLS type stubs for the mlcde Lua API (`de`). Not loaded by mlcde: it is
-- for your editor. Get a copy with `mlcde lua-stubs > ~/.config/mlcde/de.meta.lua`
-- (see README, "Editor support"). Workspaces, monitors and districts count from 1.

---@class de
de = {}

---@type string
de.version = ""
--- True while the config runs after `de.restart()` (rather than at login).
---@type boolean
de.is_restart = false

------------------------------------------------------------------------
-- Configuration

---@alias de.Color string  "#rrggbb"
---@alias de.Mode "classic"|"tectonic"
---@alias de.Rect {x: integer, y: integer, w: integer, h: integer}

---@class de.BarConfig
---@field enabled? boolean
---@field position? "top"|"bottom"
---@field style? "floating"|"full" rounded islands, or one strip
---@field height? integer 0 = fit the font
---@field padding? integer
---@field left? string[] widget names: workspaces, layout, title, status, radar, tray, or your own
---@field center? string[]
---@field right? string[]
---@field separator? string
---@field hide_empty_workspaces? boolean
---@field tray_monitor? integer which monitor's bar shows the tray (1-based)
---@field tray_icon_size? integer 0 = fit the bar

---@class de.Colors
---@field border_normal? de.Color
---@field border_focus? de.Color
---@field border_urgent? de.Color
---@field bar_bg? de.Color
---@field bar_fg? de.Color
---@field accent_bg? de.Color
---@field accent_fg? de.Color
---@field dim_fg? de.Color
---@field urgent_bg? de.Color
---@field urgent_fg? de.Color
---@field menu_bg? de.Color
---@field menu_fg? de.Color
---@field menu_sel_bg? de.Color
---@field menu_sel_fg? de.Color

---@class de.TectonicConfig
---@field gap? integer space kept between windows
---@field iterations? integer solver passes
---@field animation_ms? integer
---@field pan_step? integer
---@field push_radius? integer
---@field min_width? integer
---@field min_height? integer
---@field spawn? {mode?: string, name?: string}

---@class de.ZoomConfig
---@field thumbnails? boolean
---@field min_scale? number
---@field step? number
---@field animation_ms? integer
---@field refresh_ms? integer

---@class de.ScreenshotConfig
---@field dir? string
---@field save? boolean
---@field clipboard? boolean

---@class de.CompositorConfig
---@field backend? "none"|"gl"
---@field vsync? boolean
---@field unredirect_fullscreen? boolean
---@field corner_radius? integer rounded window corners, pixels (0 = square)
---@field shadows? boolean

---@class de.IdleConfig
---@field lock_after? integer seconds idle before locking (0 = never); needs a locker
---@field dpms_after? integer seconds idle before the screen turns off (0 = never)
---@field locker? string command that locks and stays running until unlocked

---@class de.LogConfig
---@field level? "error"|"warn"|"info"|"debug"|"trace"
---@field stderr? "error"|"warn"|"info"|"debug"|"trace"
---@field targets? table<string, string> per-target levels, e.g. { compositor = "debug" }

---@class de.OutputRule
---@field mode? string "auto" or "WxH"
---@field rate? number
---@field right_of? string
---@field left_of? string
---@field above? string
---@field below? string
---@field x? integer
---@field y? integer
---@field rotation? "normal"|"left"|"right"|"inverted"
---@field primary? boolean
---@field enabled? boolean

---@class de.NotifyConfig
---@field enabled? boolean serve org.freedesktop.Notifications unless another daemon does
---@field timeout? number seconds a popup stays when the app doesn't say (critical: until closed)
---@field width? integer
---@field position? "top_right"|"top_left"|"bottom_right"|"bottom_left"
---@field max_visible? integer

---@class de.WallpaperConfig
---@field path? string PNG or JPEG; ~ is expanded
---@field mode? "fill"|"fit"|"stretch"|"center"|"tile"
---@field color? de.Color

---@class de.Config
---@field mode? de.Mode
---@field modkey? string e.g. "Mod4"
---@field border_width? integer
---@field gap? integer sets gap_inner and gap_outer
---@field gap_inner? integer
---@field gap_outer? integer
---@field smart_borders? boolean
---@field smart_gaps? boolean
---@field focus_follows_mouse? boolean
---@field click_to_focus? boolean
---@field fullscreen_on_open? "allow"|"games"|"deny" windows that open fullscreen by themselves
---@field focus_stealing? "allow"|"urgent"|"deny" what happens when an app asks for focus
---@field master_ratio? number
---@field master_count? integer
---@field default_layout? string
---@field workspaces? string[] names
---@field font? string|string[] fontconfig names or paths; later ones are fallbacks
---@field font_size? number pixels
---@field background? de.Color|false desktop colour; false leaves the root window alone
---@field wallpaper? string|de.WallpaperConfig|false "preset:aurora" (dusk, tide, dunes, nebula, silk, topo, mist) or a PNG/JPEG file
---@field glass? number|boolean 0 = clear glass, 1 or false = solid colours
---@field colors? de.Colors
---@field bar? de.BarConfig
---@field tectonic? de.TectonicConfig
---@field zoom? de.ZoomConfig
---@field screenshot? de.ScreenshotConfig
---@field compositor? de.CompositorConfig
---@field idle? de.IdleConfig
---@field outputs? table<string, de.OutputRule> keyed by output name
---@field log? de.LogConfig
---@field lua_timeout? number seconds a single Lua call may run (0 = no limit)
---@field notifications? de.NotifyConfig
---@field telemetry? boolean
---@field telemetry_file? string

--- Changes options; anything left out keeps its value.
---@param t de.Config
function de.config(t) end

--- The current options, in the same shape as `de.config` takes.
---@return de.Config
function de.get_config() end

--- Runs the built-in default config (then override what you need).
function de.load_defaults() end

---@return de.Mode
function de.mode() end

--- Switches between classic and tectonic mode.
function de.toggle_mode() end

------------------------------------------------------------------------
-- Keys, buttons, events, timers

--- Binds a key, e.g. `de.key("Mod+Shift+Return", fn, "terminal")`.
---@param spec string
---@param fn fun()
---@param desc? string shown by de.keys_help()
function de.key(spec, fn, desc) end

---@param spec string
function de.unkey(spec) end

---@return {key: string, desc: string, fn: fun()}[]
function de.keys() end

--- Shows the key bindings in a menu.
function de.keys_help() end

--- Binds a mouse button on windows (or the root with `{root=true}`).
---@param spec string e.g. "Mod+1"
---@param action "move"|"resize"|fun(c: de.Client)
---@param opts? {root?: boolean}
function de.button(spec, action, opts) end

---@alias de.Event
---| "startup" # after the config has run
---| "manage" # fn(client)
---| "unmanage" # fn(client)
---| "focus" # fn(client|nil)
---| "workspace" # fn(n)
---| "layout" # fn(name)
---| "title" # fn(client)
---| "urgent" # fn(client)
---| "bar_click" # fn(target, button, monitor)
---| "monitors" # fn(count)
---| "camera_move" # fn(x, y)
---| "geometry_change" # fn(client)
---| "zoom" # fn(scale)
---| "output" # fn(name, "connected"|"disconnected")
---| "input_device" # fn(name, id, kind)
---| "idle" # fn("idle"|"active"|"lock")
---| "screenshot" # fn(path, w, h)
---| "notification" # fn(app, summary, body, urgency, id): before the popup shows
---| "gamemode" # fn(on, client?)

--- Adds a hook.
---@param event de.Event
---@param fn function
function de.on(event, fn) end

--- Runs an event's hooks.
---@param event de.Event
---@param ... any
function de.emit(event, ...) end

--- Runs `fn` after `secs`, again every `secs` if `rep`. Returns an id for `de.cancel`.
---@param secs number
---@param fn fun()
---@param rep? boolean
---@return integer
function de.timer(secs, fn, rep) end

---@param secs number
---@param fn fun()
---@return integer
function de.every(secs, fn) end

---@param secs number
---@param fn fun()
---@return integer
function de.after(secs, fn) end

---@param id integer
function de.cancel(id) end

------------------------------------------------------------------------
-- Processes and session

--- Starts a shell command, detached.
---@param cmd string
function de.spawn(cmd) end

--- Starts `cmd` unless a process with that command line is running.
---@param cmd string
function de.spawn_once(cmd) end

--- Runs `cmd` in the background and calls `fn(stdout, status)` when it ends
--- (status -1: killed after the timeout).
---@param cmd string
---@param fn fun(stdout: string, status: integer)
---@param opts? {timeout?: number}
function de.spawn_read(cmd, fn, opts) end

function de.quit() end
--- Re-executes mlcde in place; windows and the tectonic world are kept.
function de.restart() end
--- Shows a message in the bar.
---@param msg string
function de.notify(msg) end
--- The root window name (`xsetroot -name`), shown by the "status" widget.
---@return string
function de.status() end
--- Locks the screen with the configured or first installed locker.
function de.lock() end
--- Locks (if a locker exists) and suspends.
function de.suspend() end

--- Game mode: with no argument, returns whether it's on and the game.
--- true forces it on, false off, "auto" follows the focused window again.
---@param what? boolean|"auto"
---@return boolean active
---@return de.Client? game
function de.gamemode(what) end

---@class de.ScreenshotOpts
---@field mode? "region"|"screen"|"monitor"|"window"
---@field file? string
---@field clipboard? boolean
---@field save? boolean
---@field delay? number seconds to wait first, with a countdown in the bar

--- Takes a screenshot; returns the path it will be written to (if saved).
---@param what? "region"|"screen"|"monitor"|"window"|de.ScreenshotOpts
---@return string?
function de.screenshot(what) end

------------------------------------------------------------------------
-- Clients

---@class de.Client
---@field id integer X window id
---@field class string
---@field instance string
---@field title string
---@field workspace integer
---@field floating boolean
---@field fullscreen boolean
---@field urgent boolean
---@field fixed boolean
---@field transient boolean
---@field focused boolean
---@field visible boolean
---@field geometry de.Rect
---@field pinned boolean
---@field on_screen boolean
---@field world_geometry de.Rect? tectonic: world x,y of the outer corner, client w,h
---@field pid integer?
---@field bypass_compositor integer _NET_WM_BYPASS_COMPOSITOR: 0 none, 1 unredirect me, 2 keep compositing
---@field responding boolean answers _NET_WM_PING
---@field sticky boolean
---@field hidden boolean
---@field states string[] e.g. { "fullscreen", "above" }
local Client = {}
function Client:close() end
function Client:kill() end
function Client:focus() end
---@param ws integer
function Client:move_to(ws) end
---@param b boolean
function Client:set_floating(b) end
function Client:toggle_floating() end
---@param b boolean
function Client:set_fullscreen(b) end
function Client:toggle_fullscreen() end
---@param r de.Rect
function Client:set_geometry(r) end
function Client:center() end
function Client:raise() end
--- Classic: swap with the master.
function Client:zoom() end
---@param color de.Color
function Client:set_border_color(color) end
---@param r de.Rect
---@param opts? {settle?: boolean}
function Client:set_world_geometry(r, opts) end
---@param dx integer
---@param dy integer
function Client:nudge(dx, dy) end
---@param dw integer
---@param dh integer
function Client:resize_by(dw, dh) end
---@param b boolean
function Client:set_pinned(b) end
function Client:toggle_pinned() end
--- Tectonic: moves the camera to show it.
function Client:reveal() end
--- Classic: follows its monitor's workspace; tectonic: pinned.
---@param b boolean
function Client:set_sticky(b) end

---@return de.Client?
function de.focused() end
---@param ws? integer only this workspace
---@return de.Client[]
function de.clients(ws) end
---@param id integer
---@return de.Client?
function de.client(id) end
---@param what "next"|"prev"|de.Client
function de.focus(what) end
---@param dir "next"|"prev"
function de.swap(dir) end

---@class de.Rule
---@field match {class?: string, instance?: string, title?: string}
---@field workspace? integer
---@field floating? boolean
---@field fullscreen? boolean
---@field center? boolean
---@field geometry? de.Rect
---@field follow? boolean
---@field callback? fun(c: de.Client)

---@param r de.Rule
function de.rule(r) end

------------------------------------------------------------------------
-- Workspaces, layouts, monitors

de.workspace = {}
---@param n integer
function de.workspace.view(n) end
---@return integer
function de.workspace.current() end
---@return integer
function de.workspace.count() end
---@param n integer
---@return string?
function de.workspace.name(n) end
---@param n integer
---@param name string
function de.workspace.rename(n, name) end
function de.workspace.previous() end
---@param wrap? boolean
function de.workspace.next(wrap) end
function de.workspace.prev() end
---@param n integer
function de.workspace.move_focused(n) end
--- Moves the focused window to workspace n and follows it.
---@param n integer
function de.workspace.take_focused(n) end

---@class de.LayoutCtx
---@field x integer
---@field y integer
---@field w integer
---@field h integer
---@field n integer
---@field master_count integer
---@field master_ratio number
---@field workspace integer
---@field monitor integer
---@field clients de.Client[]

de.layout = {}
---@param name string
function de.layout.set(name) end
---@param d? integer
function de.layout.cycle(d) end
---@return string
function de.layout.current() end
---@return string[]
function de.layout.list() end
---@param d number
function de.layout.inc_ratio(d) end
---@param d integer
function de.layout.inc_master(d) end
---@param name string
---@param symbol string
---@param fn fun(ctx: de.LayoutCtx): de.Rect[]
function de.layout.register(name, symbol, fn) end

de.monitor = {}
---@param d? integer
function de.monitor.focus(d) end
---@return integer
function de.monitor.count() end
---@return integer
function de.monitor.current() end
---@param i? integer
---@return de.Rect?
function de.monitor.geometry(i) end
---@param i? integer
---@return de.Rect?
function de.monitor.workarea(i) end
---@param d? integer
function de.monitor.send_focused(d) end

------------------------------------------------------------------------
-- Tectonic mode

de.camera = {}
---@return integer x, integer y
function de.camera.get() end
---@param x integer
---@param y integer
---@param opts? {animate?: boolean}
function de.camera.set(x, y, opts) end
---@param dx integer
---@param dy integer
---@param opts? {animate?: boolean}
function de.camera.pan(dx, dy, opts) end
---@param dir "left"|"right"|"up"|"down"
function de.camera.pan_dir(dir) end
---@param mon? integer
---@return de.Rect
function de.camera.viewport(mon) end
---@param c de.Client
function de.camera.reveal(c) end

de.bookmark = {}
---@param n integer
---@param name? string
function de.bookmark.save(n, name) end
---@param n integer
---@return boolean
function de.bookmark.jump(n) end
---@param n integer
---@return {x: integer, y: integer, name: string}?
function de.bookmark.get(n) end
---@return {n: integer, x: integer, y: integer, name: string}[]
function de.bookmark.list() end
---@param n integer
function de.bookmark.clear(n) end
---@return integer?
function de.bookmark.current() end

de.tectonic = {}
---@param anchor? de.Client
function de.tectonic.settle(anchor) end
---@param dir "left"|"right"|"up"|"down"
function de.tectonic.focus_dir(dir) end
---@param c? de.Client
function de.tectonic.center_on(c) end
---@param n integer
function de.tectonic.jump_or_save(n) end
---@param n integer
function de.tectonic.save_bookmark(n) end
---@param n integer
function de.tectonic.send_to_bookmark(n) end

--- Opens or closes the zoom view.
function de.overview() end

de.zoom = {}
function de.zoom.toggle() end
function de.zoom.fit() end
---@param scale number
---@param opts? {animate?: boolean}
function de.zoom.set(scale, opts) end
---@return number
function de.zoom.get() end
---@param n integer
function de.zoom.step(n) end
---@return boolean
function de.zoom.is_open() end
function de.zoom.swap_master() end

------------------------------------------------------------------------
-- Bar, menus, widgets

---@alias de.Segment string|{text?: string, icon?: string, fg?: de.Color, bg?: de.Color}
---@alias de.WidgetValue de.Segment|de.Segment[]

---@class de.Widget
---@field name string
---@field text? de.WidgetValue
---@field update? fun(): de.WidgetValue?
---@field interval? number seconds between updates
---@field on_click? fun(button: integer)

de.bar = {}
---@param w de.Widget
function de.bar.widget(w) end
---@param name string
---@param value de.WidgetValue
function de.bar.set(name, value) end
---@param name string
function de.bar.update(name) end
function de.bar.toggle() end
function de.bar.redraw() end

---@class de.MenuOpts
---@field prompt? string
---@field items string[]
---@field on_select fun(text: string, index: integer?)
---@field on_cancel? fun()
---@field allow_custom? boolean Shift+Return (or no match) returns the typed text

---@param opts de.MenuOpts
function de.menu(opts) end

--- Applications and commands, most used first.
---@param opts? {prompt?: string, terminal?: string, commands?: boolean}
function de.launcher(opts) end
function de.window_switcher() end
--- A menu of labelled actions: a function or a shell command each.
---@param prompt string
---@param actions table<string, string|fun()>
function de.choose(prompt, actions) end
function de.quick_settings() end

de.widgets = {}
---@param fmt? string strftime format
---@param interval? number
---@return de.Widget
function de.widgets.clock(fmt, interval) end
---@param interval? number
---@return de.Widget
function de.widgets.cpu(interval) end
---@param interval? number
---@return de.Widget
function de.widgets.mem(interval) end
---@param name? string e.g. "BAT0"
---@param interval? number
---@return de.Widget
function de.widgets.battery(name, interval) end
---@param interval? number
---@return de.Widget
function de.widgets.volume(interval) end
---@param name string
---@param cmd string
---@param interval number
---@return de.Widget
function de.widgets.command(name, cmd, interval) end
--- A widget fed by a command run in the background.
---@param name string
---@param cmd string
---@param interval number
---@param format? fun(out: string, status: integer): de.WidgetValue
---@return de.Widget
function de.widgets.async(name, cmd, interval, format) end

------------------------------------------------------------------------
-- Settings: sound, monitors, input, keyboard, power

---@alias de.AudioKind "sink"|"source"

de.audio = {}
---@return boolean
function de.audio.available() end
---@return table[]
function de.audio.sinks() end
---@return table[]
function de.audio.sources() end
---@return table[]
function de.audio.apps() end
---@param kind de.AudioKind
---@return string?
function de.audio.default(kind) end
---@param kind de.AudioKind
---@param name string
function de.audio.set_default(kind, name) end
---@param kind de.AudioKind
---@param target? string device, default if nil
---@param pct integer|string
function de.audio.set_volume(kind, target, pct) end
---@param kind de.AudioKind
---@param target? string
---@param on boolean|"toggle"
function de.audio.set_mute(kind, target, on) end
---@return integer? volume, boolean? muted
function de.audio.volume() end
---@param delta integer percent
function de.audio.change(delta) end
function de.audio.toggle_mute() end

---@class de.Output
---@field name string
---@field connected boolean
---@field enabled boolean
---@field primary boolean
---@field x integer
---@field y integer
---@field w integer
---@field h integer
---@field rate number
---@field rotation string
---@field modes table[]

de.output = {}
---@return de.Output[]
function de.output.list() end
---@param t {name: string, mode?: string, rate?: number, x?: integer, y?: integer, primary?: boolean, enabled?: boolean, rotation?: string}
---@return boolean changed
function de.output.set(t) end
---@param list table[]
---@return boolean changed
function de.output.apply(list) end

de.input = {}
---@return {id: integer, name: string, type: "pointer"|"touchpad"|"keyboard", settings: table}[]
function de.input.list() end
---@param t {device: string, speed?: number, accel_profile?: string, natural_scroll?: boolean, tap?: boolean}
function de.input.set(t) end

de.keyboard = {}
---@return {layouts: string, options: string, repeat_delay: integer, repeat_rate: integer}
function de.keyboard.get() end
---@param t {layouts?: string, options?: string, repeat_delay?: integer, repeat_rate?: integer}
function de.keyboard.set(t) end

de.power = {}
---@return {blank: integer, off: integer, lock: integer, lock_cmd: string}
function de.power.get() end
---@param t {blank?: integer, off?: integer, lock?: integer, lock_cmd?: string}
function de.power.set(t) end
--- The lock command that would be used, or nil.
---@return string?
function de.power.locker() end

--- The settings file (~/.config/mlcde/settings.lua) and the settings app.
de.settings = {}
---@type boolean set false in init.lua to ignore the settings file
de.settings.enabled = true
---@type string
de.settings.path = ""
---@type table
de.settings.data = {}
---@return string? panel the settings app was asked to show
function de.settings.take_panel() end
function de.settings.load() end
function de.settings.save() end
---@param section "input"|"keyboard"|"audio"|"outputs"|"power"|"appearance"
---@param key string
---@param value any
function de.settings.set(section, key, value) end
---@param section string
---@param key? string
function de.settings.reset(section, key) end
---@param section? string
---@return table
function de.settings.state(section) end
---@param section? string
function de.settings.apply(section) end
---@param panel? "sound"|"mouse"|"monitors"|"keyboard"|"appearance"|"power"
function de.settings.open(panel) end
--- The saved monitor profile for this set of outputs.
---@param list? de.Output[]
function de.settings.profile(list) end
---@param list? de.Output[]
function de.settings.current_layout(list) end
--- Applies a monitor layout, reverting after `secs` unless confirmed.
---@param layout table
---@param secs? number
function de.settings.try_outputs(layout, secs) end
function de.settings.confirm_outputs() end
function de.settings.revert_outputs() end
---@return boolean
function de.settings.pending_outputs() end

---@class de.Notification
---@field id integer
---@field app string
---@field summary string
---@field body string markup removed
---@field urgency "low"|"normal"|"critical"
---@field time integer unix time

--- The built-in notification daemon.
de.notifications = {}
--- Closes one notification, or all; in a "notification" hook this stops it showing.
---@param id? integer
function de.notifications.dismiss(id) end
---@return de.Notification[] newest first, up to 50
function de.notifications.history() end
---@return de.Notification[]
function de.notifications.shown() end
--- True while mlcde owns org.freedesktop.Notifications.
---@return boolean
function de.notifications.serving() end
--- A menu of recent notifications.
function de.notifications.menu() end

de.compositor = {}
---@return boolean
function de.compositor.active() end
---@return {active: boolean, suspended: boolean, renderer: string?, frames: integer, error: string?}
function de.compositor.info() end

------------------------------------------------------------------------
-- Logging and debugging

--- `de.log(...)` logs at info under "lua" (so does print).
---@overload fun(...: any)
de.log = {}
---@param ... any
function de.log.error(...) end
---@param ... any
function de.log.warn(...) end
---@param ... any
function de.log.info(...) end
---@param ... any
function de.log.debug(...) end
---@param ... any
function de.log.trace(...) end
--- `level("debug")` sets the default; `level("compositor", "debug")` one target.
---@param target_or_level string
---@param level? string
function de.log.level(target_or_level, level) end
---@param n? integer
---@return string
function de.log.tail(n) end
---@return string?
function de.log.file() end

de.debug = {}
--- Panics inside the WM, to test crash recovery.
function de.debug.panic() end

---@class de.Stall
---@field ms number how long the turn kept the WM busy
---@field what string its slowest step, e.g. "hook focus", "widget clock", "X ConfigureRequest"
---@field step_ms number how long that step took
---@field ago number seconds

---@class de.StatsMinute
---@field ago number seconds since the minute started
---@field turns integer
---@field busy_ms number
---@field worst_ms number
---@field what string

---@class de.Stats
---@field turns integer main-loop turns since start (or the last reset)
---@field busy_ms number time spent working (not waiting)
---@field uptime number seconds
---@field histogram table<string, integer> turns per duration bucket
---@field worst de.Stall?
---@field minutes de.StatsMinute[] newest first, up to an hour
---@field slow de.Stall[] the last turns over 50 ms, newest first

--- Main-loop latency: how long turns take and what made them slow.
---@return de.Stats
function de.debug.stats() end

--- The same as a readable report (what `mlcde stats` prints).
---@return string
function de.debug.stats_text() end

--- Starts the latency numbers over.
function de.debug.stats_reset() end

------------------------------------------------------------------------
-- Utilities

de.util = {}
--- Runs `cmd` and returns its output. Blocks the WM: prefer de.spawn_read.
---@param cmd string
---@return string
function de.util.read(cmd) end
--- Runs `cmd` and waits. Blocks the WM: prefer de.spawn_read.
---@param cmd string
---@return boolean ok, string output
function de.util.run(cmd) end
---@param path string
---@return string?
function de.util.read_file(path) end
---@return string[]
function de.util.executables() end
---@param cmd string
---@return boolean
function de.util.have(cmd) end
---@class de.App
---@field id string desktop file id
---@field name string
---@field generic string
---@field comment string
---@field keywords string[]
---@field exec string
---@field terminal boolean
---@field icon string
---@return de.App[]
function de.util.apps() end
---@return table<string, integer>
function de.util.usage() end
---@param key string
function de.util.count_use(key) end
---@param s string
---@return string
function de.util.trim(s) end
---@param s string
---@return string
function de.util.shell_quote(s) end
---@param v any
---@param indent? string
---@return string
function de.util.serialize(v, indent) end
--- Milliseconds since the last keyboard or mouse input.
---@return integer
function de.util.idle_ms() end
--- Path of the running mlcde binary.
---@return string?
function de.util.exe() end
--- Compass arrow pointing along (dx, dy).
---@param dx number
---@param dy number
---@return string
function de.util.arrow(dx, dy) end
