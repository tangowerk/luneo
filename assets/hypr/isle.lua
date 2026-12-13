-- luneo's island layout (layout "lua:luneo-isle", B-131, mockups/islands2): the tiled windows of a
-- workspace lie loosely on the island like houses, all the same size (a terminal of
-- [desktop] island_size characters, sent by luneod as LUNEO_ISLE.size). The focused window stands
-- in the middle of the monitor; the others keep their places around it, partly or not at all in
-- view. Moving the focus moves the camera (luneod flies there, B-131).
--
-- Places are grid cells (col, row); odd rows are shifted by half a cell, so the island reads as a
-- loose cluster. A new window takes the free cell nearest to the window that had the focus.
-- hl.dsp.luneo_isle({ dir = "r" }) focuses the nearest window in that direction (l r u d),
-- { swap = "r" } moves the focused window there (swapping with a window in that cell).

LUNEO_ISLE = LUNEO_ISLE or { cell = {}, last = {}, rank = {}, seq = 0, order = {}, size = nil }
local S = LUNEO_ISLE
S.cam = S.cam or {}
-- Re-centres the focused window's island (luneod calls it too: LUNEO_ISLE.center()). Only on a
-- workspace that runs this layout: during a reload they still run dwindle for a moment, and a
-- "center" sent there shows Hyprland's "Unknown dwindle layoutmsg" error (pcall doesn't catch
-- it, Hyprland reports it itself).
function S.center()
  local w = hl.get_active_window()
  if w and not w.floating and w.workspace and w.workspace.tiled_layout == "lua:luneo-isle" then
    hl.dispatch(hl.dsp.layout("center"))
  end
end
local INFO, GAP = 340, 24 -- luneo's column right of each window (islecanvas INFO, GAP), logical px
local SPACE_X, SPACE_Y = 110, 70 -- free space between cells

local function ws_of(ctx)
  local w = ctx.targets[1] and ctx.targets[1].window
  return (w and w.workspace and w.workspace.id) or string.format("%d,%d", ctx.area.x, ctx.area.y)
end

local function dims(a)
  local s = S.size or { w = 1116, h = 1134 }
  -- The window and its column fit the screen side by side (the laptop gets a narrower window).
  return math.min(s.w, math.floor(a.w - INFO - GAP - 48)), math.min(s.h, math.floor(a.h - 60))
end

-- Small fixed offset per window so the cluster doesn't look like a table.
local function jitter(addr, span)
  local h = 0
  for i = 1, #addr do
    h = (h * 31 + addr:byte(i)) % 1000003
  end
  return ((h % 97) / 96 - 0.5) * span, (((h // 97) % 89) / 88 - 0.5) * span
end

-- World centre of a cell.
local function world(c, r, w, h)
  local px, py = w + GAP + INFO + SPACE_X, h + SPACE_Y
  local x = c * px + ((r % 2 ~= 0) and px / 2 or 0)
  return x, r * py
end
LUNEO_ISLE.world = world

local function key(c, r)
  return c .. "," .. r
end

-- The free cell for a new window: near the window that had the focus (c0, r0) and near the middle
-- of the island, so the cluster stays round; to the right first on a tie.
local function free_near(used, c0, r0, w, h)
  local x0, y0 = world(c0, r0, w, h)
  local mx, my, n = 0, 0, 0
  for k, _ in pairs(used) do
    local c, r = k:match("^(-?%d+),(-?%d+)$")
    local x, y = world(tonumber(c), tonumber(r), w, h)
    mx, my, n = mx + x, my + y, n + 1
  end
  if n > 0 then
    mx, my = mx / n, my / n
  else
    mx, my = x0, y0
  end
  local best, bd = nil, math.huge
  for r = r0 - 3, r0 + 3 do
    for c = c0 - 3, c0 + 3 do
      if not used[key(c, r)] then
        local x, y = world(c, r, w, h)
        local d = math.sqrt((x - x0) ^ 2 + ((y - y0) * 1.3) ^ 2) + 0.8 * math.sqrt((x - mx) ^ 2 + ((y - my) * 1.3) ^ 2) - ((x > x0) and 1 or 0)
        if d < bd then
          best, bd = { c, r }, d
        end
      end
    end
  end
  if best then
    return best[1], best[2]
  end
  return c0 + 1, r0
end

local function place(ctx)
  local n = #ctx.targets
  if n == 0 then
    return
  end
  local a = ctx.area
  local ws = ws_of(ctx)
  local w, h = dims(a)
  local active = hl.get_active_window()
  local aaddr = active and active.address
  local entries, used = {}, {}
  for i, t in ipairs(ctx.targets) do
    local k = t.window and t.window.address or ("#" .. i)
    entries[#entries + 1] = { k = k, t = t }
    local p = S.cell[k]
    if p and p.ws == ws then
      used[key(p.c, p.r)] = k
    end
  end
  -- The window the camera follows: the focused one here, else the one focused here last.
  local focus = nil
  for _, e in ipairs(entries) do
    if e.k == aaddr then
      focus = e.k
    end
  end
  if focus then
    S.last[ws] = focus
  else
    for _, e in ipairs(entries) do
      if e.k == S.last[ws] then
        focus = e.k
      end
    end
  end
  -- New windows (or ones moved in from another island) take a free cell next to the last focus.
  for _, e in ipairs(entries) do
    local p = S.cell[e.k]
    if not (p and p.ws == ws) then
      local ref = S.cell[S.last[ws] or ""]
      local c, r = 0, 0
      if ref and ref.ws == ws then
        c, r = free_near(used, ref.c, ref.r, w, h)
      elseif next(used) ~= nil then
        local k0 = next(used)
        local c0, r0 = k0:match("^(-?%d+),(-?%d+)$")
        c, r = free_near(used, tonumber(c0), tonumber(r0), w, h)
      end
      S.cell[e.k] = { ws = ws, c = c, r = r }
      used[key(c, r)] = e.k
      S.seq = S.seq + 1
      S.rank[e.k] = S.seq
    end
  end
  table.sort(entries, function(p, q)
    return (S.rank[p.k] or 0) < (S.rank[q.k] or 0)
  end)
  local order = {}
  for i, e in ipairs(entries) do
    order[i] = e.k
  end
  S.order[ws] = order
  focus = focus or entries[1].k
  local fc = S.cell[focus]
  local camx, camy = world(fc.c, fc.r, w, h)
  local span = math.min(w * 0.08, 70)
  local fjx, fjy = jitter(focus, span)
  camx, camy = camx + fjx, camy + fjy
  local cx, cy = a.x + a.w / 2, a.y + a.h / 2
  S.cam[ws] = { x = camx, y = camy, w = w, h = h, aw = a.w, ah = a.h }
  for _, e in ipairs(entries) do
    local p = S.cell[e.k]
    local x, y = world(p.c, p.r, w, h)
    local jx, jy = jitter(e.k, span)
    -- The focused window and its column together stand in the middle.
    e.t:place({ x = math.floor(cx + x + jx - camx - (w + GAP + INFO) / 2), y = math.floor(cy + y + jy - camy - h / 2), w = w, h = h })
  end
end

-- A window dropped on the island map (luneod's overview): the cell nearest to where it was let
-- go, its top-left (x, y) in monitor coordinates of workspace ws as the island shows now. A window
-- of the same island in that cell trades places with it; from another island it takes the
-- nearest free cell. Call before moving it there (place() keeps a cell it already has).
function S.drop(addr, ws, x, y)
  local cam = S.cam[ws]
  if not cam then
    return
  end
  local w, h = cam.w, cam.h
  local X = x - cam.aw / 2 + cam.x + (w + GAP + INFO) / 2 - w / 2
  local Y = y - cam.ah / 2 + cam.y
  local alive = {}
  for _, k in ipairs(S.order[ws] or {}) do
    alive[k] = true
  end
  local function holder(c, r)
    for k, p in pairs(S.cell) do
      if k ~= addr and alive[k] and p.ws == ws and p.c == c and p.r == r then
        return k
      end
    end
  end
  local old = S.cell[addr]
  local same = old and old.ws == ws
  local px, py = w + GAP + INFO + SPACE_X, h + SPACE_Y
  local r0, c0 = math.floor(Y / py + 0.5), math.floor(X / px + 0.5)
  local best, bd = nil, math.huge
  for r = r0 - 2, r0 + 2 do
    for c = c0 - 2, c0 + 2 do
      if same or not holder(c, r) then
        local wx, wy = world(c, r, w, h)
        local d = (wx - X) ^ 2 + (wy - Y) ^ 2
        if d < bd then
          best, bd = { c, r }, d
        end
      end
    end
  end
  if not best then
    return
  end
  local other = holder(best[1], best[2])
  if other and same then
    S.cell[other] = { ws = ws, c = old.c, r = old.r }
  end
  S.cell[addr] = { ws = ws, c = best[1], r = best[2] }
end

local isle = {
  recalculate = place,
  layout_msg = function(ctx, msg)
    if msg == "center" then
      place(ctx)
      return true
    end
    return false
  end,
}

pcall(hl.layout.register, "luneo-isle", isle)

-- The nearest window from `from` in direction (dx, dy), by the windows' real positions.
local function toward(from, wins, dx, dy)
  local fx, fy = from.at.x + from.size.x / 2, from.at.y + from.size.y / 2
  local best, bs = nil, math.huge
  for _, o in ipairs(wins) do
    if o.address ~= from.address then
      local vx, vy = o.at.x + o.size.x / 2 - fx, o.at.y + o.size.y / 2 - fy
      local along, across = vx * dx + vy * dy, math.abs(vx * dy - vy * dx)
      if along > 1 then
        local s = along + across * 2
        if s < bs then
          best, bs = o, s
        end
      end
    end
  end
  return best
end

local DIRS = { l = { -1, 0 }, r = { 1, 0 }, u = { 0, -1 }, d = { 0, 1 } }

hl.dsp.luneo_isle = function(a)
  return function()
    local w = hl.get_active_window()
    if not w or not w.workspace or w.floating then
      return
    end
    local wins = {}
    for _, o in ipairs(hl.get_windows()) do
      if o.workspace and o.workspace.id == w.workspace.id and not o.floating and o.mapped ~= false then
        wins[#wins + 1] = o
      end
    end
    local d = DIRS[a.dir or a.swap or ""]
    if not d then
      return
    end
    if a.dir then
      local t = toward(w, wins, d[1], d[2])
      if t then
        hl.dispatch(hl.dsp.focus({ window = "address:" .. t.address }))
      end
      return
    end
    -- Swap: the window in that direction trades cells; none there → the neighbouring cell.
    local me = S.cell[w.address]
    if not me then
      return
    end
    local t = toward(w, wins, d[1], d[2])
    local tc = t and S.cell[t.address]
    if tc and tc.ws == me.ws then
      me.c, me.r, tc.c, tc.r = tc.c, tc.r, me.c, me.r
    else
      me.c, me.r = me.c + d[1], me.r + d[2]
    end
    S.center()
  end
end

if not S.hooked then
  S.hooked = true
  hl.on("window.active", function()
    LUNEO_ISLE.center()
  end)
end
