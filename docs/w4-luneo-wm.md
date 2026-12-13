# W4: floating, fullscreen, grid windows in luneo-wm

W4 of B-133 (B-136) adds the window models beside islands: floating windows, fullscreen, and a
grid layout per island, plus moving and resizing windows with the pointer. Still nested (winit
backend, one output). Policy stays in luneod (which keys do what), mechanics in luneo-wm.

## Floating

- `set_floating` (luneod: `window.float` binds, Super+T) takes a window off its cell. It floats
  above the same island, where it was and at its size; it moves with the island (map drags) and
  its old cell keeps its room, so floating a window never shifts the island.
- Back on its island it takes the cell it left, or the nearest free one when another window took
  it meanwhile. A dialog (which floats over its parent from the start, W2) toggled off floating
  goes onto the camera's island.
- A focused floating window keeps the camera where it is; when it lies out of sight (an island
  reached by Super+Tab whose front window floats) the camera flies to its middle.
- Stacking: floating windows above island windows, the focused one on top.

## Moving and resizing with the pointer

- luneod registers its mouse binds as pointer bindings (`bind_button`): `window.drag` (Super+left
  button) moves the window under the pointer, `window.resize` (Super+right button) resizes it.
  luneo-wm runs the drag itself while the button is held; clients see no pointer meanwhile.
- A floating window follows the pointer freely. An island window follows it too and, let go,
  lands on the nearest cell of the island under its middle (trading places with a window there),
  as on the map.
- Resizing works on floating windows: the corner nearest to the pointer follows it, the opposite
  corner stays put even when the client rounds its size (terminals: whole cells). Limits: the
  client's min/max size, at least 160×100. Island windows aren't resized (an island's windows
  share one size).
- Clients' own `xdg_toplevel.move`/`resize` requests (client-side title bars) start the same drags.

## Fullscreen

- `set_fullscreen` (luneod: `window.fullscreen` mode fullscreen, Super+F) or the client's own
  request, also before its first commit (`kitty --start-as=fullscreen`).
- The window covers the output exactly where the camera shows it: an island window around its
  cell's view point, a floating one where the camera looked when it went fullscreen. So the
  camera doesn't move, and a flight back to the window lands exactly on it again.
- At rest on it (focused, no flight, no map) luneo-wm draws only the overlay layers, the window
  and black behind it; input goes to overlays and the window only, no other window gets frame
  callbacks.
- Flights and the map draw it as an ordinary (big) window in the world. Focus moving to another
  window stacks it below the others, so it doesn't cover its neighbours.
- Closing it gives the focus to the latest window of its island (as any close).

### What W5 hooks in

`Wm::fullscreen_shown()` names the window the output shows alone, and
`backend::fullscreen_elements` builds that frame: overlay layers, the window's surfaces, a black
backdrop. With DRM, W5 checks there whether the window is a single opaque surface of output size
with no overlay layer mapped and no popup open; then its dmabuf goes to the primary plane (direct
scanout) instead of composing, and VRR/tearing can follow the window's wishes
(`wp_tearing_control`, content type). Nothing of that is faked in winit.

## Grid

- An island can be a grid instead of cells (`set_layout`, luneo-wm's own key Super+G toggles the
  camera's island). Its windows tile one view, the work area, in luneo's equal grid from
  Hyprland (`assets/hypr/grid.lua`): the column count whose tiles come closest to 1.3:1, a last
  row that isn't full stretched; gaps of 12 px.
- The camera shows the whole grid whichever window is focused. Order: by arrival; Super+Shift+
  arrows and drops trade places. Back to cells, every window takes the cell it had.
- On the map a grid island is one screen large; flights to and from it as to any island.

## luneo_wm_v1 version 2

- Requests `set_floating(window, state)`, `set_fullscreen(window, state)` (0 off, 1 on, 2 toggle;
  window 0 the focused one), `set_layout(island, islands|grid|toggle)` (island 0 the camera's),
  `bind_button(id, mods, button, move|resize)` (unbind removes it), `test_mods(mods)` (tests).
- Events `window_state(id, floating, fullscreen)` after `window`, `island_layout(id, layout)`
  after `island`. A size change at a commit sends `window_place` again.
- luneod keeps both in `luneo --json introspect | jq .wm` (window `floating`/`fullscreen`,
  island `layout`).

## Test tooling

- `luneo-wm msg float ID 0|1|2`, `fullscreen ID 0|1|2`, `layout ISLAND islands|grid|toggle`,
  `bind-button ID MODS BUTTON move|resize`, `mods MODS`; `drag X1 Y1 X2 Y2 [MS] [right] [super]`
  holds Super (test_mods) and/or uses the right button. `state` shows `floating`, `fullscreen`
  per window and `layout` per island.

## Tested (wm guest `a`, 1600×900, guest luneod with the default binds)

Screenshots (local, not in the repo) in `target/w4-shots/`:

- kitty floated with Super+T (stays put, `w4-float-moved.png` after Super+drag by −100/−100),
  resized with Super+right drag from the bottom-right corner (1104×840 → 1504×910,
  `w4-float-resized.png`), Super+T back onto its cell (`w4-float-back.png`, same cell and size).
- Super+F on an island kitty (`w4-fullscreen.png`, window = output rect), Super+Tab to another
  island and back (`w4-fs-away.png`, `w4-fs-back.png`: lands exactly on it again), map open with
  the fullscreen window scaled (`w4-fs-map.png`), map closed: the same picture as before
  (`w4-fs-after-map.png`, 27 px differ: the cursor blink), Super+F off: back on its cell.
- `kitty --start-as=fullscreen`: placed fullscreen at once (`w4-client-fs.png`); closed: focus
  back on the island's latest window (`w4-fs-closed.png`). A floating window fullscreened and
  back: its float place and size again.
- Super+G: three windows as 2 + 1 tiles (`w4-grid.png`), Super+G back: the cells as before
  (`w4-grid-back.png`), map with both islands (`w4-map.png`).
- Super+drag of an island window onto the cell of another: they trade places, the camera follows
  (`w4-island-drag.png`).

## Measured (guest, 1600×900)

- Idle (3–4 kitty, panel closed, after 30 s quiet): 2.6 wakeups/s on islands, 2.3/s with a
  fullscreen window shown; 28.6 MB PSS; no Wayland traffic in 10 s (`WAYLAND_DEBUG=server`, a
  floating and a fullscreen window present). W2: 2.2/s, 34 MB: unchanged (winit host backend).
- Flights between three islands (one with a fullscreen window, one with only a floating window,
  one grid): 36–39 frames in 0.55 s; longest gap 16–17 ms in 10 of 12 flights, 18–19 ms in two,
  measured while the host had a load average of ~9 (other builds running).

## Not yet

- Full width (`window.fullscreen` mode maximized, Super+Shift+F) and keyboard resize binds
  (`window.resize` with x/y): no counterpart on islands yet.
- Super+arrows from a floating window do nothing (no cell to go from); Alt+Tab skips floating
  windows.
- The map's island cards don't grow around a fullscreen window (it overlaps the card's edge).
- luneod's island canvas (info column) doesn't know grid islands or floating windows yet (W3).
- Fullscreen on a chosen output, direct scanout, VRR, tearing: W5.
