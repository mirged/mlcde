-- mlcde prelude: Lua-side conveniences built on the core `de` API.
-- Loaded before your init.lua. Everything here can be overridden.

local de = de

------------------------------------------------------------------------
-- Small utilities

function de.util.trim(s)
  return (s:gsub("^%s+", ""):gsub("%s+$", ""))
end

--- Runs a shell command and returns its trimmed stdout. This blocks the
--- whole WM while the command runs: in widgets and hooks, use
--- de.spawn_read(cmd, function(stdout, status) ... end) instead.
function de.util.read(cmd)
  local f = io.popen(cmd .. " 2>/dev/null")
  if not f then return "" end
  local out = f:read("a") or ""
  f:close()
  return de.util.trim(out)
end

function de.util.read_file(path)
  local f = io.open(path, "r")
  if not f then return nil end
  local s = f:read("a")
  f:close()
  return s
end

function de.util.shell_quote(s)
  return "'" .. tostring(s):gsub("'", "'\\''") .. "'"
end

function de.every(seconds, fn)
  return de.timer(seconds, fn, true)
end

function de.after(seconds, fn)
  return de.timer(seconds, fn, false)
end

--- Spawns only on a fresh start, not after de.restart().
function de.spawn_once(cmd)
  if not de.is_restart then de.spawn(cmd) end
end

------------------------------------------------------------------------
-- Workspaces

function de.workspace.next(wrap)
  local n, cur = de.workspace.count(), de.workspace.current()
  local nxt = cur + 1
  if nxt > n then
    if wrap == false then return end
    nxt = 1
  end
  de.workspace.view(nxt)
end

function de.workspace.prev()
  local n, cur = de.workspace.count(), de.workspace.current()
  de.workspace.view((cur - 2) % n + 1)
end

--- Moves the focused window to workspace `n` and follows it.
function de.workspace.take_focused(n)
  local c = de.focused()
  if not c then return end
  c:move_to(n)
  de.workspace.view(n)
  c:focus()
end

------------------------------------------------------------------------
-- Rules: de.rule{ match = { class = "mpv" }, floating = true, workspace = 3 }
-- Match values are Lua patterns, anchored to the whole string.

local rules = {}

function de.rule(r)
  assert(type(r) == "table", "de.rule expects a table")
  r.match = r.match or {}
  table.insert(rules, r)
end

local function matches(c, m)
  for k, pat in pairs(m) do
    local v = c[k]
    if type(pat) == "string" then
      if type(v) ~= "string" or not v:match("^" .. pat .. "$") then return false end
    elseif type(pat) == "function" then
      if not pat(v, c) then return false end
    elseif v ~= pat then
      return false
    end
  end
  return true
end

de.on("manage", function(c)
  for _, r in ipairs(rules) do
    if matches(c, r.match) then
      if r.floating ~= nil then c:set_floating(r.floating) end
      if r.geometry then c:set_geometry(r.geometry) end
      if r.center then c:center() end
      if r.fullscreen ~= nil then c:set_fullscreen(r.fullscreen) end
      if r.workspace then
        c:move_to(r.workspace)
        if r.follow then de.workspace.view(r.workspace) end
      end
      if r.callback then r.callback(c) end
      if r.stop then break end
    end
  end
end)

------------------------------------------------------------------------
-- Extra layouts written in Lua (examples of de.layout.register)

-- Fibonacci "dwindle": each window takes half of the remaining space.
de.layout.register("dwindle", "[\\]", function(ctx)
  local rects = {}
  local x, y, w, h = ctx.x, ctx.y, ctx.w, ctx.h
  for i = 1, ctx.n do
    if i == ctx.n then
      rects[i] = { x = x, y = y, w = w, h = h }
    elseif i % 2 == 1 then
      local ww = (i == 1) and math.floor(w * ctx.master_ratio) or math.floor(w / 2)
      rects[i] = { x = x, y = y, w = ww, h = h }
      x, w = x + ww, w - ww
    else
      local hh = math.floor(h / 2)
      rects[i] = { x = x, y = y, w = w, h = hh }
      y, h = y + hh, h - hh
    end
  end
  return rects
end)

-- Columns: every window side by side.
de.layout.register("columns", "|||", function(ctx)
  local rects = {}
  for i = 1, ctx.n do
    local x0 = ctx.x + math.floor(ctx.w * (i - 1) / ctx.n)
    local x1 = ctx.x + math.floor(ctx.w * i / ctx.n)
    rects[i] = { x = x0, y = ctx.y, w = x1 - x0, h = ctx.h }
  end
  return rects
end)

------------------------------------------------------------------------
-- Menus

--- Application launcher: installed applications (.desktop files) by name,
--- then the other commands on $PATH; the most used come first. Typing a
--- command that isn't listed and pressing Shift+Return runs it as is.
--- opts: prompt, terminal (for Terminal=true apps; default $TERMINAL or xterm),
--- commands (false: applications only).
function de.launcher(opts)
  opts = opts or {}
  local usage = de.util.usage()
  local entries, taken = {}, {}
  local names = {}
  for _, a in ipairs(de.util.apps()) do
    names[a.name] = (names[a.name] or 0) + 1
  end
  for _, a in ipairs(de.util.apps()) do
    local label = a.name
    -- two apps with the same name: tell them apart
    if names[a.name] > 1 then label = a.name .. "  (" .. a.id:gsub("%.desktop$", "") .. ")" end
    table.insert(entries, { label = label, app = a, key = "app:" .. a.id })
    taken[(a.exec:match("^(%S+)") or ""):match("([^/]+)$") or ""] = true
  end
  if opts.commands ~= false then
    for _, e in ipairs(de.util.executables()) do
      if not taken[e] then table.insert(entries, { label = e, cmd = e, key = "cmd:" .. e }) end
    end
  end
  -- stable sort: most used first, apps before commands otherwise
  for i, e in ipairs(entries) do e.i = i end
  table.sort(entries, function(a, b)
    local ua, ub = usage[a.key] or 0, usage[b.key] or 0
    if ua ~= ub then return ua > ub end
    return a.i < b.i
  end)
  local items = {}
  for i, e in ipairs(entries) do items[i] = e.label end
  local terminal = opts.terminal or os.getenv("TERMINAL") or "xterm"
  de.menu {
    prompt = opts.prompt or "run",
    items = items,
    allow_custom = true,
    on_select = function(text, i)
      local e = i and entries[i]
      if not e then
        de.util.count_use("cmd:" .. text)
        return de.spawn(text)
      end
      de.util.count_use(e.key)
      if e.app and e.app.terminal then
        local base = (terminal:match("([^/]+)$") or terminal)
        local flag = "-e"
        if base:find("gnome", 1, true) then flag = "--"
        elseif base:find("xfce4", 1, true) or base:find("mate", 1, true) then flag = "-x" end
        de.spawn(terminal .. " " .. flag .. " " .. e.app.exec)
      else
        de.spawn(e.app and e.app.exec or e.cmd)
      end
    end,
  }
end

--- Recent notifications, newest first; choosing one shows it in the bar.
function de.notifications.menu()
  local items, list = {}, de.notifications.history()
  for i, n in ipairs(list) do
    local body = n.body:gsub("%s+", " ")
    items[i] = os.date("%H:%M", n.time) .. "  " .. (n.app ~= "" and n.app .. ": " or "") .. n.summary
      .. (body ~= "" and "  — " .. body or "")
  end
  if #items == 0 then return de.notify("no notifications yet") end
  de.menu {
    prompt = "notifications",
    items = items,
    on_select = function(_, i)
      local n = i and list[i]
      if n then de.notify(n.summary .. (n.body ~= "" and ": " .. n.body or "")) end
    end,
  }
end

local function center(g) return g.x + g.w / 2, g.y + g.h / 2 end

local ARROWS = { "→", "↘", "↓", "↙", "←", "↖", "↑", "↗" }
--- Compass arrow pointing along (dx, dy); screen axes, +y is down.
function de.util.arrow(dx, dy)
  if dx == 0 and dy == 0 then return "·" end
  local i = math.floor(math.atan(dy, dx) / (math.pi / 4) + 0.5) % 8
  return ARROWS[i + 1]
end

--- Window switcher. In tectonic mode it is a compass: nearest windows
--- first, each tagged with its direction and distance from the view centre.
function de.window_switcher()
  local clients, items = {}, {}
  for _, c in ipairs(de.clients()) do table.insert(clients, c) end
  if de.mode() == "tectonic" then
    local vx, vy = center(de.camera.viewport())
    local tag = {}
    for _, c in ipairs(clients) do
      local g = c.world_geometry
      if c.pinned or not g then
        tag[c.id] = { -1, "pin" }
      elseif c.on_screen then
        tag[c.id] = { 0, "· here" }
      else
        local x, y = center(g)
        local d = math.sqrt((x - vx) ^ 2 + (y - vy) ^ 2)
        tag[c.id] = { d, string.format("%s %dpx", de.util.arrow(x - vx, y - vy), math.floor(d + 0.5)) }
      end
    end
    table.sort(clients, function(a, b)
      local ta, tb = tag[a.id][1], tag[b.id][1]
      if ta ~= tb then return ta < tb end
      return a.id < b.id
    end)
    for i, c in ipairs(clients) do
      items[i] = string.format("[%s] %s — %s", tag[c.id][2], c.class, c.title)
    end
  else
    for i, c in ipairs(clients) do
      items[i] = string.format("[%s] %s — %s", de.workspace.name(c.workspace), c.class, c.title)
    end
  end
  de.menu {
    prompt = "window",
    items = items,
    on_select = function(_, i) if i then clients[i]:focus() end end,
  }
end

------------------------------------------------------------------------
-- Tectonic mode: spatial navigation built on de.camera / de.bookmark

--- Focuses the nearest window in a direction ("left", "right", "up", "down"),
--- gliding the camera to it if needed.
function de.tectonic.focus_dir(dir)
  local f = de.focused()
  local fx, fy
  if f and f.world_geometry and not f.pinned then
    fx, fy = center(f.world_geometry)
  else
    fx, fy = center(de.camera.viewport())
  end
  local best, best_score
  for _, c in ipairs(de.clients()) do
    local g = c.world_geometry
    if g and c ~= f and not c.pinned then
      local dx, dy = center(g)
      dx, dy = dx - fx, dy - fy
      local along, across
      if dir == "left" then along, across = -dx, dy
      elseif dir == "right" then along, across = dx, dy
      elseif dir == "up" then along, across = -dy, dx
      else along, across = dy, dx end
      if along > 0 then
        local score = along + 2 * math.abs(across)
        if not best_score or score < best_score then best, best_score = c, score end
      end
    end
  end
  if best then best:focus() end
end

--- Centres the camera on a window (default: the focused one).
function de.tectonic.center_on(c)
  c = c or de.focused()
  local g = c and c.world_geometry
  if not g or c.pinned then return end
  local cx, cy = de.camera.get()
  local vp = de.camera.viewport()
  local x, y = center(g)
  local vx, vy = center(vp)
  de.camera.set(cx + x - vx, cy + y - vy)
end

--- Mod+n: jump to district n; if it doesn't exist yet, the current view becomes district n.
function de.tectonic.jump_or_save(n)
  if not de.bookmark.jump(n) then
    de.bookmark.save(n)
    de.notify("this view is now district " .. n .. " (Mod+Shift+" .. n .. " renames it)")
  end
end

--- Saves the current view as district n and asks for a name (Escape keeps the old one).
function de.tectonic.save_bookmark(n)
  local old = de.bookmark.get(n)
  de.bookmark.save(n)
  de.menu {
    prompt = "name district " .. n,
    items = old and old.name ~= "" and { old.name } or {},
    allow_custom = true,
    on_select = function(name) if name and name ~= "" then de.bookmark.save(n, name) end end,
  }
end

--- Moves the focused window into district n (centred in its view) and follows it there.
function de.tectonic.send_to_bookmark(n)
  local c, b = de.focused(), de.bookmark.get(n)
  if not b then return de.notify("district " .. n .. " is not set") end
  local g = c and c.world_geometry
  if not g or c.pinned then return end
  local cx, cy = de.camera.get()
  local vp = de.camera.viewport()
  c:set_world_geometry {
    x = b.x + (vp.x - cx) + (vp.w - g.w) // 2,
    y = b.y + (vp.y - cy) + (vp.h - g.h) // 2,
  }
  de.bookmark.jump(n)
  c:focus()
end

--- Switches between classic and tectonic mode, then restarts in place so
--- the key bindings follow. Workspaces become districts and vice versa.
function de.toggle_mode()
  local new = de.mode() == "tectonic" and "classic" or "tectonic"
  de.config { mode = new }
  de.restart()
end

function de.keys_help()
  local list, items = de.keys(), {}
  for i, k in ipairs(list) do
    items[i] = k.key .. (k.desc ~= "" and ("  " .. k.desc) or "")
  end
  de.menu {
    prompt = "keys",
    items = items,
    on_select = function(_, i) if i then list[i].fn() end end,
  }
end

--- Generic chooser: de.choose("power", { Lock = fn, Logout = fn, ... })
function de.choose(prompt, actions)
  local names = {}
  for name in pairs(actions) do table.insert(names, name) end
  table.sort(names)
  de.menu {
    prompt = prompt,
    items = names,
    on_select = function(name)
      local a = actions[name]
      if type(a) == "function" then a() elseif type(a) == "string" then de.spawn(a) end
    end,
  }
end

------------------------------------------------------------------------
-- Widget helpers: return tables you pass to de.bar.widget

de.widgets = {}

function de.widgets.clock(fmt, interval)
  return {
    name = "clock",
    interval = interval or 1,
    update = function() return { icon = "clock", text = os.date(fmt or "%a %d %b  %H:%M") } end,
  }
end

local last_cpu
function de.widgets.cpu(interval)
  return {
    name = "cpu",
    interval = interval or 2,
    update = function()
      local s = de.util.read_file("/proc/stat")
      if not s then return "" end
      local vals = {}
      for v in s:match("^cpu%s+([^\n]+)"):gmatch("%d+") do vals[#vals + 1] = tonumber(v) end
      local idle = vals[4] + (vals[5] or 0)
      local total = 0
      for _, v in ipairs(vals) do total = total + v end
      local pct = 0
      if last_cpu then
        local dt, di = total - last_cpu[1], idle - last_cpu[2]
        if dt > 0 then pct = math.floor(100 * (dt - di) / dt + 0.5) end
      end
      last_cpu = { total, idle }
      return { icon = "cpu", text = string.format("%d%%", pct) }
    end,
  }
end

function de.widgets.mem(interval)
  return {
    name = "mem",
    interval = interval or 5,
    update = function()
      local s = de.util.read_file("/proc/meminfo")
      if not s then return "" end
      local total = tonumber(s:match("MemTotal:%s+(%d+)"))
      local avail = tonumber(s:match("MemAvailable:%s+(%d+)"))
      if not total or not avail then return "" end
      return { icon = "memory", text = string.format("%.1fG", (total - avail) / 1048576) }
    end,
  }
end

function de.widgets.battery(name, interval)
  name = name or "BAT0"
  local base = "/sys/class/power_supply/" .. name .. "/"
  return {
    name = "battery",
    interval = interval or 30,
    update = function()
      local cap = de.util.read_file(base .. "capacity")
      if not cap then return "" end
      local status = de.util.trim(de.util.read_file(base .. "status") or "")
      local pct = tonumber(cap) or 0
      local seg = {
        icon = status == "Charging" and "charging" or "battery:" .. pct,
        text = string.format("%d%%", pct),
      }
      if pct <= 15 and status ~= "Charging" then seg.fg = de.get_config().colors.urgent_bg end
      return seg
    end,
  }
end

--- A widget that runs `cmd` in the background every `interval` seconds and
--- shows its trimmed output; it keeps the last value until new output
--- arrives, so a slow command never blocks the WM. `format(out, status)` may
--- turn the output into a segment (or a list of them).
function de.widgets.async(name, cmd, interval, format)
  interval = interval or 10
  local busy, last = false, nil
  return {
    name = name,
    interval = interval,
    update = function()
      if not busy then
        busy = true
        de.spawn_read(cmd, function(out, status)
          busy = false
          out = de.util.trim(out)
          if format then last = format(out, status) else last = out end
          pcall(de.bar.set, name, last or "")
        end, { timeout = math.max(5, interval * 3) })
      end
      return last
    end,
  }
end

--- A widget showing the output of a shell command (run in the background).
function de.widgets.command(name, cmd, interval)
  return de.widgets.async(name, cmd .. " 2>/dev/null", interval)
end
