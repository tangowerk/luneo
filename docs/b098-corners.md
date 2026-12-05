# B-098 – hot corners (2026-12-05)

KC wanted hot corners back (removed with M11a), configurable, opening the panel.

- `[corners]` in luneo.toml: `top_left`, `top_right`, `bottom_left`, `bottom_right` = `off`, `panel`
  (dashboard with overview, agents, notifications) or a panel mode (clipboard, emoji, menu, network,
  audio, bluetooth, setup, keys, themes); `delay_ms` (0 = at once); `fullscreen` (false: quiet
  over a fullscreen window on that monitor). Default: top-left opens the panel, at once, not over
  fullscreen.
- Setup → Desktop → "Hot corners": one chooser per corner, the delay (0/150/300/500/1000 ms) and
  the fullscreen toggle.
- A 2×2 px transparent overlay layer surface per active corner (`luneo-corner`, tiny 1×1 buffer),
  only at real screen corners: a corner with another monitor right beside, above or below it is
  skipped (crossing over would fire it). With KC's layout eDP-1's top corners are skipped. Test
  monitors get none. Synced on output add/remove, Hyprland monitor changes and config changes.
- A hit while the panel already shows that mode does nothing (no flicker). The panel opens on the
  corner's monitor with the keyboard, like Super+Space.
- `luneo --json introspect | jq .corners` shows config, surfaces and a pending delay.
- Idle cost: the surfaces commit once when created; nothing after that.
