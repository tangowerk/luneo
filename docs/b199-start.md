# B-199 step 2a: the start page

The start page replaces the panel as luneo's entry (SPEC B-199 step 2). It is a **view**: it shows
in the **app area** of one monitor (inside the luneo frame: status line and app list stay), and the
apps that monitor showed are hidden until it closes.

## When it shows
- Super alone, Super+Space, `luneo panel` (and every panel mode except the pickers) on a monitor
  with the luneo frame.
- By itself when the active monitor's last app closes (or nothing runs at all).
- Esc, Super again or a click on Lock/… closes it: luneo-wm brings the hidden apps back.
- Showing an app on that monitor (a tile, the app list, Super+1–9, a newly opened app) ends it;
  the apps it hid stay hidden.

## Layout
- The big search on top; typing shows the results on the left (as in the panel).
- Left: **Running**, every app in place order as a tile (its last picture, glyph, name, what it
  shows or on which monitor, place number); a click or Enter shows it here. The agents (lanes and
  Claude Code sessions) below when there are any.
- Right, the day cockpit: **System** (switches and chips: do not disturb, stay awake, night light,
  audio, network, Bluetooth, battery; power buttons Lock, Log out, Restart, Shut down), the music
  line, the notifications.
- No dimming, no card: a light veil over the luneo surface (the background picture shows through).
- Setup and Chats still open as before, now filling the app area (2b makes every page a luneo app).
- The pickers (emoji, clipboard, folder) stay the old centred card over the focused app; it isn't
  hidden (2c makes them popups).

## Mechanics
- luneo_wm_v1 v29 `set_start(output, state)` (0 off, 1 on, 2 toggle): luneo-wm hides the view's
  tiles and floating apps and remembers them (`View::start`); off puts them back (dual stays dual).
  The workspace event reports layout `start` meanwhile. `luneo-wm msg start 0|1|2 [OUTPUT]`.
- An empty view with the start page isn't refilled with a hidden app when another app closes.
- luneod: the card's start mode (`card.rs`, `start`): a Top layer surface anchored to all edges
  with exclusive zone 0 (the app area), keyboard exclusive, `luneo-start`. `stage_changed` closes
  it once luneo-wm reported the start view and then another layout; it opens it when the active
  monitor's view has no app. `luneo introspect` `.card.start`.
- Tiles always grab pictures (also with `[panel] window_previews = false`): luneo-wm renders a
  hidden window's last frame from its surfaces, one grab at a time, dropped when it closes.
- Idle: no 1 s meter tick on the start page unless agents show (guest: 2 context switches / 30 s
  with the start page open).

## Not yet (later steps)
- One start page at a time (on the monitor it opened on); another empty monitor shows the luneo
  surface. Appointments in the cockpit (no calendar source yet).
- luneod restarting while the start page shows leaves that monitor's apps hidden (the app list or
  Super+1–9 bring them back).
