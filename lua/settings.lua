-- mlcde settings: sound, mouse & touchpad, monitors, keyboard, appearance
-- and power in one place, scriptable from init.lua and used by the
-- `mlcde settings` window.
--
-- Settings made there are machine-managed and live in
-- ~/.config/mlcde/settings.lua (your init.lua is never rewritten). mlcde
-- applies that file after init.lua at startup, and again when a monitor or
-- an input device is plugged in. Set `de.settings.enabled = false` in
-- init.lua to ignore it.

local de = de

------------------------------------------------------------------------
-- Helpers

--- Lua literal for a value (tables with sorted keys), readable back with load().
function de.util.serialize(v, indent)
  indent = indent or ""
  local t = type(v)
  if t == "string" then
    return string.format("%q", v)
  elseif t == "number" then
    if v == math.floor(v) and math.abs(v) < 2 ^ 53 then return string.format("%d", v) end
    return string.format("%.17g", v)
  elseif t == "boolean" or t == "nil" then
    return tostring(v)
  elseif t ~= "table" then
    return "nil"
  end
  local n = #v
  local keys = {}
  for k in pairs(v) do
    if not (math.type(k) == "integer" and k >= 1 and k <= n) then keys[#keys + 1] = k end
  end
  table.sort(keys, function(a, b)
    if type(a) == type(b) then return a < b end
    return type(a) == "number"
  end)
  if n == 0 and #keys == 0 then return "{}" end
  local inner = indent .. "  "
  local out = {}
  for i = 1, n do out[#out + 1] = inner .. de.util.serialize(v[i], inner) end
  for _, k in ipairs(keys) do
    local key = (type(k) == "string" and k:match("^[%a_][%w_]*$")) and k or ("[" .. de.util.serialize(k) .. "]")
    out[#out + 1] = inner .. key .. " = " .. de.util.serialize(v[k], inner)
  end
  return "{\n" .. table.concat(out, ",\n") .. "\n" .. indent .. "}"
end

--- Runs a shell command and waits; returns ok, output.
function de.util.run(cmd)
  local f = io.popen("LC_ALL=C " .. cmd .. " 2>&1")
  if not f then return false, "cannot run " .. cmd end
  local out = f:read("a") or ""
  local ok = f:close()
  return ok == true, de.util.trim(out)
end

local q = function(s) return de.util.shell_quote(s) end

function de.util.have(cmd)
  return de.util.read("command -v " .. q(cmd)) ~= ""
end

------------------------------------------------------------------------
-- Sound (PulseAudio or PipeWire through pactl)

de.audio = {}

function de.audio.available() return de.util.have("pactl") end

-- Parses `pactl list sinks|sources|sink-inputs` into a list of tables.
local function pactl_list(what)
  local ok, out = de.util.run("pactl list " .. what)
  if not ok then return {} end
  local list, cur = {}, nil
  for line in (out .. "\n"):gmatch("([^\n]*)\n") do
    local id = line:match("^%S.* #(%d+)$")
    if id then
      cur = { id = tonumber(id), props = {} }
      list[#list + 1] = cur
    elseif cur then
      local pk, pv = line:match('^\t\t([%w%._%-]+) = "(.*)"$')
      if pk then
        cur.props[pk] = pv
      else
        local k, v = line:match("^\t([%a][%w ]*): (.*)$")
        if k then cur[k] = v end
      end
    end
  end
  local items = {}
  for _, e in ipairs(list) do
    local vol = e.Volume and tonumber(e.Volume:match("(%d+)%%"))
    local item = {
      id = e.id,
      name = e.Name,
      desc = e.Description or e.props["application.name"] or e.props["media.name"] or e.Name,
      volume = vol or 0,
      muted = e.Mute == "yes",
      sink = tonumber(e.Sink or ""),
    }
    if e.props["application.name"] then
      item.desc = e.props["application.name"] .. (e.props["media.name"] and (" — " .. e.props["media.name"]) or "")
    end
    -- skip monitors of outputs in the input list
    if not (what == "sources" and e.props["device.class"] == "monitor") and not (e.Name and e.Name:match("%.monitor$")) then
      items[#items + 1] = item
    end
  end
  return items
end

local KIND = {
  sink = { list = "sinks", cmd = "sink", default = "@DEFAULT_SINK@" },
  source = { list = "sources", cmd = "source", default = "@DEFAULT_SOURCE@" },
  app = { list = "sink-inputs", cmd = "sink-input" },
}

function de.audio.sinks() return pactl_list("sinks") end
function de.audio.sources() return pactl_list("sources") end
function de.audio.apps() return pactl_list("sink-inputs") end

--- Name of the default "sink" or "source".
function de.audio.default(kind)
  local _, out = de.util.run("pactl get-default-" .. (kind or "sink"))
  return out
end

function de.audio.set_default(kind, name)
  local ok, out = de.util.run("pactl set-default-" .. KIND[kind].cmd .. " " .. q(name))
  if not ok then error("audio: " .. out, 0) end
end

--- Sets the volume in percent of a "sink", "source" or "app" (target: name or id; default device if nil).
function de.audio.set_volume(kind, target, pct)
  local k = KIND[kind] or error("audio: kind is sink|source|app", 0)
  pct = math.max(0, math.min(150, math.floor(pct + 0.5)))
  local ok, out = de.util.run(string.format("pactl set-%s-volume %s %d%%", k.cmd, q(target or k.default), pct))
  if not ok then error("audio: " .. out, 0) end
  if de.bar and kind ~= "app" then pcall(de.bar.update, "volume") end
end

--- Mutes (true/false/"toggle") a "sink", "source" or "app".
function de.audio.set_mute(kind, target, on)
  local k = KIND[kind] or error("audio: kind is sink|source|app", 0)
  local v = on == "toggle" and "toggle" or (on and "1" or "0")
  local ok, out = de.util.run(string.format("pactl set-%s-mute %s %s", k.cmd, q(target or k.default), v))
  if not ok then error("audio: " .. out, 0) end
  if de.bar and kind ~= "app" then pcall(de.bar.update, "volume") end
end

--- Volume (percent) and mute state of the default output.
function de.audio.volume()
  local _, v = de.util.run("pactl get-sink-volume @DEFAULT_SINK@")
  local _, m = de.util.run("pactl get-sink-mute @DEFAULT_SINK@")
  return tonumber(v:match("(%d+)%%")), m:match("yes") ~= nil
end

function de.audio.change(delta)
  local v = de.audio.volume()
  if v then de.audio.set_volume("sink", nil, v + delta) end
end

function de.audio.toggle_mute() de.audio.set_mute("sink", nil, "toggle") end

------------------------------------------------------------------------
-- Keyboard (setxkbmap, xset)

de.keyboard = {}

function de.keyboard.get()
  local x = de.util.read("setxkbmap -query")
  local r = de.util.read("LC_ALL=C xset q")
  return {
    layouts = x:match("layout:%s*(%S+)") or "unknown",
    variants = x:match("variant:%s*(%S+)") or "",
    options = x:match("options:%s*(%S+)") or "",
    repeat_delay = tonumber(r:match("repeat delay:%s*(%d+)")),
    repeat_rate = tonumber(r:match("repeat rate:%s*(%d+)")),
  }
end

--- de.keyboard.set{ layouts = "us,ru", variants = ",", options = "grp:alt_shift_toggle,caps:escape",
---                  repeat_delay = 300, repeat_rate = 40 }   (missing fields keep their value)
function de.keyboard.set(t)
  if t.layouts or t.variants or t.options then
    local cur = de.keyboard.get()
    local layouts = t.layouts or cur.layouts
    local variants = t.variants or (t.layouts and "" or cur.variants)
    local options = t.options or cur.options
    local cmd = "setxkbmap -layout " .. q(layouts) .. " -variant " .. q(variants) .. " -option ''"
    if options ~= "" then cmd = cmd .. " -option " .. q(options) end
    local ok, out = de.util.run(cmd)
    if not ok then error("keyboard: " .. (out ~= "" and out or "setxkbmap failed"), 0) end
  end
  if t.repeat_delay or t.repeat_rate then
    local cur = de.keyboard.get()
    local d = math.floor(t.repeat_delay or cur.repeat_delay or 600)
    local r = math.floor(t.repeat_rate or cur.repeat_rate or 25)
    local ok, out = de.util.run(string.format("xset r rate %d %d", d, r))
    if not ok then error("keyboard: " .. out, 0) end
  end
end

------------------------------------------------------------------------
-- Power & screen (xset; locking on idle is done by mlcde itself)

de.power = {}

function de.power.get()
  local x = de.util.read("LC_ALL=C xset q")
  local dpms_on = x:match("DPMS is Enabled") ~= nil
  return {
    blank = tonumber(x:match("timeout:%s*(%d+)")) or 0,
    off = dpms_on and (tonumber(x:match("Off:%s*(%d+)")) or 0) or 0,
  }
end

local lock = { timer = nil, done = false, cmd = nil }

-- Screen lockers, best first. Each is started by de.lock() and must lock
-- right away (no daemon needed).
local LOCKERS = {
  { "xsecurelock", "xsecurelock" },
  { "i3lock", "i3lock -n -c 1e1e2e" },
  { "slock", "slock" },
  { "xlock", "xlock -mode blank" },
  -- these only talk to a daemon, which must be running
  { "light-locker-command", "light-locker-command -l", daemon = "light-locker" },
  { "xscreensaver-command", "xscreensaver-command -lock", daemon = "xscreensaver" },
}

--- The command de.lock() runs: idle.locker from de.config, the power
--- settings' lock command, or the first installed locker (nil if none).
function de.power.locker()
  if lock.cmd and lock.cmd ~= "" then return lock.cmd end
  local cfg = de.get_config().idle.locker
  if cfg then return cfg end
  for _, l in ipairs(LOCKERS) do
    if de.util.have(l[1]) and (not l.daemon or de.util.read("pgrep -x " .. l.daemon) ~= "") then return l[2] end
  end
end

--- Locks the screen now. Without a locker this asks logind, which only
--- does something if a listener such as xss-lock runs: you get a warning.
function de.lock()
  local cmd = de.power.locker()
  de.emit("idle", "lock")
  if cmd then
    de.spawn(cmd)
    return true
  end
  de.spawn("loginctl lock-session")
  de.notify("no screen locker installed (i3lock, slock, xsecurelock...): asked logind, which locks only if xss-lock or similar is running")
  return false
end

--- Locks, then suspends once the locker has had a moment to grab the screen.
function de.suspend()
  de.lock()
  de.after(0.7, function() de.spawn("systemctl suspend") end)
end

--- de.power.set{ blank = secs, off = secs, lock = secs, lock_cmd = "..." }  (0 = never)
--- lock_cmd = "" (or unset) uses de.power.locker().
function de.power.set(t)
  if t.blank then
    local cmd = t.blank > 0 and string.format("xset s blank s %d %d", t.blank, t.blank) or "xset s off"
    local ok, out = de.util.run(cmd)
    if not ok then error("power: " .. out, 0) end
  end
  if t.off then
    local cmd = t.off > 0 and string.format("xset +dpms dpms 0 0 %d", t.off) or "xset -dpms"
    local ok, out = de.util.run(cmd)
    if not ok then error("power: " .. out, 0) end
  end
  if t.lock_cmd ~= nil then lock.cmd = t.lock_cmd end
  if t.lock ~= nil then
    if lock.timer then de.cancel(lock.timer); lock.timer = nil end
    local secs = t.lock
    if secs and secs > 0 then
      -- Idle time from the X Screen Saver extension. The "idle" event gets
      -- "idle" when the lock delay passes and "active" when input resumes.
      lock.timer = de.every(5, function()
        local idle = de.util.idle_ms()
        if not idle then return end
        if idle >= secs * 1000 then
          if not lock.done then
            lock.done = true
            de.emit("idle", "idle")
            -- Only a real locker: logind's lock-session would lock the host
            -- session when mlcde runs nested (Xephyr), and it's useless otherwise.
            if de.power.locker() then de.lock() end
          end
        elseif lock.done then
          lock.done = false
          de.emit("idle", "active")
        end
      end)
    end
  end
end

--- Applies de.config{ idle = {...} } (called by mlcde after de.config).
--- Values saved by the settings app (settings.lua) take precedence.
function de.power._apply_idle()
  local i = de.get_config().idle
  local saved = (de.settings and de.settings.data and de.settings.data.power) or {}
  local t = {}
  if saved.lock == nil then t.lock = i.lock_after end
  if saved.off == nil then t.off = i.dpms_after end
  local ok, err = pcall(de.power.set, t)
  if not ok then de.notify(tostring(err)) end
end

------------------------------------------------------------------------
-- The settings store

local S = {
  enabled = true,
  path = (os.getenv("XDG_CONFIG_HOME") or (os.getenv("HOME") or "") .. "/.config") .. "/mlcde/settings.lua",
  data = { outputs = {}, input = {}, keyboard = {}, audio = {}, appearance = {}, power = {} },
}
de.settings = S

local SECTIONS = { "outputs", "input", "keyboard", "audio", "appearance", "power" }

local function report(what, err)
  err = tostring(err)
  de.log("settings: " .. what .. ": " .. err)
  de.notify("settings: " .. what .. ": " .. (err:match("^[^\n]*") or err))
end

local function fill(d)
  for _, s in ipairs(SECTIONS) do
    if type(d[s]) ~= "table" then d[s] = {} end
  end
  return d
end

function S.load()
  S.data = {}
  local f = io.open(S.path, "r")
  if f then
    local src = f:read("a")
    f:close()
    local chunk, err = load(src, "@" .. S.path, "t", {})
    local ok, t = false, err
    if chunk then ok, t = pcall(chunk) end
    if ok and type(t) == "table" then
      S.data = t
    else
      report("load", t)
    end
  end
  return fill(S.data)
end

function S.save()
  local dir = S.path:match("^(.*)/[^/]*$")
  if dir then os.execute("mkdir -p " .. q(dir)) end
  local tmp = S.path .. ".tmp"
  local f, err = io.open(tmp, "w")
  if not f then return report("save", err) end
  f:write("-- Written by mlcde settings. Edit with care: it is rewritten on every change.\n")
  f:write("-- Your own config belongs in init.lua (applied before this file).\n")
  f:write("return " .. de.util.serialize(S.data) .. "\n")
  f:close()
  local ok, e = os.rename(tmp, S.path)
  if not ok then report("save", e) end
end

local function merge(dst, src, deep)
  for k, v in pairs(src) do
    if deep and type(v) == "table" and type(dst[k]) == "table" and #v == 0 and next(v) ~= nil then
      merge(dst[k], v, deep)
    else
      dst[k] = v
    end
  end
  return dst
end

--- Monitor layouts are stored per set of connected monitors ("DP-1+eDP-1").
function S.profile(list)
  local names = {}
  for _, o in ipairs(list or de.output.list()) do
    if o.connected then names[#names + 1] = o.name end
  end
  table.sort(names)
  return table.concat(names, "+")
end

--- The current monitor layout in the form de.output.apply takes.
function S.current_layout(list)
  local out = {}
  for _, o in ipairs(list or de.output.list()) do
    if o.connected or o.enabled then
      if o.enabled then
        out[#out + 1] = { name = o.name, enabled = true, w = o.w, h = o.h, rate = o.rate, x = o.x, y = o.y,
                          rotation = o.rotation, primary = o.primary }
      else
        out[#out + 1] = { name = o.name, enabled = false }
      end
    end
  end
  return out
end

local apply = {}

function apply.outputs()
  local list = de.output.list()
  local layout = S.data.outputs[S.profile(list)]
  local want = {}
  if layout then
    -- only outputs that exist now
    local have = {}
    for _, o in ipairs(list) do have[o.name] = o.connected or o.enabled end
    for _, w in ipairs(layout) do if have[w.name] then want[#want + 1] = w end end
  else
    -- No saved layout for these monitors: at least don't leave an unplugged
    -- monitor on (windows would sit where nobody can see them), and don't
    -- leave every connected one off.
    local any_on = false
    for _, o in ipairs(list) do
      if o.enabled and not o.connected then
        want[#want + 1] = { name = o.name, enabled = false }
      elseif o.enabled then
        any_on = true
      end
    end
    if not any_on then
      for _, o in ipairs(list) do
        if o.connected then want[#want + 1] = { name = o.name, enabled = true }; break end
      end
    end
  end
  if #want > 0 then de.output.apply(want) end
end

function apply.input(only)
  for _, d in ipairs(de.input.list()) do
    local s = S.data.input[d.name]
    if s and d.type ~= "keyboard" and (not only or only == d.name) then
      local t = { device = d.id }
      local any = false
      for k, v in pairs(s) do
        if d.settings[k] ~= nil then t[k] = v; any = true end
      end
      if any then
        local ok, err = pcall(de.input.set, t)
        if not ok then report("input " .. d.name, err) end
      end
    end
  end
end

function apply.keyboard()
  if next(S.data.keyboard) then de.keyboard.set(S.data.keyboard) end
end

function apply.audio()
  local a = S.data.audio
  if not de.audio.available() then return end
  for _, kind in ipairs { "sink", "source" } do
    if a[kind] and a[kind] ~= de.audio.default(kind) then
      for _, d in ipairs(kind == "sink" and de.audio.sinks() or de.audio.sources()) do
        if d.name == a[kind] then de.audio.set_default(kind, d.name) end
      end
    end
  end
end

function apply.appearance()
  if next(S.data.appearance) then de.config(S.data.appearance) end
end

function apply.power()
  if next(S.data.power) then de.power.set(S.data.power) end
end

--- Applies one section (or all of them) from the stored settings.
function S.apply(section, ...)
  for _, s in ipairs(section and { section } or SECTIONS) do
    local ok, err = pcall(apply[s], ...)
    if not ok then report(s, err) end
  end
end

--- Changes settings, applies them right away and saves them.
---   de.settings.set("input", "Logitech USB Optical Mouse", { speed = 0.3, natural_scroll = true })
---   de.settings.set("keyboard", nil, { layouts = "us,ru", options = "grp:alt_shift_toggle" })
---   de.settings.set("appearance", nil, { font_size = 15, colors = { accent_bg = "#f5a97f" } })
---   de.settings.set("audio", nil, { sink = "alsa_output..." })
---   de.settings.set("power", nil, { blank = 600, off = 900, lock = 900 })
--- Monitors go through de.settings.try_outputs / confirm_outputs.
function S.set(section, key, value)
  local d = S.data
  if section == "input" then
    local t = { device = key }
    for k, v in pairs(value) do t[k] = v end
    de.input.set(t)
    d.input[key] = merge(d.input[key] or {}, value)
  elseif section == "keyboard" then
    de.keyboard.set(value)
    merge(d.keyboard, value)
  elseif section == "audio" then
    for kind, name in pairs(value) do de.audio.set_default(kind, name) end
    merge(d.audio, value)
  elseif section == "appearance" then
    de.config(value)
    merge(d.appearance, value, true)
  elseif section == "power" then
    local p = merge(merge({}, d.power), value)
    de.power.set(p)
    d.power = p
  else
    error("settings.set: unknown section '" .. tostring(section) .. "'", 0)
  end
  S.save()
  return true
end

--- Forgets stored settings of a section (or one key in it); they stay applied until restart.
function S.reset(section, key)
  if key then S.data[section][key] = nil else S.data[section] = {} end
  S.save()
end

-- Monitors: try a layout, then keep it or go back (automatically after `secs`).
local pending
function S.try_outputs(layout, secs)
  local prev = S.current_layout()
  if pending then S.revert_outputs() ; prev = S.current_layout() end
  de.output.apply(layout)
  pending = { prev = prev }
  pending.timer = de.after(secs or 15, function()
    if pending then S.revert_outputs(); de.notify("monitor settings reverted") end
  end)
  return true
end

function S.confirm_outputs()
  if not pending then return false end
  de.cancel(pending.timer)
  pending = nil
  local list = de.output.list()
  S.data.outputs[S.profile(list)] = S.current_layout(list)
  S.save()
  return true
end

function S.revert_outputs()
  if not pending then return false end
  de.cancel(pending.timer)
  local prev = pending.prev
  pending = nil
  de.output.apply(prev)
  return true
end

function S.pending_outputs() return pending ~= nil end

--- Everything the settings window shows, for one section or all.
function S.state(section)
  local s = { path = S.path }
  local want = function(x) return not section or section == x end
  if want("outputs") then
    s.outputs = de.output.list()
    s.profile = S.profile(s.outputs)
    s.saved_layout = S.data.outputs[s.profile] ~= nil
    s.pending = pending ~= nil
  end
  if want("input") then s.input = de.input.list() end
  if want("keyboard") then s.keyboard = de.keyboard.get() end
  if want("audio") then
    local a = { available = de.audio.available() }
    if a.available then
      a.sinks, a.sources, a.apps = de.audio.sinks(), de.audio.sources(), de.audio.apps()
      a.sink, a.source = de.audio.default("sink"), de.audio.default("source")
    end
    s.audio = a
  end
  if want("appearance") then s.config = de.get_config() end
  if want("power") then
    s.power = de.power.get()
    s.power.lock = S.data.power.lock or 0
    s.power.lock_cmd = S.data.power.lock_cmd or ""
  end
  return s
end

--- Opens the settings window (or focuses it), optionally on a panel:
--- "sound", "mouse", "monitors", "keyboard", "appearance", "power".
function S.open(panel)
  for _, c in ipairs(de.clients()) do
    if c.class == "Mlcde-settings" then
      if panel then S._pending_panel = panel end
      c:focus()
      return
    end
  end
  local exe = de.util.exe() or "mlcde"
  de.spawn(q(exe) .. " settings" .. (panel and (" " .. q(panel)) or ""))
end

--- Takes the panel requested by S.open while the window was already open.
function S.take_panel()
  local p = S._pending_panel
  S._pending_panel = nil
  return p
end

-- Called by mlcde after init.lua ran.
function S._startup()
  if S.enabled == false then return end
  S.load()
  if de.is_restart then
    -- the X server and the sound server keep the rest across a restart
    S.apply("appearance")
    S.apply("outputs")
    if S.data.power.lock then pcall(de.power.set, { lock = S.data.power.lock, lock_cmd = S.data.power.lock_cmd }) end
  else
    S.apply()
  end
end

-- Hotplug: a monitor or a device showed up.
local debounce = {}
local function later(key, secs, fn)
  if debounce[key] then de.cancel(debounce[key]) end
  debounce[key] = de.after(secs, function() debounce[key] = nil; fn() end)
end

de.on("output", function()
  if S.enabled ~= false then later("outputs", 0.6, function() S.apply("outputs") end) end
end)

de.on("input_device", function(name, _, kind)
  if S.enabled == false then return end
  if kind == "keyboard" then
    -- a new keyboard comes up with the server's default layout
    later("keyboard", 0.5, function() S.apply("keyboard") end)
  else
    later("input:" .. name, 0.3, function() S.apply("input", name) end)
  end
end)

------------------------------------------------------------------------
-- Bar widget and quick settings

--- Volume widget: scroll changes it, left click mutes, right click opens sound settings.
function de.widgets.volume(interval)
  local function parse(out)
    local v = tonumber(out:match("(%d+)%%"))
    if not v then return "" end
    if out:match("Mute: yes") then return { icon = "muted", text = "muted", fg = de.get_config().colors.dim_fg } end
    return { icon = "volume", text = string.format("%d%%", v) }
  end
  -- pactl can hang when the sound server is stuck: read it in the background.
  local w = de.widgets.async("volume",
    "LC_ALL=C pactl get-sink-volume @DEFAULT_SINK@ 2>/dev/null; LC_ALL=C pactl get-sink-mute @DEFAULT_SINK@ 2>/dev/null",
    interval or 5, parse)
  local update = w.update
  w.update = function()
    if not de.audio.available() then return "" end
    return update()
  end
  w.on_click = function(button)
    if button == 1 then de.audio.toggle_mute()
    elseif button == 4 then de.audio.change(5)
    elseif button == 5 then de.audio.change(-5)
    elseif button == 3 then de.settings.open("sound")
    elseif button == 2 then de.quick_settings() end
    de.bar.update("volume")
  end
  return w
end

--- A small menu with the common toggles and a way into the full settings.
function de.quick_settings()
  local items, actions = {}, {}
  local function add(label, fn) items[#items + 1] = label; actions[#items] = fn end
  if de.audio.available() then
    local v, muted = de.audio.volume()
    add(string.format("volume %d%% (+5)", v or 0), function() de.audio.change(5) end)
    add("volume -5", function() de.audio.change(-5) end)
    add(muted and "unmute" or "mute", de.audio.toggle_mute)
    local cur = de.audio.default("sink")
    for _, s in ipairs(de.audio.sinks()) do
      if s.name ~= cur then
        add("output: " .. s.desc, function() de.settings.set("audio", nil, { sink = s.name }) end)
      end
    end
  end
  add("settings…", function() de.settings.open() end)
  for _, p in ipairs { "sound", "mouse", "monitors", "keyboard", "appearance", "power" } do
    add("settings: " .. p, function() de.settings.open(p) end)
  end
  de.menu { prompt = "quick", items = items, on_select = function(_, i) if i then actions[i]() end end }
end
