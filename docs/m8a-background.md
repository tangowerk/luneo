# M8a – background, theme model, pickers

## Background
- `crates/luneod/src/background.rs`: one `Role::Background(output)` layer surface per Wayland
  output (background layer, anchored on all edges, no input). Same source on every output,
  decoded by the image worker at each output's physical size (cover). Commits happen only on
  configure, scale change and during a crossfade.
- Change: the new source is requested for every output; the old one stays on screen until all
  are decoded, then a ~400 ms ease-out crossfade (25 ms frames: closer frames wait for
  Hyprland's late buffer release). Afterwards the old textures are dropped.
- Background textures are pinned (`Renderer::pin_image`): they don't count against the 16 MB
  icon budget and are never trimmed. A 3440×1440 + 1920×1200 pair is 29 MB of device memory.
- Procedural backdrop: shader kind 4 (`quad.frag` `backdrop()`): vertical gradient, a soft
  accent glow above the centre, three octaves of value noise, grain against banding. Used by
  Lunar and Glass, and as the fallback when a file fails to load.
- The worker calls `malloc_trim(0)` after decoding images ≥ 1 MP.

## Theme model
- `crates/luneod/src/themes.rs`: theme roots `$XDG_CONFIG_HOME/luneo/themes`, then
  `luneo/themes` in the XDG data dirs (`scripts/install-user.sh` installs
  `assets/themes/*/backgrounds` to `~/.local/share/luneo/themes`).
- User theme: `<root>/<name>/theme.toml` (`base`, `background`, tokens) + `backgrounds/`.
  A directory named like a built-in theme only adds backgrounds (its theme.toml may set
  `background`).
- Background of a theme: last pick (`$XDG_STATE_HOME/luneo/backgrounds.json`) → theme.toml
  `background` (built-ins: Ember `city.jpg`, Lunar/Glass `procedural`) → first image →
  procedural. `[background] path` overrides all themes; picking in the palette unsets it.
- `App.theme_id` is the name of the theme shown (config, or the palette's preview);
  luneo-lock gets base + theme.toml tokens + overrides.

## Pickers
- `palette.show|toggle mode=themes|backgrounds` (`luneo palette themes|backgrounds`), binds
  Super+Ctrl+T / Super+Shift+Ctrl+Space and Super+Ctrl+Space / Super+Ctrl+W.
- List on the left (250 px), preview on the right (16:10 cover + theme swatches). Selection
  previews live (theme: whole theme incl. its background; background: crossfade), Enter applies,
  Esc reverts. `panel.snapshot` also renders `palette-themes-*.pam` and `palette-backgrounds-*.pam`.

## Ember backgrounds
Generated on the Spark with Z-Image Turbo (Apache-2.0 model) at 2048×880, purple/blue hues
shifted to orange, Lanczos-upscaled and centre-cropped to 3440×1440 (label `luneo/ember-wall/v1..4`
on the Spark; the author picked v1 "city" as default and asked to ship all four).
2026-12-10: eight more (cyberpunk / Blade Runner / AI: alley, core, eye, hologram, neural, pyramid,
rain, replicant), same model at 2048×864 with the palette in the prompt (matte black, charcoal,
burnt orange #e68e0d, amber, cream; no blue/purple), remaining hues 150–340° pulled to 36° with
reduced saturation, Lanczos to 3440 wide and centre-cropped to 1440 (labels
`luneo/ember-wall/cyber-*`). The author picked these 8 of 15.

## Numbers
luneod 25.9 MB PSS right after start with the background on both monitors (29 MB textures in
device memory, not in PSS). Full M8 measurement at the end of M8e.
