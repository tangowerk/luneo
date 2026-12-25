# M4: info panel, toasts, marker (2026-12-02)

The info panel from the M1 mockup in luneod: top strip (workspaces of all monitors, clock,
load meters, VPN, network, battery) and right column ("Needs you", notifications), incoming
toasts at the column's spot, and the marker in the top-right corner while something is pending.

## Pieces
- **Surfaces** (`app.rs`): every layer surface has a role (`osd`, `strip`, `column`, `catcher`,
  `toast`, `marker`, `corner`) and a spec (layer, anchor, size, margins, keyboard, input).
  `place` creates or updates a surface (an output change recreates it), `present` paints and
  commits one frame, `unmap` attaches a null buffer and frees the surface after 60 s. Catcher
  and hot corners are "tiny": one transparent 1×1 buffer stretched by wp_viewport.
- **Panel** (`ui.rs`, `panel.rs`): two modes. *Keyboard* (Super tap, Super+N, marker click):
  the strip takes exclusive keyboard focus, a catcher on the Top layer closes the panel on a
  click outside; ↑/↓/Tab move, Enter jumps, Delete dismisses, Esc closes. *Pointer* (hot
  corner): no keyboard, closes 400 ms after the pointer left panel and corner. Enter/leave
  animation per theme (stepped for Ember). Keys are xkb keysyms (sctk `xkbcommon`).
- Several monitors (2026-12-23): the panel holds the keyboard only while its monitor is the active one (luneo-wm `layer_holds`). On another monitor the
  keyboard follows the mouse; the panel stays open and gets it back with the pointer. The hotkey pressed there opens the panel there.
- **Items** (`items.rs`): `needs` (until the source removes them) and `notice` (dismissable),
  urgency normal/urgent, jump target (window, workspace or command, run via `hl.dsp.exec_cmd`).
  In memory only. Actions `notify.add` / `notify.remove` / `notify.clear`, CLI `luneo item …`.
- **Toasts**: new items (and items that turned urgent) while the panel is closed; 4 s, hover
  pauses, urgent stays, at most 3; click jumps, × closes. Opening the panel clears them.
- **Marker**: on the focused monitor while needs or unread notices exist (accent dot, warn dot
  for urgent, count). Closing the panel marks notices read.
- **Hot corners**: 2×2 px surfaces at the top corners of every monitor, except corners on an
  edge shared with another monitor (crossing over would fire them; with DP-2 above eDP-1 only
  DP-2 has corners). After closing, corners stay quiet briefly (the pointer may still sit
  there). A flush marker (Ember) passes its corner pixels on as the corner.
- **Sources**: battery from UPower's DisplayDevice and network/VPN from NetworkManager over one
  system-bus connection in calloop (match rules filter by interface, so access-point strength
  updates never wake us; Wi-Fi strength is read when the panel opens). Load meters
  (/proc/stat, /proc/meminfo, amdgpu `gpu_busy_percent`) tick 1/s and the clock per minute,
  both only while the panel is visible.
- **Built-in needs** (`status.rs`, `psi.rs`): battery ≤ 15 % (≤ 5 % urgent), VPN that was up this
  session going down (tun/wireguard devices or NM VPN connections), no network after 5 s,
  high CPU / memory pressure from kernel PSI triggers (`some 50 % / 10 % of 10 s`; the trigger
  fds sit in an inner epoll because calloop can't wait for EPOLLPRI). Thresholds in `[panel]`.
- **Visual checks** without a screen: `luneo run panel.snapshot dir=/tmp/x` renders strip,
  column, toasts and marker offscreen as PAM files.

## Measurements (eDP-1 only, scale 1.25, `scripts/measure-panel.sh`, IDLE=30, OPEN=10)

| state | PSS | wakeups/s | CPU |
|---|---|---|---|
| closed (2 hot corners mapped) | 16.1 MB | 0.00–2.6 ¹ | 0.00 % |
| panel open (keyboard mode, mouse still) | 17.6 MB | 2.2 | 0.10–0.20 % |
| closed again | 17.6 MB | 0.00–1.5 ¹ | 0.00 % |

- Threads: 4 (main, two radv disk-cache threads, PipeWire `module-rt`).
- ¹ Remaining wakeups are Hyprland socket2 events (title changes of the active terminal), not
  luneod; with a quiet desktop the closed state measured 0.00/s.
- Commits: toast 4 in + 4 out (Ember steps), panel open 8 + catcher, open panel 1/s (load
  tick), closed 0.
- With the panel open in keyboard mode, moving the mouse sends ~60 pointer motion events/s to
  the catcher (it covers the screen); this is input, not idle cost.
- A PSI CPU trigger at 50 % fires during `cargo build --release` (correct, but frequent for a
  developer; the threshold is configurable).

The author checked Super tap (and that Super+key combos don't open it), Super+N, hot corners, toasts,
marker, keyboard and clicks, and the look in all three themes: accepted.
