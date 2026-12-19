# B-199 step 2c: popups, no wallpaper

## Popups
- The pickers (emoji, clipboard history, folder choice) are a small card (760×540 logical, clipped
  on smaller app areas) centred over the focused app. No darkening: the catcher under it is
  transparent and only takes clicks beside the popup, which close it.
- A popup holds the keyboard until a choice or Esc; the choice goes to the app below (emoji and
  clipboard paste into it), then the popup is gone.
- Retired keys: `[panel] dim_pct` (nothing darkens), `[panel] shared` (a popup always holds the
  keyboard; a click beside it closes it). Setup lost both rows.

## No wallpaper
- KC 2026-12-19: there is no classic background any more; the space shows apps, luneo apps and
  the start page. Themes stay (looked at again later).
- `background.rs` draws one luneo surface per output, flat in the frame's colour (KC: the luneo
  frame covers the whole screen, apps have their place inside it; a first gradient with an accent
  glow still read as a wallpaper). A theme switch crossfades (`[background] fade_ms`, default
  400); otherwise nothing is committed.
- Removed: the Backgrounds picker/app (`luneo panel backgrounds`, Super+Ctrl+W), image loading
  for backgrounds, the per-theme pick. The Themes app previews each theme as its luneo surface.
- Retired keys: `[background] path`, `[background] enabled`.
- Left for the themes rework: `themes.rs` still reads a theme's `background` field and
  `backgrounds/` folders (shipped Ember images, packaging); nothing shows them.
