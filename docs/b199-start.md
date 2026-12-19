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

## Layout (front page, since 2026-12-19; mockups/startpage-v2 variant 9)
- Masthead: the date, how many things need you, are under way, are open; a hairline.
- **The lead**, the room under the masthead:
  - Something waits (a lane's or a Claude Code session's permission question, or a session
    waiting for an answer): a kicker ("NEEDS YOU · 4 min"), the headline ("tasks/x wants to run
    cargo test."), what exactly in a mono box, its buttons (Allow, Always, Deny, Pause / Jump,
    Reply), and its picture on the right: a lane's test monitor live (a click opens its mirror),
    a session's terminal (a click shows it). The oldest question is the lead and stays while it
    waits; a newer one shows as one line "+1 waiting" under the buttons, so the headline never
    jumps while it is read. The picture's room is kept from the moment the lane has a test
    monitor (its first frame comes a moment later). Enter never answers the lead.
  - Nothing waits: the greeting ("Good evening.") and one sentence of what has no picture
    (agents at work, the music, new notifications).
- **The stage** under it: every app as a picture with its place number under it (thin, large),
  its name, what it shows and where (monitor, or hidden). Calm: the app used last large over two
  rows, the rest beside it. With a lead: one row. Few apps get larger pictures. A click or Enter
  shows the app here; arrows move between pictures (↑ from the input selects the first).
- **The register** on the right: the agents (lane cards, sessions), the music line, the
  notifications, and System at the bottom (switches and chips, battery, Lock / Log out /
  Restart / Shut down).
- **The input** at the bottom, a line with an accent underline, the hint or note under it.
  Typing shows the results in the lead's and the stage's room.
- No dimming, no card: a light veil over the luneo surface (no wallpaper since 2c).
- Setup, Chats and the other pages are luneo apps since 2b (docs/b199-pages.md).
- The pickers (emoji, clipboard, folder) are popups since 2c (docs/b199-popups.md).

## Mechanics
- luneo_wm_v1 v29 `set_start(output, state)` (0 off, 1 on, 2 toggle): luneo-wm hides the view's
  tiles and floating apps and remembers them (`View::start`); off puts them back (dual stays dual).
  The workspace event reports layout `start` meanwhile. `luneo-wm msg start 0|1|2 [OUTPUT]`.
- An empty view with the start page isn't refilled with a hidden app when another app closes.
- luneod: the card's start mode (`card.rs`, `start`): a Top layer surface anchored to all edges
  with exclusive zone 0 (the app area), keyboard exclusive, `luneo-start`. `stage_changed` closes
  it once luneo-wm reported the start view and then another layout; it opens it when the active
  monitor's view has no app. `luneo introspect` `.card.start`.
- Tiles always grab pictures (`[panel] window_previews` is retired since 2b): luneo-wm renders a
  hidden window's last frame from its surfaces, one grab at a time, dropped when it closes.
- Idle: no 1 s meter tick on the start page unless agents show (guest: 2 context switches / 30 s
  with the start page open).

## Not yet (later steps)
- One start page at a time (on the monitor it opened on); another empty monitor shows the luneo
  surface. Appointments in the cockpit (no calendar source yet).
- luneod restarting while the start page shows leaves that monitor's apps hidden (the app list or
  Super+1–9 bring them back).
