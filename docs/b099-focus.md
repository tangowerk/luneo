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

## On luneo-wm (B-152, 2026-12-16)

luneo-wm draws all of it from `[focus]` (it reads `gray`, `dark`, `flash`, `flash_pct`, `flash_ms`;
wmconf `Focus`, the section stays luneod's): one shader with the rounded corners (crates/wm look.rs).
KC's choices: fullscreen windows keep their colours (videos, games, direct scanout), the change is
instant (no fade), the flash stays. In colour is the focused window, else the last focused one (the
panel or another layer with the keyboard doesn't grey everything); giving the keyboard back to the same
window doesn't flash. Setup → Effects: grey (0/25/50/75/100 %), darker (0–50 %), flash on/off; flash
strength and time only in luneo.toml. luneod's flash layer surface (`luneo_flash`) is gone.
Guest-checked: inactive window black and white, focused in colour, flash (40 %, 4 s) on a focus change
and off afterwards, colours kept while the panel is open, no flash when it closes.
