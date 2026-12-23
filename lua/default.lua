-- mlcde default configuration.
-- Copy to ~/.config/mlcde/init.lua and edit:   mlcde default-config > ~/.config/mlcde/init.lua
-- Reload with Mod+Shift+r. Errors are shown in the bar; the default config is
-- used as a fallback so you are never locked out.

-- $TERMINAL if set, else the nicest terminal that is installed.
local function first_installed(list)
  local have = {}
  for _, e in ipairs(de.util.executables()) do have[e] = true end
  for _, t in ipairs(list) do if have[t] then return t end end
end
local terminal = os.getenv("TERMINAL")
  or first_installed { "alacritty", "kitty", "wezterm", "ghostty", "st", "konsole", "xfce4-terminal", "gnome-terminal" }
  or "xterm"

-- "tectonic": one endless 2D desk, windows keep their size and never overlap,
--             the screen is a camera you pan around (Mod+h/j/k/l).
-- "classic":  numbered workspaces with tiling layouts.
-- Mod+Shift+e → "switch mode" flips between them; MLCDE_MODE=classic picks one at login.
local mode = os.getenv("MLCDE_MODE") or "tectonic"
local tectonic = mode == "tectonic"

de.config {
  mode = mode,
  tectonic = {
    gap = 16,                     -- space kept between windows
    spawn = "free",               -- new windows: "free" = nearest empty spot (nothing moves),
                                  --              "push" = middle of the view, neighbours pushed aside
    animation_ms = 120,           -- camera pans and windows sliding aside (0 = instant)
    pan_step = 0.45,              -- Mod+h/j/k/l pans this much of the screen
    push_radius = 0,              -- only push windows this close to the moved one (0 = any)
    min_width = 320, min_height = 200,
  },
  -- Records focus changes and WM actions (window ids only, no titles) to
  -- ~/.local/share/mlcde/telemetry.csv; compare the modes with `mlcde telemetry-report`.
  -- Off unless you turn it on; the bar says so when recording starts.
  telemetry = false,
  -- Lock the screen after 10 idle minutes (with the first installed locker:
  -- xsecurelock, i3lock, slock...), turn it off after 15. 0 = never.
  idle = { lock_after = 600, dpms_after = 900 },
  modkey = "Mod4",                -- "Mod4" (Super) or "Mod1" (Alt)
  workspaces = { "1", "2", "3", "4", "5", "6", "7", "8", "9" },
  default_layout = "tile",        -- tile bstack monocle grid centered float dwindle columns
  master_ratio = 0.55,
  master_count = 1,
  border_width = 2,
  gap_inner = 6,
  gap_outer = 6,
  smart_borders = true,           -- no border when a window is alone / in monocle
  smart_gaps = false,
  focus_follows_mouse = true,
  click_to_focus = true,
  fullscreen_on_open = "games",   -- windows that open fullscreen by themselves: "allow" | "games" | "deny"
  focus_stealing = "urgent",      -- apps asking for focus: "allow" | "urgent" (mark it) | "deny"
  font = { "sans", "monospace" }, -- fontconfig names or file paths; later ones are fallbacks
  font_size = 14,                 -- pixels
  background = "#1e1e2e",          -- desktop colour; false: leave the root window alone (feh & co.)
  -- Built in and seamless: "preset:aurora", dusk, tide, dunes, nebula, silk, topo, mist.
  -- Or your own PNG/JPEG: { path = "~/Pictures/wall.jpg", mode = "fill" }  (fill|fit|stretch|center|tile);
  -- false: none, just the colour above.
  wallpaper = "preset:aurora",
  glass = 0.62,                   -- bar, menus, popups: 0 = clear glass ... 1 = solid colour
  notifications = {                -- built-in notification daemon (off if dunst & co. already run)
    enabled = true, timeout = 5, width = 360, position = "top_right", max_visible = 5,
  },
  colors = {
    border_normal = "#45475a", border_focus = "#89b4fa", border_urgent = "#f38ba8",
    bar_bg = "#181825", bar_fg = "#cdd6f4", dim_fg = "#6c7086",
    accent_bg = "#89b4fa", accent_fg = "#11111b",
    urgent_bg = "#f38ba8", urgent_fg = "#11111b",
    menu_bg = "#181825", menu_fg = "#cdd6f4", menu_sel_bg = "#89b4fa", menu_sel_fg = "#11111b",
  },
  bar = {
    enabled = true,
    position = "top",
    style = "floating",           -- "floating" = rounded glass islands, "full" = one strip
    height = 0,                   -- 0 = fit font
    padding = 9,
    left = tectonic and { "radar" } or { "workspaces", "layout" },  -- radar: camera + where windows are
    center = { "title" },
    right = { "status", "tray", "volume", "cpu", "mem", "battery", "clock" },  -- tray: app icons
    tray_monitor = 1,             -- which monitor's bar shows the tray
    tray_icon_size = 0,           -- 0 = fit the bar
    separator = "",
    hide_empty_workspaces = false,
  },
}

------------------------------------------------------------------------
-- Bar widgets. "status" shows the root window name (xsetroot -name ...).
de.bar.widget(de.widgets.clock("%a %d %b  %H:%M"))
de.bar.widget(de.widgets.cpu())
de.bar.widget(de.widgets.mem())
de.bar.widget(de.widgets.battery("BAT0"))
-- volume: scroll to change, click to mute, right click: sound settings, middle click: quick settings
de.bar.widget(de.widgets.volume())

------------------------------------------------------------------------
-- Keys. "Mod" is the modkey above.
local key = de.key

key("Mod+Return",        function() de.spawn(terminal) end, "terminal")
key("Mod+p",             function() de.launcher { terminal = terminal } end, "run launcher")
key("Mod+Tab",           function() de.window_switcher() end, "window switcher")
key("Mod+slash",         function() de.keys_help() end, "list key bindings")
key("Mod+Shift+q",       function() local c = de.focused(); if c then c:close() end end, "close window")
key("Mod+Shift+space",   function() local c = de.focused(); if c then c:toggle_floating() end end, "toggle floating")
key("Mod+f",             function() local c = de.focused(); if c then c:toggle_fullscreen() end end, "toggle fullscreen")
key("Mod+Shift+b",       function() de.bar.toggle() end, "toggle bar")
key("Mod+Shift+n",       function() de.notifications.menu() end, "notification history")
key("Mod+Ctrl+n",        function() de.notifications.dismiss() end, "dismiss notifications")
-- Settings: sound, mouse & touchpad, monitors, keyboard, appearance, power
-- (saved to ~/.config/mlcde/settings.lua, applied at every login).
key("Mod+Shift+s",       function() de.settings.open() end, "settings")
key("Mod+Shift+v",       function() de.quick_settings() end, "quick settings (volume, output)")
-- Zoom view: the whole desktop at a glance (classic: all workspaces). Drag
-- windows around in it, Shift+click to select several, Esc to go back.
key("Mod+o",             function() de.zoom.toggle() end, "zoom out to see everything")
key("Mod+minus",         function() de.zoom.step(-1) end, "zoom out")
key("Mod+equal",         function() de.zoom.step(1) end, "zoom in")
-- Screenshots: saved to ~/Pictures/Screenshots and copied to the clipboard
-- (see the `screenshot` config section). In region mode drag an area or click
-- a window; Enter takes the highlighted window or the monitor, Esc cancels.
-- Built-in GPU compositor (experimental, off by default):
-- de.config { compositor = { backend = "gl" } }
local function shot(o) return function() de.screenshot(o) end end
key("Print",             shot("region"), "screenshot: region or window")
key("Shift+Print",       shot("screen"), "screenshot: whole screen")
key("Alt+Print",         shot("window"), "screenshot: focused window")
key("Control+Print",     shot({ mode = "region", save = false }), "screenshot: region to clipboard only")

if tectonic then
  -- The desk: pan the camera, move/resize windows (neighbours make room).
  local step = 64
  local function with(f) return function() local c = de.focused(); if c then f(c) end end end
  key("Mod+h",           function() de.camera.pan_dir("left") end, "pan left")
  key("Mod+j",           function() de.camera.pan_dir("down") end, "pan down")
  key("Mod+k",           function() de.camera.pan_dir("up") end, "pan up")
  key("Mod+l",           function() de.camera.pan_dir("right") end, "pan right")
  key("Mod+Left",        function() de.tectonic.focus_dir("left") end, "focus window to the left")
  key("Mod+Down",        function() de.tectonic.focus_dir("down") end, "focus window below")
  key("Mod+Up",          function() de.tectonic.focus_dir("up") end, "focus window above")
  key("Mod+Right",       function() de.tectonic.focus_dir("right") end, "focus window to the right")
  key("Mod+Shift+h",     with(function(c) c:nudge(-step, 0) end), "move window left")
  key("Mod+Shift+j",     with(function(c) c:nudge(0, step) end), "move window down")
  key("Mod+Shift+k",     with(function(c) c:nudge(0, -step) end), "move window up")
  key("Mod+Shift+l",     with(function(c) c:nudge(step, 0) end), "move window right")
  key("Mod+Control+h",   with(function(c) c:resize_by(-step, 0) end), "narrower")
  key("Mod+Control+l",   with(function(c) c:resize_by(step, 0) end), "wider")
  key("Mod+Control+k",   with(function(c) c:resize_by(0, -step) end), "shorter")
  key("Mod+Control+j",   with(function(c) c:resize_by(0, step) end), "taller")
  key("Mod+space",       function() de.tectonic.center_on() end, "centre camera on window")
  key("Mod+s",           function() de.tectonic.settle() end, "settle plates")
  key("Mod+Shift+p",     with(function(c) c:toggle_pinned() end), "pin window to the screen")
  -- Districts replace workspaces: Mod+n jumps (or saves an unset one),
  -- Mod+Shift+n saves and names the current view, Mod+Control+n sends the window there.
  for i = 1, 9 do
    key("Mod+" .. i,         function() de.tectonic.jump_or_save(i) end, "go to district " .. i)
    key("Mod+Shift+" .. i,   function() de.tectonic.save_bookmark(i) end, "save view as district " .. i)
    key("Mod+Control+" .. i, function() de.tectonic.send_to_bookmark(i) end, "send window to district " .. i)
  end
else
  key("Mod+j",             function() de.focus("next") end, "focus next")
  key("Mod+k",             function() de.focus("prev") end, "focus previous")
  key("Mod+Shift+j",       function() de.swap("next") end, "swap with next")
  key("Mod+Shift+k",       function() de.swap("prev") end, "swap with previous")
  key("Mod+space",         function() de.zoom() end, "swap with master")
  key("Mod+h",             function() de.layout.inc_ratio(-0.05) end, "shrink master")
  key("Mod+l",             function() de.layout.inc_ratio(0.05) end, "grow master")
  key("Mod+i",             function() de.layout.inc_master(1) end, "more masters")
  key("Mod+d",             function() de.layout.inc_master(-1) end, "fewer masters")
  key("Mod+t",             function() de.layout.set("tile") end, "layout: tile")
  key("Mod+b",             function() de.layout.set("bstack") end, "layout: bottom stack")
  key("Mod+m",             function() de.layout.set("monocle") end, "layout: monocle")
  key("Mod+g",             function() de.layout.set("grid") end, "layout: grid")
  key("Mod+c",             function() de.layout.set("centered") end, "layout: centered master")
  key("Mod+s",             function() de.layout.set("dwindle") end, "layout: dwindle (Lua)")
  key("Mod+n",             function() de.layout.cycle(1) end, "next layout")
  key("Mod+grave",         function() de.workspace.previous() end, "previous workspace")
  key("Mod+Right",         function() de.workspace.next() end, "next workspace")
  key("Mod+Left",          function() de.workspace.prev() end, "previous workspace")
  key("Mod+comma",         function() de.monitor.focus(-1) end, "focus previous monitor")
  key("Mod+period",        function() de.monitor.focus(1) end, "focus next monitor")
  key("Mod+Shift+comma",   function() de.monitor.send_focused(-1) end, "send to previous monitor")
  key("Mod+Shift+period",  function() de.monitor.send_focused(1) end, "send to next monitor")
  for i = 1, 9 do
    key("Mod+" .. i,         function() de.workspace.view(i) end, "view workspace " .. i)
    key("Mod+Shift+" .. i,   function() de.workspace.move_focused(i) end, "move window to workspace " .. i)
    key("Mod+Control+" .. i, function() de.workspace.take_focused(i) end, "move window and follow")
  end
end

key("Mod+Shift+x",       function() de.lock() end, "lock the screen")
key("Mod+Shift+r",       function() de.restart() end, "reload config (restart in place)")
key("Mod+Shift+e",       function()
  de.choose("session", {
    ["reload"] = de.restart,
    ["settings"] = function() de.settings.open() end,
    ["switch mode (now " .. de.mode() .. ")"] = de.toggle_mode,
    ["quit mlcde"] = de.quit,
    ["lock"] = de.lock,
    ["suspend"] = de.suspend,             -- locks first
    ["reboot"] = "systemctl reboot",
    ["power off"] = "systemctl poweroff",
  })
end, "session menu")


-- Media keys (the sound ones go through de.audio, like the volume widget and settings)
local function audio(f) return function() if de.audio.available() then pcall(f) end end end
key("XF86AudioRaiseVolume",  audio(function() de.audio.change(5) end))
key("XF86AudioLowerVolume",  audio(function() de.audio.change(-5) end))
key("XF86AudioMute",         audio(de.audio.toggle_mute))
key("XF86AudioMicMute",      audio(function() de.audio.set_mute("source", nil, "toggle") end))
key("XF86MonBrightnessUp",   function() de.spawn("brightnessctl set +10%") end)
key("XF86MonBrightnessDown", function() de.spawn("brightnessctl set 10%-") end)

------------------------------------------------------------------------
-- Mouse: Mod+drag moves/resizes windows (classic: and floats them).
-- Tectonic: drag or scroll the empty desktop to pan; Mod+Shift+drag pans from anywhere.
de.button("Mod+1", "move")
de.button("Mod+3", "resize")
if tectonic then de.button("Mod+Shift+1", "pan") end
de.button("Mod+2", function(c) if c then c:toggle_floating() end end)
-- Mod+scroll zooms around the pointer, over windows and over the desktop.
for _, root in ipairs { false, true } do
  de.button("Mod+4", function() de.zoom.step(1) end, { root = root })
  de.button("Mod+5", function() de.zoom.step(-1) end, { root = root })
end

------------------------------------------------------------------------
-- Rules (match values are Lua patterns)
de.rule { match = { class = "Pavucontrol" }, floating = true, center = true }
de.rule { match = { class = "mpv" }, floating = true }
de.rule { match = { title = "Picture.in.[Pp]icture" }, floating = true }

------------------------------------------------------------------------
-- Autostart (not re-run on restart)
-- de.spawn_once("picom")
-- de.spawn_once("feh --bg-fill ~/wallpaper.jpg")
-- de.spawn_once("dunst")
