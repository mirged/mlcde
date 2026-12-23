-- Example ~/.config/mlcde/init.lua that builds on the defaults.
-- Start from the built-in config, then override only what you want.
de.load_defaults()

de.config {
  modkey = "Mod1",
  workspaces = { "web", "dev", "chat", "media", "misc" },
  gap = 10,
  font = { "JetBrains Mono", "monospace" },
  font_size = 13,
  colors = { accent_bg = "#a6e3a1", border_focus = "#a6e3a1" },
  bar = {
    position = "bottom",
    separator = "  ·  ",
    left = { "workspaces", "layout" },
    center = { "title" },
    right = { "volume", "cpu", "clock" },
    hide_empty_workspaces = true,
  },
}

-- A widget fed by a shell command, clickable.
de.bar.widget {
  name = "volume",
  interval = 5,
  update = function()
    local v = de.util.read("wpctl get-volume @DEFAULT_AUDIO_SINK@")
    local n = tonumber(v:match("([%d.]+)"))
    if not n then return "" end
    return { text = string.format("vol %d%%", math.floor(n * 100 + 0.5)), fg = v:find("MUTED") and "#6c7086" or nil }
  end,
  on_click = function(button)
    if button == 1 then de.spawn("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle")
    elseif button == 4 then de.spawn("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%+")
    elseif button == 5 then de.spawn("wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-") end
    de.after(0.1, function() de.bar.update("volume") end)
  end,
}

-- A custom layout in pure Lua: master on the right.
de.layout.register("rtile", "=[]", function(ctx)
  local rects, mw = {}, math.floor(ctx.w * ctx.master_ratio)
  if ctx.n == 1 then return { { x = ctx.x, y = ctx.y, w = ctx.w, h = ctx.h } } end
  rects[1] = { x = ctx.x + ctx.w - mw, y = ctx.y, w = mw, h = ctx.h }
  local stack = ctx.n - 1
  for i = 2, ctx.n do
    local y0 = ctx.y + math.floor(ctx.h * (i - 2) / stack)
    local y1 = ctx.y + math.floor(ctx.h * (i - 1) / stack)
    rects[i] = { x = ctx.x, y = y0, w = ctx.w - mw, h = y1 - y0 }
  end
  return rects
end)
de.key("Mod+r", function() de.layout.set("rtile") end, "layout: right tile")

-- Per-workspace default layouts.
de.on("startup", function()
  local current = de.workspace.current()
  de.workspace.view(4); de.layout.set("monocle")
  de.workspace.view(current)
end)

-- Rules
de.rule { match = { class = "firefox" }, workspace = 1 }
de.rule { match = { class = "discord" }, workspace = 3 }
de.rule { match = { class = "Gimp.*" }, floating = true }

-- Hooks: any event can drive any behaviour.
de.on("urgent", function(c) de.notify("attention: " .. (c.title or "?")) end)

-- Autostart
-- (no feh needed: de.config { wallpaper = "~/Pictures/wallpaper.jpg" })
de.spawn_once("picom -b")
