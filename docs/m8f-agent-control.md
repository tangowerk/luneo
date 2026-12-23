# M8f – Agent control

Decisions: SPEC 2026-12-03 (capture/agent grilling, M8f spike results, the author's M8f picks). Code:
`crates/luneod/src/capture/control.rs` (input tools, pill, ring, human priority, kill switch),
`capture/agent.rs` (image maps, grants), `ai/mcp.rs` (routing, grant prompt).

## Tools (MCP)

| tool | what |
|---|---|
| `mouse_click` | x, y; button left/right/middle; count 1–3; mods ("ctrl", "shift+ctrl") |
| `mouse_move` | hover |
| `mouse_drag` | x, y → to_x, to_y; press, 12 motion steps 16 ms apart (64 ms after press / before release), release |
| `mouse_scroll` | dx / dy in wheel clicks (`axis_discrete`, 15 per click) |
| `key_press` | combos separated by spaces ("ctrl+l", "Down Down Return"), repeat; `window` = without focus |
| `type_text` | any text (\n = Enter); `window` = without focus (layout characters only) |
| `wait` | ≤ 30 s, then a screenshot unless `screenshot: false` |

Every input tool takes `screenshot: true` (picture ~0.4 s after the action: the monitor of the
pointer, the target window, or the focused monitor).

Coordinates: by default pixels of the newest image (`screen_capture` / `screen_zoom`, or
`image`). Each image keeps a `Map` (source output or window address, offset in source pixels,
source pixels per logical pixel); a zoom adds its crop to the offset. Window images map through
the window's current position (it must be on a visible workspace). `window` = logical pixels
relative to that window, `global: true` = global layout.

## Injection

- Pointer: wlr virtual pointer v2 per output (`create_virtual_pointer_with_output`), absolute
  motion in the output's physical pixels. Each move first goes one pixel beside the target.
  Devices are destroyed when the last grant ends.
- Keyboard (focused window): one virtual keyboard; each call uploads a keymap with the four
  modifiers on their usual codes plus one key per needed keysym (single level, like wtype), so
  emoji and any Unicode work. Keymap only re-sent when it changes.
- Keys/text to a window without focus: Hyprland `hl.dsp.send_shortcut({ mods, key = "code:N",
  window = "address:…" })`, one `eval` with all characters. Keycode and level come from the
  user's main keyboard (`j/devices` layout/variant, compiled with xkbcommon): level 1 → SHIFT,
  2 → MOD5 (AltGr), 3 → both. Characters outside the layout are refused with a hint.

## Safety

- Grant: one palette question per MCP connection covers seeing and controlling; the palette AI
  needs no grant for images and gets no input tools.
- Human priority: ext-idle-notify v2 input notification (200 ms) only while a grant exists. A
  `resumed` more than 120 ms after luneo's own last injection is the user's (Hyprland reports our
  own input ~1 ms after we send it). Input is refused until 3 s after the user's last input; the
  agent is told to look again. Other virtual-input clients (wtype) count as the user.
- No-go: locked screen and polkit dialog (no grant question, no image, no input); a luneo
  confirmation on screen (no image, no input); the capture overlay (no input). A confirmation
  ignores Enter/clicks for 1 s after agent input (`guard_confirm`).
- Pill on every output while a grant exists (agent names; "paused while you work" during the
  pause); click = stop. Kill switch `agent.stop` (`luneo agent stop`, Super+Ctrl+Esc, locked
  bind): ends every grant and marks those connections as revoked (no new question).
- Click ring: 44 px overlay surface at the click point, 420 ms (12 frames), hidden 90 ms before
  any agent screenshot. Pill and ring use the `luneo-capture` namespace (no-anim layer rule).

## Tested (2026-12-03)

- Mapping: clicks at image coordinates of a foot probe window (SGR mouse reports) hit the exact
  cell on eDP-1 (scale 1.25); right, double click, drag (press/motion/release cells) as well.
- Keyboard: "Grüße 😀 ok\n", ctrl+a, shift+Tab, Down via the virtual keyboard; "Hallo Welt!
  @€ä?\n", ctrl+c, Escape, F5, alt+x into an unfocused window (focus unchanged); emoji refused there.
- Human priority with wtype (refused twice, allowed after ~3 s); own input never paused itself.
- Kill switch via CLI and via the author (Super+Ctrl+Esc), pill click by the author, confirmation no-go.
- Three real Claude Code tasks via `claude -p` with only luneo MCP tools (click + type, type
  without focus, drag), then the author's on-screen rounds with the installed build (grant in the palette,
  pill on both monitors, pause with the author's mouse, kill switch, pill click).
- luneod 21.3 MB PSS fresh, 21.2 MB after agent sessions; own idle 0.03 wakeups/s (no grant: no
  idle notification, no timers).

## Not built / open

- Input tools for the palette's own AI (the palette holds the keyboard).
- Scrolling in foot accumulates the wheel steps by its own rules (`scrollback.multiplier`): the
  same `axis` + `axis_value120` events gave 11 reports once and none the next time; protocol
  trace identical to a real wheel. Check scrolling in GTK/Chrome during daily use.
- Lock screen and polkit no-go are covered by code paths only (not triggered live).
