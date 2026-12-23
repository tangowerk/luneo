# M10: cutover gaps

Closes the binds and features lost with the switch from Omarchy (SPEC 2026-12-04).

## Panel side column
- New layer surface `Role::Side`, namespace `luneo-panel`, left of the column (same width
  380, 8 px gap), mapped and animated together with strip and column (`panel_frame`).
- **Minimized** (only when something is minimized): rows with a 112×70 snapshot, app icon,
  title and "class · from ws N". The snapshot is a window grab taken right after the move
  (hidden windows still deliver frames), cut to 16:10 from the top left (a centred crop of a
  wide window shows only empty middle) and kept as a raw image (≤ 240 px wide).
  Enter/click restores to the current workspace, Delete closes the window.
- **Lookup**: `j/binds` at every panel open, described binds only, grouped by keywords
  (Apps, luneo, Windows, Workspaces, Capture, Media and hardware, Other) plus palette
  prefixes and capture overlay keys. Fills the column to the screen limit, scrolls with
  wheel / ↑↓ / PgUp/PgDn, "↓ N more" footer. Typing filters (match highlighted).
- Keys: ← from the column (or any typed letter) moves the focus into the side column, →
  back. Enter on a bind closes the panel and replays the combination through luneo's
  virtual keyboard after 120 ms (`control::press_combo`).
- Hyprland reports binds on `code:N` keys with an empty key: numbered ones ("Switch to
  workspace 1…10") are merged into one row with "1…0", others are left out.

## Actions and CLI
| Action | CLI | Class |
|---|---|---|
| `window.minimize` / `window.restore` | `luneo minimize` / `restore` | reversible (each other's inverse) |
| `window.close_all` | `luneo close-all`, menu "Close all windows" | irreversible (second Enter) |
| `app.run` (`focus` regex, `here`) | `luneo launch [--focus RE] [--here] -- CMD` | nothing to undo |
| `display.kbd_backlight` | `luneo kbd [cycle\|+\|-\|N]` | reversible |
| `audio.output` `name = "next"` | `luneo output next` | reversible, text OSD |
| `display.brightness` value 100 / 1 | `luneo brightness max\|min` | reversible |

- Minimized windows live on `special:luneo-min`; Hyprland is the source of truth, so after
  a luneod restart they are found again (icon instead of snapshot).
- `--here`: if a terminal (foot, alacritty, kitty, ghostty, wezterm, …) has the focus, the
  newest leaf process below it gives the directory (`/proc/*/stat` parents, `/proc/<pid>/cwd`);
  else the home directory. The command runs as `cd DIR && exec CMD`; uwsm-app puts the
  terminal itself in `/`, its shell keeps DIR.
- Keyboard backlight: first `/sys/class/leds/*kbd_backlight*`, levels of the device, set via
  logind `SetBrightness("leds", …)`. `LUNEO_LEDS_DIR` (test) writes the file directly.
  the author's X13 has none; tested against a fake directory.

## The author's config (backups `*.luneo-bak-20261204-150416`)
- `helpers.lua`: terminal and "File manager (cwd)" through `luneo launch --here`; binds with
  `focus` (Obsidian, Music TUI, WhatsApp, Google Messages/Photos/Maps) through
  `luneo launch --focus` (Chrome app windows match `^chrome-<host>__`, TUIs `^TUI\.<name>$`).
- `bindings/utilities.lua`: Super+M minimize, Ctrl+Alt+Del opens the menu on "Close all".
- `bindings/media.lua`: Shift+brightness max/min, Shift+Mute next output, XF86Kbd* keys.
- `scripts/dev-binds.sh` (installed as binds.sh) now gives its runtime binds descriptions,
  so they show in the lookup.
