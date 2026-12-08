-- luneo: workspaces per monitor ([desktop] workspace_mode, docs/workspaces-per-monitor.md).
-- luneod sets LUNEO_WS at runtime. Mode "monitor": every monitor owns a block of ten workspace
-- ids (base + slot), so Super+3 goes to the third workspace of the focused monitor. Mode
-- "shared": the slot is the workspace id. Binds call it as a dispatcher:
-- hl.dsp.luneo_workspace({ slot = 3 }), with move = true (and follow = false) for the window.
LUNEO_WS = LUNEO_WS or { mode = "shared", base = {} }

hl.dsp.luneo_workspace = function(a)
  return function()
    local slot = a.slot or 1
    local id = slot
    if LUNEO_WS.mode == "monitor" then
      local m = hl.get_active_monitor()
      local base = m and LUNEO_WS.base[m.name]
      if base then
        id = base + slot
        -- One of this monitor's own, sitting on another monitor: bring it here first (a plain
        -- focus would jump to the other monitor or swap the two).
        local w = hl.get_workspace(id)
        if w and w.monitor and w.monitor.name ~= m.name then
          hl.dispatch(hl.dsp.workspace.move({ workspace = tostring(id), monitor = m.name }))
        end
      end
    end
    if a.move then
      hl.dispatch(hl.dsp.window.move({ workspace = tostring(id), follow = a.follow ~= false }))
    else
      hl.dispatch(hl.dsp.focus({ workspace = tostring(id) }))
    end
  end
end
