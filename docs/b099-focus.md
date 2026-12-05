# B-099 – focus effects (2026-12-05)

KC: inactive windows black and white, the window that gets the focus flashes briefly; all
configurable in luneo.

- `[focus]`: `gray` and `dark` (percent), `flash`, `flash_pct`, `flash_ms`. Default (KC's choice,
  2026-12-05): grey 100 %, not darker, flash on at 20 % for 100 ms. Setup → Desktop → Focus.
- Grey / darker: Hyprland has no per-window colour filter, but loads
  `~/.config/hypr/shaders/surface.frag` instead of its built-in window shader — only on
  `hyprctl reloadshaders` (a config reload doesn't). luneo patches the installed Hyprland's
  source (`/usr/include/hyprland/src/render/shaders/surface.frag.inc`): the `tint` line (dim of
  inactive windows) becomes a mix towards luma plus optional darkening. luneo sets
  `decoration.dim_inactive = true` and `dim_strength = 0.5`; the shader reads how far a window's
  dim animation is from `(1 - tint) / 0.5`, so Hyprland's fadeDim animates the change smoothly.
  Values are baked into the shader (a change rewrites it and reloads shaders). A source without
  the tint line → no file, error in introspect `.focus.error`. A surface.frag that isn't luneo's
  (no marker line) is left alone.
- Flash: on `activewindowv2` with a new address, a tiny layer surface (namespace `luneo_flash`,
  overlay, no input) covers the window's rectangle at `flash_pct` white, unmapped after
  `flash_ms`; Hyprland fades it in and out (layer rule `luneo-flash`).
- Checked live 2026-12-05: after `reloadshaders` inactive windows (kitty, a C64 emulator) turned
  grey, the focused one kept its colours. The flash needs a real focus change (KC).
