# R4: the map (2026-12-16, B-177)

> History: the map was removed from luneo-wm and luneod on 2026-12-25 (luneo_wm_v1 v36). This page describes what was built then.

Super+^ (`workspace.map`, `luneo-wm msg map 0|1|2`) opens the map at once on every monitor: each
shows its nine workspaces as a 3×3 grid of cards (1 2 3 / 4 5 6 / 7 8 9), empty ones too, every
window drawn live in its card. No zoom, no flight, no panning: the cameras stay where they were.
The panel's workspace overview (M11b) is unchanged.

## Using it
- Pointer: the card under it is selected (accent outline). A click on a window lands on it (its
  monitor shows its workspace, it gets the focus); a click on a card or its label shows that
  workspace; a click beside the cards closes the map.
- Drag a window onto another card, also over the edge onto the other monitor's grid: it moves
  to that workspace; let go over a tile and it takes that tile's place (on its own workspace the
  two trade places). The target card is tinted while dragging. Floating windows move as well.
- Keys: arrows (or h j k l) move the selection, at the edge of a grid on to the monitor that
  way; Enter/Space shows the selected workspace; 1–9 the active monitor's workspace; Esc or ^
  closes.
- Workspaces of an unplugged monitor (guests) follow the nine in a fourth row. Plugging,
  unplugging or resizing a monitor closes the map.

## How it is split
- luneo-wm (`crates/wm/src/map.rs`): the grid (`grid`: three columns, MARGIN 56, GAP 28, LABEL
  30 px above each card, card in the work area's aspect, centred), hit tests, drag and drop, keys.
  `backend::map_elements` draws per output: top layers, the carried window, each card's windows
  scaled and cut to the card (`CropRenderElement<RescaleRenderElement<Clip>>`, headers and
  rounded corners included), then bottom layers. Frame callbacks: each monitor paces the windows
  of its own workspaces (`map::shows`). The pointer may cross monitors while the map is open.
- luneo_wm_v1 v20 `map_card(output, workspace, x, y, w, h, flags)` (flags 1 selected, 2 shown,
  4 drop target), sent for every card when the map opens and whenever a card changes, then done;
  `map_state` now carries its own done. luneod binds exactly v20.
- luneod (`crates/luneod/src/mapview.rs`): a bottom-layer surface per monitor while the map is
  open (no input, no keyboard): a dim veil over the background, a plate under each card, the
  number (accent when shown) and what is on it above (the workspace's name, else the folders of
  its windows' bars, else app names; at most three), the window count, the selection outline and
  the drop tint. Painted when a card or the windows change; unmapped when the map closes.
  `luneo --json introspect | jq .map` (outputs, paints, cards).
- Without luneod luneo-wm draws plain plates itself.

## Measured (guest, two 1200×900 outputs)
- luneod PSS unchanged with the map open; luneod and luneo-wm stay idle while the map is open
  and nothing moves (luneod 18 context switches in 5 s, luneo-wm 2 CPU ticks in 5 s, debug
  build); nothing runs while it is closed.
