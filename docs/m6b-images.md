# M6b: images in the renderer (2026-12-02)

App icons and notification images for the info panel, the toasts and the palette.

## Pieces
- **Renderer** (`crates/render`): real textures in one bindless descriptor array (1024 combined
  image samplers, partially bound, update-after-bind; Vulkan 1.2 descriptor indexing) next to
  the buffer-device-address data of shapes and text. Instance kind 3 samples `tex[slot]` with
  a rounded-box SDF mask (round avatars, rounded previews). Each image is uploaded at exactly
  the physical pixel size it is drawn at (one staging buffer and one submit per frame's batch;
  later frames on the same queue sample it). Every submit signals a global timeline; freed
  textures, staging buffers and command buffers are destroyed once the GPU passed their submit,
  and their slot returns then. API: `Canvas::image(x, y, w, h, radius, key) -> bool` (false:
  not there yet, noted in `take_missing`), `put_image`, `drop_image`, `trim_images` (LRU).
- **Loader** (`luneod/src/images.rs`): registry key → source (themed icon, file, raw pixels)
  and fit (contain for icons, cover for images). A worker thread decodes PNG (`png`), JPEG
  (`zune-jpeg`) and SVG (`resvg`, no text/fonts), premultiplies and scales to the box (box
  halving, then bicubic). Results come back over a calloop channel; arrivals within 30 ms share
  one repaint. Failed keys are remembered (no retry loop). GPU budget 16 MB, LRU.
- **Icon theme**: freedesktop lookup over the theme chain (gsettings `icon-theme`, else GTK
  settings.ini, else hicolor; `theme.icon_theme` overrides), closest directory size with
  enlarging penalised, then `/usr/share/pixmaps`. Re-read when `~/.config/dconf/user` changed
  (checked on palette open). The author's machine: Yaru-red → Yaru → hicolor.
- **Notifications**: app icon from `app_icon` (name, path, file:// URI), else the
  `desktop-entry` hint's or the app name's desktop file `Icon=`, else a letter monogram.
  Content image from `image-data` / `image_data` / `image-path` / `image_path` / `icon_data`:
  sources ≤ 128 px or square become a round avatar in place of the app icon (app icon as a
  badge), others a full-width preview under the text (≤ 160 px high, centre-cropped) in toast
  and panel alike. Only local files; > 32 MB, > 8192 px, undecodable or remote: no image.
  Raw pixels are shrunk to ≤ 1024 px on arrival and freed with their notification.
- **Palette**: icon column for every row; apps from `Icon=`, windows via class → desktop entry
  (id, `StartupWMClass`, last id component, name) else the class as icon name; other kinds
  keep a glyph from the icon font.
- **Introspection / tests**: `introspect.images` (theme, held, bytes, raw, failed, pending);
  `panel.snapshot query=…` also renders the palette list offscreen; 15 image cases in
  `scripts/notify-matrix.sh` (51/51).

## Measurements (installed release build, the author's two monitors)
| | value |
|---|---|
| PSS, palette + panel open with images (Hyprland connected) | 22.7 MB |
| PSS growth: first toast without image / all test images on top | +2.3 MB / +1.6 MB |
| own idle wakeups (no Hyprland events), image worker parked | 0.10 /s |
| palette paint per keystroke, icons cold / warm | 0.45 ms / 0.26 ms avg, max 2.6 ms |
| image memory for 12 icons + 1 preview | 230 KB |

Found while measuring: the first version repainted Column and then Palette for an image
arrival, but the panel frame already paints the palette, so the second frame came 0 ms later
and waited the full 100 ms for Hyprland's buffer release. Now one repaint per surface.

## Open
- `camera-photo` (Omasnap) exists only in Adwaita/HighContrast, which Yaru doesn't inherit:
  monogram per spec. GTK's own fallbacks may differ (verify).
- Snapshots (`panel.snapshot`) leave PSS a few MB higher (readback buffers); test path only.
- The leak report at device destruction (render targets of live surfaces) predates M6b.
