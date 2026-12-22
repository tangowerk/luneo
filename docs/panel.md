# The panel

Since 2026-12-22 luneo has no start page. Its entry is the panel: a large popup that hangs from the
top edge of the app area over the monitor's app, as wide as the area and 440 px high (760 px in the
AI view).

## When it shows
- Super alone, Super+Space, `luneo panel`; Super+I opens it in the AI view with the focused app
  offered as context.
- By itself after login and when the last app on the active monitor closes. It goes away again when
  an app appears there and nothing was typed.
- Esc, Super again or a click beside it closes it. The empty monitor stays calm then; Super or a
  click on its surface brings the panel back. Other empty monitors never open it by themselves.

## What it shows
- Empty field: often used apps, recent files (`[panel] recent_files`, Setup → Panel; from 900 px
  width), then waiting agents and notifications. The arrows walk through all of it.
- Typed text: the hits, with the selected hit's actions beside them (from 1000 px width).
- Tab switches between Search and AI. The AI conversation stays in luneod.

## Mechanics
- `card.rs`: state and keys; `card/front.rs`: painting; `palette/idle.rs`: apps and files of the
  empty field; `card/empty.rs`: the one-pixel surface of an empty monitor (`luneo-empty`).
- The surface always has the AI view's height, so Tab needs no resize; clicks below the drawn part
  close the panel.
- Recent files are read on a thread and kept for the next opening. No pictures of open apps are
  taken.
- `luneo introspect` → `.ui.panel` (open, auto, ai, area, idle, first_frame_ms).
- luneo-wm's start view (luneo_wm_v1 v29 `set_start`) is unused. luneod only ends one that an older
  luneod left behind, so the apps it hid come back.
