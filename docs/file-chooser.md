# File chooser (B-173, 2026-12-16)

luneod answers `org.freedesktop.impl.portal.FileChooser` (OpenFile, SaveFile, SaveFiles) with its
own dialog. The portal backend is always luneo's while luneod runs on luneo-wm
(`contrib/portal/luneo.portal`, `luneo-portals.conf`); there is no fallback to GTK's dialog.
Code: `crates/luneod/src/filechooser/` (model, view, preview, recent), the D-Bus side in
`capture/portal.rs`.

## Who uses it
- Apps that always go through the portal: Chrome/Electron, Firefox, GTK 4 file dialogs, Flatpaks.
- GTK 3: luneo's environment sets `GTK_USE_PORTAL=1` for everything luneod starts (Setup →
  Environment, `GTK_USE_PORTAL = false` turns it off).
- Qt: `QT_QPA_PLATFORMTHEME=xdgdesktopportal` (default in `[env]`); `gtk3` would open GTK 3's
  dialog inside the app even with `GTK_USE_PORTAL=1`.

## Where it opens
Over the window that asked, centred on its part of the monitor, as a layer surface that holds the
keyboard until it is answered (Esc cancels, the app's `Request.Close` closes it). The window comes
from the portal's `parent_window`:
- `wayland:<handle>`: the app exported its window with xdg-foreign (unstable v1 or v2). luneo-wm
  serves the exporters (`crates/wm/src/foreign.rs`) and reports each window's handles to luneod
  (`luneo_wm_v1` v16 `window_handle`; `luneo-wm msg state` lists them as `handles`).
- `x11:<hex id>`: an X window; luneo-wm reports every X window's id the same way.
- Anything else, or a handle luneo doesn't know: the focused window. A window off screen: the
  middle of the active monitor.

luneo-wm has no xdg-foreign importer: luneo's dialogs aren't xdg toplevels, and an importer would
let any client parent another client's window.

## Agents
Agents with access drive the dialog like a person (keys, clicks); its head then shows
"● <agent> is using the dialog" until the user's own input. `luneo introspect | jq .file_chooser`
shows the open dialog (`parent`, `agent`, rows, marks, preview).

## Testing
In the guest: `scripts/portal-test.py serve`, then `open|save` (or a GTK 3 app with
`GTK_USE_PORTAL=1`; `GDK_BACKEND=x11` for the X path) as a systemd-run unit; drive the dialog with
`scripts/guest-mcp.py 'keyboard:press {"keys":"Down"}'` (`luneo-wm msg key` doesn't reach luneod's
own surfaces).
