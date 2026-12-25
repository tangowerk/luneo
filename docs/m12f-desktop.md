# M12f – Desktop behaviour (from the author's old Hyprland Lua)

Decisions: SPEC 2026-12-05 (M12f grilling, the author): everything configurable in setup; the author's wishes are
configuration, not hardcoded. All settings live in `[desktop]` (Setup → Desktop, new nav entry in the
luneo block).

## Workspaces per monitor (`wsmap.rs`)
Since 2026-12-08 this split is the `shared` mode; the default is real per-monitor workspaces
(docs/workspaces-per-monitor.md).

- Ten global workspaces 1–10 (the 0 key is 10), each owned by one monitor.
- `[[desktop.workspaces]] monitor = "desc:…" workspaces = [1, …]` is used when every connected monitor
  has an entry. Otherwise (or with no entries) the split is even, by arrangement left to right
  (sorted by x, then y): 2 monitors 5/5, 3 monitors 4/3/3, one monitor all ten. Mirrors and luneo's
  test monitors don't count.
- luneod sends Hyprland a runtime `hl.workspace_rule` per owned workspace (monitor = owner, merged
  with the user's own rule for that workspace), so a new workspace opens on its owner, whatever
  monitor has focus. Sent only when they change; a reload drops them, so they are re-sent.
- On start, a Hyprland (re)connect, a config reload and every monitor add/remove: workspaces
  1–10 on another monitor than their owner are moved home; then every monitor that shows a
  workspace of another monitor (or a number outside 1–10 that is empty) switches to its lowest own
  workspace, and focus goes back to the window that had it.
- Unplugged: Hyprland moves the monitor's workspaces to another one. They have no owner while the
  monitor is gone and stay; on replug they go back.
- Setup → Desktop: a grid, one row per connected monitor, ten cells 1…0. ←→ (or a digit) picks a
  workspace, Space/Enter/click gives it to the row's monitor; the first change writes the full
  split for the connected monitors (entries of unplugged monitors are kept). Delete returns to the
  even split.
- The author's configuration: 1–5 eDP-1 (Lenovo), 6–0 DP-2 (iiyama). The author's arrangement has the iiyama at
  x = 0 above the laptop, so the even split would have given the iiyama 1–5.

## Lid (`desktop::lid`, action `desktop.lid`)
- Binds `switch:on/off:Lid Switch` (locked) run `luneo run desktop.lid closed=true|false`.
- Closed with an external monitor: `lid_docked` = display-off (runtime `hl.monitor` disabled for the
  internal panel; its workspaces move away), lock or nothing. Opening re-applies that monitor's
  rule from `[hypr]` (or preferred/auto). A reload while closed disables it again.
- Closed without: `lid_alone` = lock (default; logind still decides about sleep), suspend (locks
  first) or nothing.

## Universal copy/paste (`clipboard.key`)
- Super+C/V/X/A → Ctrl+C/V/X/A; Ctrl+Shift+C/V in windows tagged `terminal` (luneo's
  `terminal-tag` rule). Sent with `send_key_state` down, then up 50 ms later, without a window
  target (layer surfaces get it too).

## Zoom (`system.zoom`)
- Super+Ctrl+´ / ß / 0 (code:21 / 20 / 19): `cursor:zoom_factor` ± `zoom_step` (min 1, max 20),
  reset to 1. Runtime only (a reload resets it).

## Popped windows (removed 2026-12-06)
Re-centring a window tagged `pop` on another monitor was built here, but nothing tags windows
`pop` any more (the author dropped the pop bind on 2026-12-03): the setting, the event handler and the
`pop-rounding` rule were removed.

## Quake console
Removed on the author's request (2026-12-05): no binds, no `special:qconsole` rule, no settings. The
slide animations of special workspaces went with it (Super+S now follows the workspaces setting).

## As built (2026-12-05)
- Live on the author's desktop: workspace 2 (with windows) moved to eDP-1, DP-2 switched to 6; workspace 7
  opened on DP-2 while eDP-1 had focus; rules visible in `hyprctl workspacerules`; zoom in/reset.
- Unit tests: even and configured splits (unplugged owner, unknown third monitor), labels.
- Open for the author: closing the lid (docked and alone), Super+C/V in a browser and a terminal (ok 2026-12-06), unplug/replug the iiyama.
