# W10c: tearing for fullscreen games

A fullscreen game that asks for tearing (`wp_tearing_control_v1` hint `async`; Mesa's Vulkan WSI sets
it for `VK_PRESENT_MODE_IMMEDIATE_KHR`, Xwayland for X11 games that present asynchronously) gets its
new frames on screen at once, with an asynchronous page flip, instead of at the next vblank. VRR stays
on. Code: `crates/wm/src/tear.rs`, wired into `udev.rs` (`tear_input`, `try_async`, `vblank`).

## How

Smithay 0.7's DrmCompositor only flips in sync, so async flips go past it: an atomic commit that sets
only the primary plane's `FB_ID`, flags `PAGE_FLIP_ASYNC | PAGE_FLIP_EVENT | NONBLOCK` (the kernel
allows no other property in an async commit). A frame goes async only when it is a *pure game frame*:

- the last vsynced frame (the base) scanned the game's buffer out on the primary plane;
- every other element (pointer, background, popups) has the same id, commit and geometry as in the
  base, the game's element has the same geometry and source rectangle and a new commit;
- the new buffer is a dmabuf with the base buffer's format, modifier and size;
- `[games] tearing` (default on), the window rule (`tearing`), the output (`LUNEO_WM_OUTPUTS`
  `tearing=off`) allow it, the screen isn't locked, and with `vrr = "fullscreen"` VRR is already on.

Everything else (pointer moved, toast, Super+Tab, map) is a normal vsynced frame, which becomes the
new base. The async flip's page-flip event arrives as the output's vblank; the DrmCompositor queued
nothing then and is not told. Its idea of the screen is stale afterwards, so the first vsynced frame
after async ones calls `reset_state` (a full commit), and the last async framebuffer lives until that
frame is on screen (removing a scanned-out framebuffer would switch the plane off). Each async
framebuffer holds its client buffer until the next flip replaced it. A refused commit falls back to a
vsynced frame; after three refusals the window gets no more async flips until it leaves fullscreen.

Presentation feedback of async frames: `HwClock | HwCompletion | ZeroCopy`, no `Vsync`.

## Settings

- Setup → Game mode → "Tearing when a game asks" (`[games] tearing`, luneod's section; luneo-wm reads this
  one key, wmconf `Games`).
- Setup → luneo-wm → Window rules → "Tearing" (`[[window_rule]] tearing = true|false`).

## Tested

- Unit tests: pure-frame comparison, base/kind/allowed checks, refusal and its reset (tear.rs);
  wmconf `[games]` with luneod's keys and the rule key.
- Guest (winit, no DRM): Setup row on/off/default writes `[games] tearing`, luneo-wm reloads it; rule
  form Tearing row saves `tearing = false`, luneo-wm reloads it.
- The author's laptop (Radeon 860M, Linux 7.3): `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` = 1.
- Not yet: the async path on real hardware (needs the author's `luneo restart-wm`). Check with
  `scripts/install-user.sh --wm-stats`: the `stats` line counts `tear=` per 10 s; the log says
  `async page flips (tearing) supported` at start and `tearing DP-2: …` on a refused commit.
  Test game: `vkcube --present_mode 0` fullscreen (IMMEDIATE), or a Proton game with vsync off.
