# Workspaces per monitor (2026-12-08)

> History: this describes a Hyprland path that was removed in W9 (2026-12); luneo now runs on its
> own compositor, luneo-wm.

The author wanted Super+1, Super+2 … on every monitor instead of ten workspaces split across the
monitors (M12f). Both modes stay: `[desktop] workspace_mode = "monitor"` (default) or `"shared"`
(the M12f split, `[[desktop.workspaces]]`), switchable in Setup → Desktop. Code: `wsmap.rs`,
`assets/hypr/workspaces.lua`. Modelled on the author's old `monitor-workspaces.lua` (reinstall backup,
`.config/hypr/luneo/`), Niri-like.

## Numbers
- Hyprland numbers workspaces globally: each monitor owns a block of ten ids, block 0 = 1–10,
  block 1 = 11–20 … Everything luneo shows (overview, panel refs) uses the key 1…0
  (`wsmap::key`); MCP and actions keep the real ids, the AI snapshot names the blocks.
- The block belongs to the physical monitor: identity = description (else connector; twins get
  ` #2` by connector order), kept in `$XDG_STATE_HOME/luneo/workspace-blocks.json`. The internal
  panel is sorted first, so a laptop keeps 1–10; a monitor seen for the first time takes the
  lowest free block.
- `monitor_workspaces` (1–10, default 10; the author 5): how many keys a monitor calls its own. The keys
  after them take an unplugged monitor's workspaces.

## Binds
- Super+N / Super+Shift+N / Super+Shift+Alt+N are `dsp = "luneo_workspace"` with
  `args = { slot = N [, move = true [, follow = false]] }`: a Lua dispatcher registered in the
  generated luneo.lua (`hl.dsp.luneo_workspace`). It reads `LUNEO_WS = { mode, base = { [connector]
  = first id − 1 } }`, which luneod sends with the runtime workspace rules (resent after every
  reload). A monitor without a base (test monitors, mirrors) uses the plain slot. A workspace of
  the focused monitor's block that sits on another monitor is moved over before the focus.
- Shared mode sets `mode = "shared"`: the slot is the id, as before.

## Reconcile (luneod, on start, reload, monitor add/remove, and every `moveworkspacev2`)
1. Runtime rules: every id of a connected monitor's block → that monitor.
2. Restore: workspaces appended elsewhere while their monitor was away go back to it under their
   old number. If Hyprland parked the returning monitor on that (empty) number, the parked one
   is renumbered out of the way first.
3. Place: a workspace with windows on another monitor than its block's owner goes home when a
   monitor just arrived; otherwise (moved by hand, Super+Shift+Alt+arrow, leftovers of shared
   mode) it joins the block of the monitor it is on, same key where free.
4. Merge: workspaces of an unplugged monitor append to the host's block after
   `max(monitor_workspaces, highest in use)` and remember where they came from (`merged`,
   cleared when the Hyprland instance changes). Without room they stay guests.
5. Settle (120 ms later): a monitor showing a workspace of another connected monitor's block
   switches to its lowest own; a monitor that just arrived on an empty number shows its own with
   windows; focus goes back to the window that had it.
- Hyprland sends no event for `hl.dsp.workspace.change_id`: luneod requeries its model after
  renumbering (`hypr::requery_later`), otherwise the overview shows stale ids.
- Switching the mode reloads Hyprland (drops the other mode's runtime rules). Shared → monitor
  keeps keys (DP-2's 4 becomes 14 = key 4 on DP-2); monitor → shared gives ids past 10 a free
  number of the monitor they are on.

## Tested (guest, nested Hyprland + headless output `EXT`)
- Super+N per monitor (WAYLAND-1 1/2, EXT 11/13), move silently to slot 2 on EXT (→ 12).
- Unplug EXT: 11, 12 → 6, 7 on WAYLAND-1 (Super+6 reaches them); replug: back to 11, 12,
  EXT shows 11.
- Workspace moved to the other monitor by hand: 2 → 13 (slot 2 taken there).
- Mode switch both ways; runtime rules 1–10 / 11–20 resp. the shared split; overview keys.
- Unit tests: blocks (internal first, twins, kept across plugs), append slots.
- Open for the author: real dock unplug/replug, the keys by hand.
