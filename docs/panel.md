# The panel

Since 2026-12-22 luneo has no start page. Its entry is the panel: a large popup that hangs from the
top edge of the app area over the monitor's app, as wide as the area and 440 px high.

## When it shows
- Super alone, Super+Space, `luneo panel`; Super+I opens the AI's window
  instead, with a picture of the focused app going along.
- By itself after login and when the last app on the active monitor closes. It goes away again when
  an app appears there and nothing was typed.
- Esc, Super again or a click beside it closes it. The empty monitor stays calm then; Super or a
  click on its surface brings the panel back. Other empty monitors never open it by themselves.

## What it shows
- Empty field: often used apps, recent files (`[panel] recent_files`, Setup → Panel; from 900 px
  width), then waiting agents and notifications. The arrows walk through all of it.
- Typed text: the hits, with the selected hit's actions beside them (from 1000 px width).
- Tab, or "AI" at the field's right end, goes to the AI's window with what is typed (`apps/ai`).

## Mechanics
- `panel.rs`: state and keys; `panel/front.rs`: painting; `search/idle.rs`: apps and files of the
  empty field; `panel/empty.rs`: the one-pixel surface of an empty monitor (`luneo-empty`).
- Recent files are read on a thread and kept for the next opening. No pictures of open apps are
  taken.
- `luneo introspect` → `.ui.panel` (open, auto, area, idle, first_frame_ms).
- luneo-wm's start view (luneo_wm_v1 v29 `set_start`) is unused. luneod only ends one that an older
  luneod left behind, so the apps it hid come back.
