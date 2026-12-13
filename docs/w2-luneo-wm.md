# W2: islands, camera, flights, map in luneo-wm

W2 of B-133 brings luneo's island desktop into luneo-wm itself and connects luneod to it through
a private Wayland protocol. Still nested (winit backend, one output).

## Islands and camera

- The world is a plane of islands (`crates/wm/src/isles.rs`, ported from `assets/hypr/isle.lua`):
  windows sit in grid cells, odd rows shifted half a cell, an info column beside them, a little
  jitter per window. Islands lie side by side, a sea of 0.6 × the screen width between them.
- The output is a camera onto that world (`camera.rs`): its position in Smithay's `Space` is the
  camera, so windows render live while the camera moves. A focus change flies there (eased; a hop
  inside an island 0.30 s, a flight between islands 0.55 s), frames on a fixed 60 Hz beat.
- A new window goes to the island of its parent (dialogs float centred over it), else to the
  current island; luneod then routes it (below).
- Keys of luneo-wm itself: Super+arrows go to the nearest window that way, Super+Shift+arrows swap,
  Super+Tab / Super+Shift+Tab next/previous island, Super+1…9 island N, Super+` the map,
  Ctrl+Alt+Enter a terminal, Super+Shift+Escape leaves luneo-wm.

## Map

Super+` zooms out to show every island (`map.rs`): the windows scaled live, a card behind each
island. A click on a window lands there; dragging a window drops it on the island under it (a lone
window let go on the sea stays where it was); dragging an island by its card places it freely,
named islands keep their place across restarts (`$XDG_STATE_HOME/luneo/wm-islands.tsv`); the sea
pans, the wheel zooms about the pointer. Arrows/Tab pick an island, Enter lands, Esc closes.

## luneo_wm_v1 (protocols/luneo-wm-v1.xml)

luneod's view of the desktop and its handles on it:

- Events: islands (id, name, order), windows (id, app_id, title, pid, island), their places in
  the world, closed windows, focus, the camera when at rest, flight statistics, map state,
  pressed bindings, `done` after each batch.
- Requests: focus/close/move a window, name an island, go (directions, next/prev, number, cycle),
  swap, map, the island cell size, key bindings (bind/unbind), `test_key` for tests.

luneod (`crates/luneod/src/wmc.rs`) keeps that state and on luneo-wm:

- routes new terminals to the island of their project (the same identity as islelinks: a terminal
  alone on an unnamed island names it, else it moves to the project's island), other windows to
  the island of the window that started them;
- registers luneo's key bindings: binds that run a luneo command or a program, plus the Hyprland
  dispatchers that mean something on islands (close, workspace numbers = island numbers, focus
  directions, next/previous, Alt+Tab cycles the island's windows);
- shows the islands in the panel's overview (click focuses, a dragged chip moves the window) and
  luneo-wm's windows in the panel search;
- window actions (`window.focus`, `window.close`, `window.move`, `workspace.focus`) work by luneo-wm
  window id (address `0x<id>`) and island.

## Test tooling

- `luneo-wm msg [--wait] state|watch|focus ID|close ID|move ID ISLAND|go T|swap D|map 0|1|2|size W H`
  prints or changes the state as JSON (`--wait`: until the camera comes to rest).
- Input like a person: `luneo-wm msg pointer X Y`, `click X Y [right|middle]`,
  `drag X1 Y1 X2 Y2 [MS]`, `scroll X Y DY` (zwlr_virtual_pointer_v1, implemented in `vptr.rs`), and
  `key 'SUPER + Tab'` (through luneo-wm's key handling, so its own keys and luneod's bindings
  fire; the virtual keyboard bypasses that).
- `scripts/wm-guest.sh` as in W1; the guest now has its own state directory.
- `LUNEO_WM_DEBUG=1` logs every frame and host event.

## Measured (guest, 1600×900)

- Flights: an island flight 37 frames in 0.55 s, longest gap 17 ms; a hop 20–22 frames in 0.30 s.
- Idle (3 kitty, panel closed, after 30 s quiet): 2.2 wakeups/s, 34 MB PSS, no Wayland traffic:
  as in W1 (winit host backend).

## Fixed on the way

- A layer surface that unmapped with a null buffer and commits again without a buffer gets a new
  configure (luneod's panel opened only once).
- Clients that ask to be maximized before their first commit (Nautilus) were never placed: the
  early configure had marked them as configured.
- Menus get popup grabs: a click outside closes them.

## Not yet

- World surfaces (info columns, notes, chips as luneod surfaces in the world): W3.
- Floating/fullscreen/grid windows, interactive move and resize, their binds: done in W4 (docs/w4-luneo-wm.md).
- Several monitors (one camera each), DRM/KMS: W5.
