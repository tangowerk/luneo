# M12f – Desktop behaviour (from KC's old Hyprland Lua)

Decisions: SPEC 2026-12-05 (M12f grilling, KC): everything configurable in setup; KC's wishes are
configuration, not hardcoded. All settings live in `[desktop]` (Setup → Desktop, new nav entry in the
luneo block).

## Workspaces per monitor (`wsmap.rs`)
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
- KC's configuration: 1–5 eDP-1 (Lenovo), 6–0 DP-2 (iiyama). KC's arrangement has the iiyama at
  x = 0 above the laptop, so the even split would have given the iiyama 1–5.

## Lid (`desktop::lid`, action `desktop.lid`)
- Binds `switch:on/off:Lid Switch` (locked) run `luneo run desktop.lid closed=true|false`.
- Closed with an external monitor: `lid_docked` = display-off (runtime `hl.monitor` disabled for the
  internal panel; its workspaces move away), lock or nothing. Opening re-applies that monitor's
  rule from `[hypr]` (or preferred/auto). A reload while closed disables it again.
- Closed without: `lid_alone` = lock (default; logind still decides about sleep), suspend (locks
  first) or nothing.

## Universal copy/paste (`desktop.key`)
- Super+C/V/X/A → Ctrl+C/V/X/A; Ctrl+Shift+C/V in windows tagged `terminal` (luneo's
  `terminal-tag` rule). Sent with `send_key_state` down, then up 50 ms later, without a window
  target (layer surfaces get it too).

## Zoom (`desktop.zoom`)
- Super+Ctrl+´ / ß / 0 (code:21 / 20 / 19): `cursor:zoom_factor` ± `zoom_step` (min 1, max 20),
  reset to 1. Runtime only (a reload resets it).

## Popped windows
- `movewindowv2`: a floating window tagged `pop` that lands on another monitor is centred there
  (30 ms later) when `pop_center` is on.

## Quake console (`desktop::quake_refit`)
- Runtime workspace rule for `special:qconsole`: no inner gaps, no border, outer gaps that leave a
  band of `quake_height` of the usable height at the top; with one tiled window a centred box
  `quake_aspect` × its height (0 = full width).
- Re-fitted when the console opens on a monitor, windows open/close/move while it is open, monitors
  change and after a reload; only sent when the gaps change.

## As built (2026-12-05)
- Live on KC's desktop: workspace 2 (with windows) moved to eDP-1, DP-2 switched to 6; workspace 7
  opened on DP-2 while eDP-1 had focus; rules visible in `hyprctl workspacerules`; the Quake rule
  `gaps_out = [0, 1000, 720, 1000]` on DP-2; zoom in/reset.
- Unit tests: even and configured splits (unplugged owner, unknown third monitor), labels, Quake gaps.
- Open for KC: closing the lid (docked and alone), Super+C/V in a browser and a terminal, Super+^ on
  both monitors, Super+O window moved to the other monitor, unplug/replug the iiyama.
