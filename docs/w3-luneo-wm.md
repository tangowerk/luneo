# W3: world surfaces and the island canvas in luneo-wm

> History: world surfaces were removed from luneo-wm and luneod on 2026-12-25 (luneo_wm_v1 v36). This page describes what was built then.

W3 of B-133 (B-135) brings luneod's island canvas (info columns, notes, agent halos, lines, the
sky) to luneo-wm. On Hyprland the canvas was one layer surface per output that luneod repainted
whenever the picture moved, plus a flight overlay painting every frame. On luneo-wm each thing is
a luneod surface that luneo-wm places in the world: it moves with the camera exactly like the
windows (flights, the map, drags), and luneod draws it only when what it shows changes.
Policy and text stay in luneod; luneo-wm knows nothing about projects or agents.

## luneo_wm_v1 version 3

- `get_world_surface(new_id luneo_world_surface_v1, wl_surface)` gives a surface the role.
- `luneo_world_surface_v1`: `place(x, y)` (world px), `anchor(window, corner, dx, dy)` (follows the
  window's rectangle), `set_z(z)` (< 0 below the windows, >= 0 above), `set_tile(depth ‰)`
  (repeats over the output, parallax `depth/1000`, not scaled on the map), `set_alpha(‰)`.
  Place, z, tiling and alpha apply at once, without a commit.
- Size is the buffer's (or the viewport destination: soft surfaces draw at low resolution and
  luneo-wm scales them up). Pointer input inside the input region, no keyboard. Frame callbacks
  while in view; the preferred scale is sent with the role and on scale changes.

## luneo-wm (crates/wm/src/worldsurf.rs)

- Stacking, front to back: overlay/top layers, world surfaces z >= 0, windows, z < 0, (on the map
  the island cards), z <= -1000 ("sky"), bottom/background layers.
- At rest and in flights world surfaces are drawn at the output's integer place in the world, the
  same as the windows (the normal path now builds its element list itself once a world surface
  exists; without one it is Smithay's `render_output` as before). On the map they go through
  `map::to_screen` and are scaled like the windows. A fullscreen window at rest shows none.
- Tiles: one render id per copy (damage tracking needs distinct ids), ids of copies that left the
  view are dropped. Surfaces out of view make no elements.
- Input: `surface_under` asks world surfaces above the windows before them, those below after.

## luneod (crates/luneod/src/isleworld.rs)

- Scenes come from luneo-wm's windows as Hyprland-style clients (`isleworld::clients`, workspace =
  island id): `islecanvas::scene`, git, notes and `islelinks` work unchanged. `islecanvas::draw`
  was split into `draw_links`, `draw_halo`, `draw_column` (behaviour on Hyprland unchanged).
- Surfaces (introspect `.canvas.world`):
  - `col:<window>`: 340 px column anchored right of the window (GAP 24), z -1. The island's oldest
    tiled window carries name, git, "+ note", notes, list; an agent's window its state. A grid
    island gets one island column right of its grid (beside the top row's last tile; its tiles
    fill the view, so it is seen in flights and on the map). A floating window shows a column only
    for an agent, at z 0 (above the windows).
  - `halo:<window>`: the agent's glow, anchored around the window, quarter resolution, z -2.
    "needs you" breathes 8 times a second by `set_alpha` only (no repaint, no commit).
  - `lines:<island>`: origin and work lines among the island's windows, z -3.
  - `neb:<island>`: the island's nebula (1.9 × 2.8 screens around the island's centre, eighth
    resolution), z -1500.
  - `stars:0..2`: three tiled star layers with the shader's depths (0.06, 0.18, 0.45), tiles of
    ~1.0–1.2k px, the deepest one true black; z -2000…-1998.
- Clicks on "+ note" or a note open the editor (islenote, a layer surface) exactly over it: the
  column's world origin minus the camera at rest (`camera` event, now kept in `.wm`).
- Agent sessions find luneo-wm windows (address `0x<id>`), rescanned when windows come or go;
  origin lines on luneo-wm come from `isleworld::opened` after routing.
- Off on Hyprland: `islecanvas::changed`, `focused_key` and input hand over to isleworld only
  when luneod runs on luneo-wm.

## Test tooling

- `scripts/wm-isles.sh up|agents|clean`: island scene in the wm guest (kitty ×3 luneo, guppy,
  badline; fake sessions: island 1 works, island 2 waits; a note and a list).
- `scripts/wm-idle.sh [S]`: PSS, wakeups, CPU and luneod's surface commits of the guest luneod.
- `scripts/wm-guest.sh luneod`: restart only the guest luneod (windows stay).
- `luneo --json introspect | jq .canvas.world` (`surfaces`, `commits`, `moves`, `breathing`,
  `luneod_commits`).

## Measured (wm guest `b`, 1600×900)

- Idle, no agents, 30 s: 0 commits, 0.37 wakeups/s, 2 CPU ticks. With a waiting (breathing) and a
  working agent: 9.2 wakeups/s (8 alpha steps + detail checks), 2 commits in 30 s (the "1 min"
  text), no commit for the breathing.
- PSS of the guest luneod with 12 world surfaces: 34.6 MB (anon 9.0 MB, libLLVM+radv 9.6 MB);
  Hyprland guest luneod with its canvas (same scene, agents on): 37.1 MB (anon 10.9 MB,
  libLLVM+radv 9.8 MB).
- Flights between three islands (host load average 23–30 from other builds): longest gap
  19–26 ms with world surfaces, 17–23 ms with the guest luneod stopped (no world surfaces),
  interleaved rounds; a few 32 ms in both. Not conclusive under that load: measure again on a
  quiet host (target ≤ 17 ms).
- Recording of three flights and the map open/close (host `luneo-rec` of the guest output,
  319 frames): `scripts/frames.py odd`: 0 odd frames; columns, halos and notes move with their
  windows in every frame.

## Not yet

- Horizon chips (neighbouring islands, waiting agents out of view) on luneo-wm.
- A column beside a floating window the camera centres reaches past the screen edge (on Hyprland
  it was cut at the edge).
- The note editor opens only at rest (it uses the resting camera).
