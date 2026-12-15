# B-127: islands spike (2026-12-12)

> History: this describes a Hyprland path that was removed in W9 (2026-12); luneo now runs on its
> own compositor, luneo-wm.

Question: can luneo build "islands" (one strip of windows per project, a zoomable map, flights
between islands) on Hyprland 0.57, smooth, without a plugin or an own compositor?
Mockup: `mockups/canvas` (local). Spike code: branch `spike-islands` (`spike/islands/strip.lua`,
`crates/luneod/src/fly.rs`, `Canvas::image_scaled`). All measured in the guest (60 Hz headless
output, implicit sync).

## Strip layout

A Hyprland Lua layout (`hl.layout.register`) places the windows side by side at full height; the
focused one is centred at 16:9, the others narrower; windows beyond the monitor are simply placed
outside it (negative or large x), Hyprland accepts that. Re-centring on focus: the provider's
`layout_msg` plus `hl.on("window.active", …)` sending `hl.dsp.layout("center")`.

- Re-centring is animated by Hyprland's own window animation: ~34 frames at exactly 16 ms per
  focus change, no frame missed (luneo-rec, VFR packet times).
- Hyprland's directional focus (`hl.dsp.focus({ direction = … })`) does not move to the partly
  visible neighbours; focus by window works. luneo would drive navigation itself (it knows the
  order).
- Hyprland 0.57 also ships a built-in `scrolling` layout (column widths, centre/fit on focus,
  touchpad gestures). The Lua layout gives full control over widths (16:9 focus, peeking
  neighbours); worth comparing before building.
- Not checked yet: two monitors (DP-2 above eDP-1, a strip extends sideways only, so parked
  windows touch no other monitor); window pills of moving tiled windows (Hyprland has no move
  event, pills poll).

## Flight with hand-over

`luneo run spike.fly to=N`: grabs the windows of the current and the target workspace
(ext-image-copy-capture), shows a full-output overlay (`luneo-fly`, no input), flies out – across
– in (log-space zoom arc, 0.6 s) with the pictures scaled by the GPU, switches the real workspace
under the opaque overlay at 15 %, fades the overlay out over the last 90 ms.

- Grabbing 8 windows (1600x900 output): 107 ms. In real use pictures would be kept ready (taken
  when an island is left, refreshed in the background), not grabbed at the start.
- Overlay frames: p50 16 ms, p90 17 ms, max 22–23 ms (39–40 frames per flight).
- Hand-over: the last overlay frame lands exactly on the real windows (same geometry); the fade
  only adds what the pictures lack (wallpaper through translucent terminals, window pills). No
  jump, no flicker.
- Hyprland's own workspace slide runs hidden under the overlay.

## Problems found

1. A grab of a window that has never drawn (started on a hidden workspace) can wait forever: the
   first flight hung. Needs a time limit and a placeholder (icon + title).
2. One 42 ms and one 61 ms gap in the recording around the workspace switch: luneod calls
   Hyprland's socket synchronously from its loop. Dispatch from a thread (or before the overlay's
   next frame is due).
3. The overlay draws a plain dark world: the wallpaper (luneo draws it anyway) should be under
   each island plate, then the hand-over fade becomes invisible.
4. Downscaling uses the sampler's linear filter without mipmaps: fine down to ~0.3, a far map
   needs smaller pictures (or mipmaps).

## Verdict

Feasible on Hyprland without a plugin: strip and flight are smooth (60 Hz without drops), the
hand-over is clean. Next (B-128): islands = workspaces with the strip layout (or tuned
`scrolling`), luneo's own navigation keys, window → island by working directory; picture cache
and the fixes above before the map (B-129).
