# M12c – Monitors in setup

Decisions: SPEC 2026-12-05 (M12c grilling). Mockup: `mockups/m12c/`.

## Page
Setup → Monitors.
- **Arrangement** on top: the monitors that are on and not mirroring, drawn to logical size. The selected
  monitor has an accent frame; `● panel` marks the monitor the panel is on.
- Below the arrangement, chips for monitors that are off, mirroring or not connected.
- **Lines** of the selected monitor:

  | line | values | asks "Keep?" |
  |---|---|---|
  | Mode | "preferred", then resolutions descending, refresh rates highest first | yes |
  | Scale | "auto" plus every k/120 between 0.5 and 3 with a whole-pixel logical size | yes |
  | Rotation | 8 transforms | yes |
  | Variable refresh rate | off, on, fullscreen, fullscreen video/game | no |
  | Bit depth | 8, 10 | yes |
  | Mirror | none or another monitor | yes |
  | Enabled | on/off | yes |

  Then the sub-headings Colour & HDR (cm, ICC, SDR brightness/saturation, plus luminances if the monitor
  reports HDR) and Reserved area.
- A monitor that is not connected shows its remembered mode, position and scale as text. Delete on
  "Remembered settings" forgets it.

Keys:
- Tab cycles Nav → Arrangement → Lines; ↑ on the first line goes back to the arrangement.
- In the arrangement:
  - ←→↑↓ dock the selected monitor at the next free flush spot in that direction.
  - Shift+arrow slides it along the touched edge in 40 px steps, stopping at start/centre/end.
  - Space selects the next monitor; Enter goes to its lines.
- Mouse: a click selects; dragging drops the monitor at the nearest free flush spot.
After every move the layout is shifted so it starts at 0,0.

## Values
- `crates/luneod/src/monitors.rs`:
  - A rule is matched by its `output`: the name for internal panels (eDP/LVDS/DSI), `desc:<description>`
    for the rest; a desc rule also matches a description that starts with it.
  - A change writes the monitor's whole rule through the new action `monitor.rules` (journalled, `luneo undo`).
    A monitor without a rule first gets mode/position/scale from what it shows now.
- Risky fields (mode, scale, transform, bitdepth, mirror, disabled) open "Keep this display setting?":
  - It is a `Role::Keep` overlay on every output; the focused one takes the keyboard.
  - It counts down 15 s. Enter or Keep leaves the change; Esc, Revert or timeout runs the inverse and drops
    the journal entry.
  - A second risky change while one is open keeps the first.
  - The last monitor that is on can't be turned off.
- `display.scale` and `display.mirror` (menu, AI, MCP) go through the same rule (one journal entry, the same
  dialog). The old state file `display.json` (scales before M12c) moves into luneo.toml once.
  Runtime `hl.monitor` evals are gone.
- Defaults: a catch-all rule `output = ""` (preferred, auto, auto). A monitor that appears with no rule of
  its own gets a toast "New monitor: …". A click on it opens setup (`luneo panel setup`).
  The mockup's "Mirror internal" button needs toast buttons, which luneo items don't have; it was dropped.

## As built (2026-12-05)
- Snapshots: `card-setup-monitors-*.pam`, `card-setup-monitors-mode-*.pam`.
- Live round trip (monitor.rules + `luneo undo`): luneo.toml byte-identical afterwards, `configerrors`
  empty.
- luneod Pss_Anon 6.6 MB after restart (unchanged).
- Not tested by Claude:
  - The keep dialog: it takes the keyboard on the focused output.
  - Drag and drop.
  - Hotplug toast (no second monitor to plug).
