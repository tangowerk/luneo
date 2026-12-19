# B-199 step 1a: luneo's frame

luneo is becoming the desktop (SPEC B-199): apps render inside luneo, framed by a status line on
top and the app list on the left (mockup `mockups/b199-frame`, variant D). Step 1a draws that
frame; step 1b replaced the workspaces with the stage (`docs/b199-stage.md`).

## What it shows
- **Status line** (40 px, every monitor): clock and date (click: panel), agent lanes with their
  state (click: panel), the playing music with play/pause (click on the title: music view), status
  chips for volume, network, Bluetooth, battery and the notification count (click: that view).
  Monitors narrower than 1600 logical px show volume, battery and notifications only, and the lanes
  as one icon.
- **App list** (244 px, 170 px on narrow monitors): a search field (opens the panel) and every open
  app in its place (luneo-wm's order). The name is the app's identity: a terminal goes by the
  project folder it works in, other apps by their desktop entry name; the window title is the small line below (the narrow
  list shows it only when two apps share a name, or when an agent asks something: "needs you").
  Windows shown on this monitor are highlighted, the focused one with an accent bar. A click
  shows the app on this monitor (step 1b); the wheel scrolls the list.
- **App tiles**: every icon is reduced to a one-colour glyph in the icon's own accent colour on a
  dark tile of that colour (`images::Fit::Glyph`); without an icon a monogram in the same style.

## Behaviour
- Both are layer surfaces (namespace `luneo-frame`, layer top) with an exclusive zone: windows keep
  out of them. The status line is created first, so it spans the whole width and the list starts
  below it (the compositor arranges zones in creation order).
- A real fullscreen window takes the frame away from its monitor (the app gets the whole monitor,
  B-199 Q7); it comes back when fullscreen ends. Agent test monitors get no frame.
- Drawn only when what it shows changes; the clock ticks once a minute (idle: ~8 wakeups per 30 s).
- Always on since B-199 2b (`[desktop] frame` is retired; doctor names it as an old key).

## Testing
`luneo --json introspect | jq .frame` lists the surfaces and every app entry with its global
rectangle (click its centre with the MCP `mouse:click … "global": true`).
