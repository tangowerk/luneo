# M11a – the panel (code: panel.rs)

Written when the panel was called card: today `card.rs` is `panel.rs`, `palette.rs` is `search.rs`, and the old `panel.rs` is `toasts.rs`, `draw.rs` and `hits.rs`.

Decisions: SPEC 2026-12-04 (layout redesign, M11 mockup layout A, M11a gaps). Built in one session together with
B-007 (cursor, paste at the cursor, match highlighting).

## What changed
One surface replaces the palette, the info panel (strip + column), the side column, the marker and the hot
corners: the panel on Super+Space (`luneo panel`). Hidden, luneo shows nothing but OSD, toasts and pills.

- `card.rs`: card state, geometry, open/close fade (alpha + offset), the dim catcher, the dashboard paint, areas
  and keys, snapshots. Size: fixed 1216×736 logical px on every output (eDP-1 as reference, 2026-12-04;
  clipped to W−64 × H−64 on smaller outputs): search, status line under it, main area + side column 400
  (feed, quick settings at the bottom). The three-column wide layout of M11a is gone.
- `palette.rs` is now the search and the modes of the panel: all, themes, backgrounds, clipboard, emoji, menu and
  the new `keys` (F1). Results carry match indices (nucleo) for highlighting. The input has a cursor
  (Left/Right, Ctrl = word, Home/End, Ctrl+E, Backspace/Delete at the cursor, Ctrl+U/W, Shift+Insert and
  clipboard paste at the cursor).
- Key binds (from `hyprctl j/binds`, described ones) are found in the normal search; Enter replays the bind
  through the virtual keyboard (`card::replay_bind`, 120 ms after closing). F1 / `luneo panel keys` lists all,
  Esc goes back to the previous mode.
- Empty query: workspace chips per monitor above the recent/frecency list (until M11b). Left column: the system
  menu toggles as tiles (DND, stay awake, nightlight, audio output) until M11c. Right column: needs and
  notifications (Clear all, +N more), media row when a player is active.
- Keyboard areas: Up at the top of the list → workspace row; Left/Right on the dashboard → quick settings /
  notifications (narrow: Down past the feed reaches the tiles); Enter acts, Tab opens the item menu, Delete
  dismisses; typing jumps back to the search.
- `panel.rs` keeps toasts, status meters (`paint_status`), the feed (`paint_feed`) and the media row.
- Removed: `side.rs`, strip/column/marker/corner roles, `sync_corners`, `[panel] hot_corners`.

## Rename (hard, no aliases)
CLI `luneo palette …` → `luneo panel [toggle|show|hide] [MODE] [QUERY…]`; actions `palette.*` → `panel.show`,
`panel.toggle`, `panel.hide`, `panel.type`, `panel.snapshot`; MCP `palette_show` → `panel_show`.
`desktop_state` reports `ui.panel` and `ui.search` (mode, query, cursor, area, results). The author's
`~/.config/hypr/luneo/bindings/utilities.lua` (backup `*.luneo-bak-20261204-174149`) and `scripts/dev-binds.sh`
switched.

## Measured (installed release build, DP-2)
| | value |
|---|---|
| PSS closed after start | 18.0 MB |
| PSS open | 22.4 MB (21.8 without Hyprland events) |
| own idle wakeups closed (`HYPRLAND_INSTANCE_SIGNATURE=`) | 0.05–0.15/s |
| wakeups open | ~5.5/s (clock + load ticks, frames) |
| first frame | 17–24 ms (DP-2), 20 ms (eDP-1) |

## Deviations
- No 98 → 100 % scale on open: the renderer has no scale transform; the panel fades and slides instead.
- The notification `r` reply shortcut is gone (typing goes to the search); reply via Tab menu or the button.
- Results have no group headers yet; the kind tag at the right names the group.
- Minimized windows have no own section until M11b; they are found as windows (Enter restores).

## Tests
`luneo run panel.snapshot dir=/tmp/x ['query="…"']` writes `card-{dash,narrow,query,themes,backgrounds,
clipboard,emoji,menu,keys}-<theme>.pam`. Live checks via `panel.type` (cursor editing, F1 + Esc back,
Right area + Delete dismisses a notification) and `panel.show output=eDP-1` (narrow layout).
