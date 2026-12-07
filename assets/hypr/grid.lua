-- luneo's equal grid (layout "lua:luneo-grid"): every tiled window of a workspace gets the same
-- size. For n windows it tries every column count and keeps the grid whose cells come closest to a
-- pleasant window shape, with a penalty per empty cell; a last row that isn't full is stretched
-- (its windows share its width). Hyprland applies gaps and borders when placing.
--
-- Order: Hyprland keeps its own list of targets and appends a window dragged with Super+mouse
-- (it leaves the layout during the drag and comes back with its box where it was dropped). The
-- grid keeps its own rank per window, so a dropped window takes the cell under its centre;
-- keyboard swaps (which reorder Hyprland's list) are applied to the ranks too.

local TARGET = 1.3 -- preferred cell width / height
local EMPTY = 0.25 -- cost of one empty cell (log units of shape mismatch)

local function shape(n, w, h)
  local best, bc, br = math.huge, 1, n
  for cols = 1, n do
    local rows = math.ceil(n / cols)
    -- Every row must hold a window (no empty last row).
    if (rows - 1) * cols < n then
      local r = (w / cols) / (h / rows)
      local cost = math.abs(math.log(r / TARGET)) + EMPTY * (rows * cols - n)
      if cost < best - 1e-9 then
        best, bc, br = cost, cols, rows
      end
    end
  end
  return bc, br
end

-- Box of cell i (1-based) of n windows in area a.
local function cell(i, n, a)
  local cols, rows = shape(n, a.w, a.h)
  local h = a.h / rows
  local last = n - (rows - 1) * cols -- windows in the last row
  local row = math.floor((i - 1) / cols)
  local col = (i - 1) % cols
  local per = (row == rows - 1) and last or cols
  local w = a.w / per
  return { x = a.x + col * w, y = a.y + row * h, w = w, h = h }
end

-- Index of the cell holding point (x, y), or nil outside the area.
local function cell_at(x, y, n, a)
  for i = 1, n do
    local c = cell(i, n, a)
    if x >= c.x and x < c.x + c.w and y >= c.y and y < c.y + c.h then
      return i
    end
  end
  return nil
end

local rank = {} -- window address → rank (smaller is placed first)
local seq = 0 -- last rank handed out
local prev = {} -- workspace → addresses in Hyprland's order at the last recalculate

local function key_of(t, i)
  return t.window and t.window.address or ("#" .. i)
end

-- The two addresses that changed places between lists a and b (same members), or nil.
local function transposed(a, b)
  local diff = {}
  for i = 1, #a do
    if a[i] ~= b[i] then
      diff[#diff + 1] = i
    end
  end
  if #diff == 2 and a[diff[1]] == b[diff[2]] and a[diff[2]] == b[diff[1]] then
    return a[diff[1]], a[diff[2]]
  end
  return nil
end

local function same_members(a, b)
  if #a ~= #b then
    return false
  end
  local s = {}
  for _, k in ipairs(a) do
    s[k] = true
  end
  for _, k in ipairs(b) do
    if not s[k] then
      return false
    end
  end
  return true
end

local grid = {
  recalculate = function(ctx)
    local n = #ctx.targets
    if n == 0 then
      return
    end
    local a = ctx.area
    local first = ctx.targets[1].window
    local ws = first and first.workspace and first.workspace.id or string.format("%d,%d", a.x, a.y)
    local keys = {}
    for i, t in ipairs(ctx.targets) do
      keys[i] = key_of(t, i)
    end
    local before = prev[ws] or {}
    local had = {}
    for _, k in ipairs(before) do
      had[k] = true
    end
    -- A keyboard swap: Hyprland exchanged two entries of its list.
    if same_members(before, keys) and table.concat(before, " ") ~= table.concat(keys, " ") then
      local x, y = transposed(before, keys)
      if x and rank[x] and rank[y] then
        rank[x], rank[y] = rank[y], rank[x]
      elseif not x then
        -- Some other reorder: take Hyprland's order.
        for _, k in ipairs(keys) do
          seq = seq + 1
          rank[k] = seq
        end
      end
    end
    -- Windows that were here already, by rank; then the ones that came in.
    local order, incoming = {}, {}
    for i, t in ipairs(ctx.targets) do
      local k = keys[i]
      if had[k] and rank[k] then
        order[#order + 1] = { k = k, t = t }
      else
        incoming[#incoming + 1] = { k = k, t = t }
      end
    end
    table.sort(order, function(p, q)
      return rank[p.k] < rank[q.k]
    end)
    for _, e in ipairs(incoming) do
      -- A window seen before (dropped after a drag) goes to the cell under its centre; a new one
      -- to the end.
      local at = nil
      if rank[e.k] then
        local b = e.t.box
        at = cell_at(b.x + b.w / 2, b.y + b.h / 2, n, a)
      end
      if at and at <= #order then
        table.insert(order, at, e)
      else
        order[#order + 1] = e
      end
    end
    for i, e in ipairs(order) do
      seq = seq + 1
      rank[e.k] = seq
      e.t:place(cell(i, n, a))
    end
    prev[ws] = keys
  end,
}

-- A reload runs the config again; a second register fails.
pcall(hl.layout.register, "luneo-grid", grid)
