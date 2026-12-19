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
  app closes, the view shows the app used before.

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

## Testing
`WM_ENV=LUNEO_WM_SPLIT=2 scripts/wm-guest.sh start 2400x900` (two monitors; Super+Ctrl+Alt+O
unplugs/replugs the second), then `luneo-wm msg key 'SUPER + 2'`, `msg state` (apps, hidden,
views).
