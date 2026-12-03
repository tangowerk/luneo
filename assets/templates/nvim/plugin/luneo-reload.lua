-- Reloads the luneo colour scheme when luneod rewrites it (theme switch).
if vim.g.luneo_reload_loaded then
  return
end
vim.g.luneo_reload_loaded = true
local dir = debug.getinfo(1, "S").source:sub(2):match("(.*)/plugin/") .. "/colors"
local w = vim.uv.new_fs_event()
if not w then
  return
end
local pending = false
w:start(dir, {}, function(_, name)
  if name ~= "luneo.lua" or pending then
    return
  end
  pending = true
  vim.defer_fn(function()
    pending = false
    if vim.g.colors_name == "luneo" then
      vim.cmd.colorscheme("luneo")
    end
  end, 60)
end)
