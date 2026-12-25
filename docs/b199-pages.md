# B-199 step 2b: luneo apps

Every page of the old panel is a **luneo app**: Setup, Audio, Network, Bluetooth, Music, Chats,
Themes and Keys each open as an xdg toplevel of luneod (app id `luneo-page-<name>`).
luneo-wm treats them like any app: a place in the app list (glyph and name, e.g. "Setup"), shown
in the app area, Super+W closes them, Super+1–9 and the app list fetch them. A luneo app is in the
list only while it is open.

## Opening and closing
- From the panel's search ("setup", "audio" …), the status line's chips (audio, network,
  Bluetooth, music), hot corners, `luneo panel show <mode>` / MCP `panel:show`, a toast's Open
  (Chats). An open page is shown again (fetched to the asked monitor), never opened twice.
- `panel:toggle` with a page mode closes the page when it has the keyboard, else shows it.
- Esc at the page's top level closes it (a theme or background preview is put back first);
  Esc inside a sub list, a search or F1's key list goes back as before.
- The system menu (`menu`, Super+Esc) is the panel with its System box.
- Several pages can be open at once (2026-12-19); each keeps its own state (search, selection,
  scroll) while hidden. Visible pages stay live (levels, devices, messages).

## Mechanics (crates/luneod/src/pages.rs)
- Each page owns a `Palette`. The palette and card code work on `app.ui.pal.open`; a page's
  events, paints and change hooks run inside `pages::with`, which parks what `pal.open` holds (the
  panel's palette), puts the page's palette there and makes the page the card's host
  (`pages::host`: the surface painted to and hit-tested). Nested calls work (a page opening another).
- Pointer events reach a page through its surface (`crate::surface::Surface`, one per kind of surface, in the file of the module it
  belongs to), keys through `ui::key` by the keyboard focus.
- `card::refresh` from outside a page repaints the panel and every shown page; equal frames
  are dropped by the image pool's fingerprint (idle with Setup open: 1 context switch / 30 s).
- Hooks (`audio_changed`, `network_changed`, `bluetooth_changed`, `music_changed`,
  `whatsapp_changed`, `setup::monitors_changed`) run for their page too (`pages::also`).
- `panel:rows` and `ref` clicks use the panel when it shows, else the luneo app with the
  keyboard. A page's global position is the app area of the monitor showing it (luneod hears
  stage places relative to the app area's centre).
- `luneo introspect` `.ui.pages`: open pages, shown, keyboard, size.

## Removed with 2b
- The old dashboard card (search + status line + workspaces + agents + notifications over the
  windows). The pickers (emoji, clipboard, folder) are a plain card over the focused app: search,
  list, footer (popups since 2c: docs/b199-popups.md).
- `[desktop] frame` (the frame is always there) and `[panel] window_previews` (the panel's
  tiles always show pictures); both are retired keys.
- The Claude usage gauges lived in the old card's status line: they are in the Agents window now.

## Not yet
- Music is a window of its own since 2026-12-23 (`docs/b100-music.md`), like Printers.
- Pages open at a default size of 1200×800 until luneo-wm's configure (stage: the app area).
