# B-199 step 1a: luneo's frame

luneo is becoming the desktop (SPEC B-199): apps render inside luneo, framed by a column on the
left (until 2026-12-20 also a status line on top) (mockup `mockups/b199-frame`, variant D). Step 1a draws that
frame; step 1b replaced the workspaces with the stage (`docs/b199-stage.md`).

## What it shows
Since 2026-12-20 the frame is one column on the left (the status line on top was dropped: apps get
the full height; mockup `mockups/frame-no-top`). Top to bottom:
- **Clock and date** (click: panel); at their right the **agent session dots** in two rows, up to twelve, six in the narrow column (waiting ones
  first, "+" when there are more; click: Agents app). With the pointer on them their count stands in for the date.
- **Status chips**, symbols only: the System menu, volume, network, Bluetooth, battery, a browser download with its
  progress (click: that view), Notes, Copy and Paste (in the window with the keyboard). With the pointer on one its name and
  value stand in for the date.
- **Gauges** (`frame/gauges.rs`, since 2026-12-24): CPU, RAM and GPU; red from 85 %. Claude Code's subscription limits
  stand in the Agents window (one row per agent that reports some).
- **Notes** (`frame/fold.rs`): the Notes chip folds them out under the chips: the app in front first, then general ones
  (they belong to no app), then every other app's, with checklists. "New note" writes one, a click on a note edits it. A
  click beside it, or the pointer leaving the frame, folds it up.
- **Browser controls**: the website app in front has them as small symbols in the second line of its entry: back,
  forward, reload, bookmark, address (an open lock: not encrypted), and at the right its tabs (folded out under the
  entry; a tab dragged out of there lands in the list) or, with one tab, a new one. The narrow column keeps forward and
  bookmark in the fold. With the pointer on a symbol its name stands beside the clock.
- **App list** (244 px, 170 px on narrow monitors): every open app in its place (luneo-wm's order).
  The name is the app's identity: a terminal goes by the project folder it works in, other apps by
  their desktop entry name; the window title is the small line below (the narrow list shows it only
  when two apps share a name, or when an agent asks something: "needs you"). Windows shown on this
  monitor are highlighted, the focused one with an accent bar. A click shows the app on this
  monitor (step 1b); the wheel scrolls the list. Every entry has the same height; notes and tabs are a
  number on it.
- **Background apps** (`tray.rs`, below) follow the last entry of the app list; a long list scrolls above them.
- The agent control pill and the recording pill when they are on (their own surfaces, placed in the column; kept off
  a recorded monitor as before), a waiting question, the playing music with play/pause.
- **Notifications** (`frame/nots.rs`): what the panel's feed has and the waiting agents, at the very bottom, in a third
  of the column's height, scrolling by themselves. A click opens one, × or a right-click (`[notify] right_click`)
  removes it, the arrow unfolds a long text; quiet ones are one line. While a recording or a screen share runs only
  their number shows.
- **Screenshots and recordings** (`capture/kept.rs`) stay among the notifications, their picture over the whole width, until removed there: the
  newest 30, also over a restart of luneod (`$XDG_STATE_HOME/luneo/captures`), outside `[notify] max`. A click opens the
  file, the arrow unfolds the buttons (Copy, Edit, Text, Ask AI, Delete …). Removing a row keeps
  the file, "Delete" removes it. Pictures agents take for themselves aren't listed.
- A column lower than 600 px (a small network display) leaves notifications, music and status chips out, for the apps.
- **App tiles**: every icon is reduced to a one-colour glyph in the icon's own accent colour on a
  dark tile of that colour (`images::Fit::Glyph`); without an icon a monogram in the same style.

## Behaviour
- The column is a layer surface (namespace `luneo-frame`, layer top) with an exclusive zone: windows
  keep out of it. Toasts lie at the top right over the app.
- A real fullscreen window takes the frame away from its monitor (the app gets the whole monitor,
  B-199 Q7); it comes back when fullscreen ends. Agent test monitors get no frame.
- Drawn only when what it shows changes; the clock ticks once a minute. The gauges are read every 5 s (30 s
  while a game runs, not at all while the displays are off or the session is locked), and a value shows
  only when it moved by 3 points. `[panel] gauges = false` switches them off (Setup → Desktop).
- Always on since B-199 2b (`[desktop] frame` is retired; doctor names it as an old key).

## Testing
`luneo --json introspect | jq .frame` lists the surfaces and every app entry with its global
rectangle (click its centre with the MCP `mouse:click … "global": true`).

## Background apps (`tray.rs`, 2026-12-23)
- Programs without a window but with a tray icon show under the app list ("Background", four rows, "+ N more"). `[panel] background_apps`, Setup → Panel.
- luneod is watcher and host of StatusNotifierItem (`org.kde.StatusNotifierWatcher`) on a connection of its own; every call is asynchronous, so a hanging app holds nothing up.
- Click: `Activate`; an app without it (libappindicator) shows its menu instead. Right-click: its menu (`com.canonical.dbusmenu`), submenus replace the entries, drawn in the
  column. An app with a window has no row; its menu opens by a right-click on its entry in the app list.
- Name and icon: the desktop entry (by Id, program, title), else what the app says. Icon pixels only when there is no entry icon.
- The registered apps are kept in `$XDG_RUNTIME_DIR/luneo-tray-*.json`: Chromium based programs don't register again after a restart of luneod.
- Not covered: programs without any tray icon, and old X11 tray icons (XEmbed).

