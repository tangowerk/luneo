-- luneo's equal grid (layout "lua:luneo-grid"): every tiled window of a workspace gets the same
-- size. For n windows it tries every column count and keeps the grid whose cells come closest to a
-- pleasant window shape, with a penalty per empty cell; a last row that isn't full is stretched
-- (its windows share its width). Hyprland applies gaps and borders when placing.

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

local grid = {
  recalculate = function(ctx)
    local n = #ctx.targets
    if n == 0 then
      return
    end
    local a = ctx.area
    local cols, rows = shape(n, a.w, a.h)
    local h = a.h / rows
    local last = n - (rows - 1) * cols -- windows in the last row
    for i, t in ipairs(ctx.targets) do
      local row = math.floor((i - 1) / cols)
      local col = (i - 1) % cols
      local per = (row == rows - 1) and last or cols
      local w = a.w / per
      t:place({ x = a.x + col * w, y = a.y + row * h, w = w, h = h })
    end
  end,
}

-- A reload runs the config again; a second register fails.
pcall(hl.layout.register, "luneo-grid", grid)
