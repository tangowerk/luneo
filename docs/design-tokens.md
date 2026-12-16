# luneo design tokens (M1)

Source of truth for the look. Mockup: `mockups/m1/index.html` (serve the folder, keys 1–3 switch
themes, Q W E R switch scenes). Every surface uses only these tokens; a theme is a full token set.

## Themes

Three built-in themes, **Ember** is the default. Since 2026-12-16 Ember keeps its colours but takes
Glass's shapes (font, sizes, radii, spacing, shadow, motion, fill selection, solid OSD track).

| Token | Ember (default) | Lunar | Glass |
|---|---|---|---|
| `font-ui` | Adwaita Sans | Adwaita Sans | Adwaita Sans |
| `font-num` | Adwaita Sans (tabular) | Adwaita Mono | Adwaita Sans (tabular) |
| `fs-body / small / large / label` | 14 / 12 / 22 / 11 px | 14 / 12 / 20 / 11 | 14 / 12 / 22 / 11 |
| `label-case` | none | none | none |
| `weight-strong` | 600 | 600 | 600 |
| `surface` | `#000000` | `#17181b` | `rgba(24,26,34,.58)` |
| `surface-2` | `#0e0e0e` | `#1e1f23` | `rgba(255,255,255,.06)` |
| `surface-hi` | `#1a1a1a` | `#2a2c31` | `rgba(255,255,255,.12)` |
| `line` / `line-strong` | `#2a2a2a` / `#3a3a3a` | `#2c2e33` / `#3b3e44` | white .09 / .16 |
| `text` / `muted` / `faint` | `#d8d2c6` / `#7d776c` / `#4a463f` | `#e6e6e3` / `#8d8f94` / `#55585e` | `#f2f3f7` / `#a4a9b6` / `#6b7080` |
| `accent` / `on-accent` | `#e68e0d` / `#000` | `#c9d3e6` / `#101114` | `#8fb0ff` / `#0c1020` |
| `active` (current workspace) | `#00f0ff` | `#ffffff` | `#ffffff` |
| `warn` / `ok` | `#d35f5f` / `#ffc107` | `#e5826b` / `#a7c4a0` | `#ff8a78` / `#8fe0b0` |
| `radius` / `radius-pill` | 16 / 999 px | 10 / 999 | 16 / 999 |
| `border` | 1 px | 1 px | 1 px |
| `shadow` | `0 12px 40px rgba(0,0,0,.35)` | `0 8px 28px rgba(0,0,0,.45)` | `0 12px 40px rgba(0,0,0,.35)` |
| `blur` | none | none | 28 px, saturate 140 % (Hyprland layer blur) |
| `pad` / `gap` | 14 / 10 px | 12 / 10 | 14 / 10 |
| `strip-inset` | 8 px (floating) | 8 px (floating) | 8 px (floating) |
| `win-border` / `win-radius` | 1 / 0 px | 1 / 10 | 2 / 14 |
| `win-active` / `win-inactive` | `#e68e0d` / `#2a2a2a` | `#8d97ab` / `#2c2e33` | accent .75 / white .08 |
| `motion` / `ease` | 200 ms ease-out | 160 ms ease-out | 200 ms ease-out |
| `enter-y` (slide on enter) | 10 px | 6 px | 10 px |

## Form tokens (beyond colour)

Themes differ in form, not only colour; these must be expressible per theme:
- `selection-style`: `edge` (2 px accent line, Ember) or `fill` (`surface-hi` background).
- `current-ws-style`: `underline` (Ember, 2 px `active`) or `fill`.
- `meter-fill`: `accent` (Ember) or `text`.
- `osd-track`: `segmented` (Ember, 10 px blocks, 2 px gaps) or `solid`.
- `strip-edge`: `flush` (Ember) or `floating`.
- Motion: stepped (no interpolation, a few repaints) or eased. Never idle animation; ≤ 250 ms.

## Surfaces

- **Info panel** (one unit): top strip (workspaces left, clock centre, load meters C/R/G + VPN +
  network + battery right) and a right column under it ("Needs you": waiting agents, recording …;
  then notifications, "Clear all"). Triggers: with the palette, hold Super, own hotkey, hot corners
  top-left and top-right.
- **Marker**: closed state, top-right corner, only while something is pending (dots in `accent` /
  `warn`, count of notifications).
- **Incoming toast**: new notification shown a few seconds at the column's spot, then only in the
  panel; urgent ones (call, agent asks) stay.
- **Palette**: centred, top at ~22 %, 640 px; sections Suggested (AI, with "undoable"), Actions,
  Windows, Settings; footer with keys.
- **OSD**: bottom centre, 300 px. **Undo toast**: bottom centre above the OSD.
- **Window identity pill**: on demand, top-left inside the window (process, cwd, agent state).
