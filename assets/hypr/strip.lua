-- luneo's islands strip (layout "lua:luneo-strip", B-128, docs/b127-islands-spike.md): the tiled
-- windows of a workspace stand side by side at full height. The focused one gets a 16:9 width and
-- stands in the middle, the others are narrower; neighbours peek in at the edges, the rest wait
-- outside the monitor. When everything fits, the group is centred instead. The strip ends at the
-- monitor's edges (no empty space before the first or after the last window).
--
-- Order: the strip keeps its own rank per window; a new window comes in right after the one that
-- had the focus. hl.dsp.luneo_strip({ step = 1 }) focuses the next window, { move = -1 } moves the
-- focused one a place to the left. Focus changes re-centre (window.active → layout_msg "center").

LUNEO_STRIP = LUNEO_STRIP or { rank = {}, seq = 0, order = {}, last = {} }
local S = LUNEO_STRIP
local RATIO = 16 / 9
local SIDE = 0.62 -- width of the other windows, relative to the focused one
local GAP = 0 -- Hyprland's own gaps apply inside each box

local function ws_of(ctx)
  local w = ctx.targets[1] and ctx.targets[1].window
  return (w and w.workspace and w.workspace.id) or string.format("%d,%d", ctx.area.x, ctx.area.y)
end

local function place(ctx)
  local n = #ctx.targets
  if n == 0 then
    return
  end
  local a = ctx.area
  local ws = ws_of(ctx)
  local active = hl.get_active_window()
  local aaddr = active and active.address
  -- Ranks: known windows keep theirs; a new one goes right after the last focused window here.
  local known, fresh = {}, {}
  for i, t in ipairs(ctx.targets) do
    local k = t.window and t.window.address or ("#" .. i)
    if S.rank[k] then
      known[#known + 1] = { k = k, t = t }
    else
      fresh[#fresh + 1] = { k = k, t = t }
    end
  end
  table.sort(known, function(p, q)
    return S.rank[p.k] < S.rank[q.k]
  end)
  for _, e in ipairs(fresh) do
    local at = #known + 1
    for i, p in ipairs(known) do
      if p.k == S.last[ws] then
        at = i + 1
      end
    end
    table.insert(known, at, e)
  end
  local order = {}
  for i, e in ipairs(known) do
    S.seq = S.seq + 1
    S.rank[e.k] = S.seq
    order[i] = e.k
  end
  S.order[ws] = order
  -- The focused window of this workspace (or the one focused here last).
  local fi = nil
  for i, e in ipairs(known) do
    if e.k == aaddr then
      fi = i
    end
  end
  if fi then
    S.last[ws] = aaddr
  else
    for i, e in ipairs(known) do
      if e.k == S.last[ws] then
        fi = i
      end
    end
  end
  fi = fi or 1
  local fw = math.min(a.w, math.max(a.w * 0.5, math.min(a.w * 0.8, a.h * RATIO)))
  if n == 1 then
    fw = math.min(a.w, a.h * RATIO)
  end
  local ow = math.min(fw, fw * SIDE)
  local xs, x = {}, 0
  for i = 1, n do
    xs[i] = x
    x = x + ((i == fi) and fw or ow) + GAP
  end
  local total = x - GAP
  local off
  if total <= a.w then
    off = a.x + (a.w - total) / 2
  else
    off = a.x + (a.w - fw) / 2 - xs[fi]
    off = math.max(math.min(off, a.x), a.x + a.w - total)
  end
  for i, e in ipairs(known) do
    e.t:place({ x = off + xs[i], y = a.y, w = (i == fi) and fw or ow, h = a.h })
  end
end

local strip = {
  recalculate = place,
  layout_msg = function(ctx, msg)
    if msg == "center" then
      place(ctx)
      return true
    end
    return false
  end,
}

pcall(hl.layout.register, "luneo-strip", strip)

-- hl.dsp.luneo_strip({ step = ±1 }) focuses the neighbour; { move = ±1 } moves the focused window.
hl.dsp.luneo_strip = function(a)
  return function()
    local w = hl.get_active_window()
    if not w or not w.workspace then
      return
    end
    local order = S.order[w.workspace.id] or {}
    local i = nil
    for k, addr in ipairs(order) do
      if addr == w.address then
        i = k
      end
    end
    if not i then
      return
    end
    if a.step then
      local j = i + a.step
      if order[j] then
        hl.dispatch(hl.dsp.focus({ window = "address:" .. order[j] }))
      end
    elseif a.move then
      local j = i + a.move
      if order[j] then
        S.rank[order[i]], S.rank[order[j]] = S.rank[order[j]], S.rank[order[i]]
        hl.dispatch(hl.dsp.layout("center"))
      end
    end
  end
end

if not S.hooked then
  S.hooked = true
  hl.on("window.active", function()
    local w = hl.get_active_window()
    if w and not w.floating and hl.get_config("general.layout") == "lua:luneo-strip" then
      hl.dispatch(hl.dsp.layout("center"))
    end
  end)
end
