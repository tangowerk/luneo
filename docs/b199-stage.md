# B-199 step 1b: the stage

luneo-wm's workspaces, layouts (master, grid, dwindle, columns) and the map are gone. Every main
window is an **app**; every monitor shows one app, or two side by side (dual view). All apps form one
list shared by every monitor (`crates/wm/src/stage.rs`).

## Model
- **Apps** keep a fixed place in the list. luneod tells luneo-wm each app's identity
  (`set_app_key`: `dir:<folder>` for a terminal, `app:<app id>` otherwise); luneo-wm remembers the
  order of identities in `$XDG_STATE_HOME/luneo/app-places`, so a returning app gets its old place.
  A new terminal's identity is sent once its shell had time to start (2.5 s), so a passing folder
  takes no place.
- **Views**: one per monitor. A view shows one app, or two (dual) with a divider ratio of its own
  (0.2…0.8). A monitor that comes back gets a view showing the app used last there, else the app
  used last; a monitor that goes away hides its apps (the focused one moves to the active monitor).
- **Hidden apps** are not drawn, unmapped and get xdg `suspended` (sound keeps playing).
- **Dialogs** (a parent, or X11 transient/dialog type) float centred over their app until moved,
  move along with it and hide with it. A dialog whose app closes becomes a floating app.
- **Floating** apps (Super+T, rules, fixed-size windows) stay floating over their view.
- A new app shows on the active monitor (in place of the app there; beside it in dual view). When an
  app closes, the view shows the app used before (one shown on that monitor last first).
- Nothing rotates through the monitors (KC 2026-12-19): an app fetched from another monitor leaves
  that monitor showing its own last app (one shown there last), else nothing (the luneo surface);
  the app it replaced here stays hidden, it never moves over.

## Keys (built-ins)
Super+1–9 app in place n (fetched to this monitor) · Super+Shift+1–9 beside the focused app ·
Super+Tab the app used before · Super+Shift+Tab the app before in the list · Alt+Tab apps by use ·
Super+←/→ halves (in dual), else the next/previous monitor's app · Super+Shift+←/→ swap halves ·
Super+D dual on/off · Super+−/+ ratio · Super+F fullscreen · Super+T float. Gone: Super+L layout,
Super+^ map.

## Protocol (luneo_wm_v1 v28)
- `workspace` events now describe each monitor's view (slot 1, layout `stage` or `dual`); a
  window's workspace is the view showing it, 0 when hidden; flag 128 = hidden (minimized is no
  longer sent). Kept for compatibility until step 1c.
- New event `apps` (window ids in place order); requests `show_app(window, output, beside)`,
  `set_dual`, `set_app_key`, `move_place`. `move_window`, `name_workspace`, `set_layout`, `map` do
  nothing.
- `luneo-wm msg`: `show-app ID [OUTPUT] [beside]`, `dual [0|1|2]`, `app-key ID KEY`, `place ID N`;
  `state` lists `apps` and each window's `hidden`.

## Frame
The app list follows luneo-wm's order; a click shows the app on the monitor whose list was clicked
(fetched from another monitor or brought back when hidden).

## Step 1c: keys, actions, notes
- **Super alone** (tapped within 0.6 s, no other key, click or wheel in between) opens the panel (since step 2a the start page, docs/b199-start.md)
  inside the frame's card area; the status line and the app list stay visible. **Super+wheel**
  switches to the next/previous app. luneo-wm runs a bind on the bare Super keysym on release
  (`tap_bind`); `assets/binds.toml` lost the workspace, layout, map and minimize binds (107 → 62).
- **Actions** (CLI `luneo app …`, MCP group `app`): `app.list` (apps in place order, views per
  monitor), `app.show` (address or place; on a monitor; `beside` for dual), `app.dual`, `app.ratio`
  (0.2–0.8), `app.swap`, `app.place`, `app.monitor` (a name or left/right/up/down), `app.note`,
  `app.unnote`, `app.checklist`. The `workspace.*` actions, `window.move/swap/grow/minimize/restore`
  and `luneo workspace|minimize|restore` are gone. The panel's AI is offered list, show, dual,
  monitor (plus find, launch, run, open).
- **Notes** hang on an app's identity: a terminal's project folder (`~/…`) or `app:<id>`. Notes
  stored under old workspace names (`#<id>`, plain names) move once to the key `archive`. In the
  frame's app list, an entry with notes shows a mark with their count; the focused app's entry
  unfolds up to three notes, its checklist (up to five items) and "+ note" ("N more in search").
  A click on a note or "+ note" opens the editor at that spot (Ctrl+Enter keeps, Esc drops).
- **Gone in luneod**: window headers (`[desktop] window_header` retired; `[look] header` no longer does
  anything: luneo-wm draws a grip and keeps room only for a header surface luneod places), the map card, minimize and the folder binding of workspaces. The panel's
  overview box "Apps" shows each monitor's view and the hidden apps; a click shows a hidden app.
  The file chooser's first block lists the project folders of open apps.
- luneo-wm sends a `window` event when a shown app moves to another view (its visibility doesn't
  change, so before only `apps` went out and clients kept the old view).

## Testing
`WM_ENV=LUNEO_WM_SPLIT=2 scripts/wm-guest.sh start 2400x900` (two monitors; Super+Ctrl+Alt+O
unplugs/replugs the second), then `luneo-wm msg key 'SUPER + 2'`, `msg state` (apps, hidden,
views). `luneo app list` shows luneod's picture of the same; `luneo app show 2 LUNEO-2 --beside`,
`luneo app monitor 0x3 left`.
