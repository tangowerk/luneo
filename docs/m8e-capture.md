# M8e – Capture core

Decisions: SPEC 2026-12-03 (M8e grilling). Code: `crates/luneod/src/capture/`.

## Pieces

- `wl.rs`: one-shot grabs over ext-image-copy-capture-v1 into a memfd (XRGB8888 → RGBA).
  Sources: ext-output-image-capture-source for outputs, ext-foreign-toplevel-image-capture-source
  for windows. Hyprland's ext-foreign-toplevel identifier equals `stableId` in `j/clients`, so no
  Hyprland protocol is needed. The toplevel list is bound only for a window grab (Hyprland sends
  every title change to its listeners) and stopped right after the initial burst (wl_display.sync).
  A window that can't be grabbed falls back to a crop of its output.
- `mod.rs`: the overlay. One `Role::Capture(output)` layer surface per output (overlay layer,
  exclusive keyboard on the focused one, crosshair cursor). Positions are mapped to the global
  layout with Hyprland's monitor origins (pointer events of other outputs arrive at the
  keyboard-focused surface). Windows of the visible workspaces come from `j/clients`
  (fullscreen, floating, then focus order = stacking guess). Repaints are coalesced to ≥ 16 ms.
  Selection → overlay unmapped → 90 ms settle → grab (`luneo-capture` needs a no-anim layer rule).
  Regions snap to physical pixels (round of logical × scale), the drawn hole uses the same rect.
  Colour mode grabs every output once (overlay hidden while grabbing) and draws a CPU-made
  magnifier image (11×11 pixels, 12 px cells, pinned texture).
- `out.rs`: PNG (RGB, fdeflate "Fast") on a thread, file + clipboard (image/png, `Payload::File`)
  + toast via the notification model (`capture::out::action` intercepts the toast's actions
  before the D-Bus signal); OCR runs `tesseract stdin stdout -l <langs>` on a thread; colours go
  to the clipboard with a swatch toast; ask AI attaches a JPEG (≤ 1568 px) to `ai.attachment`
  and opens the palette's `<` input.
- `agent.rs`: MCP tools `screen_capture` / `screen_zoom` / `screen_ocr` (async replies, images as
  base64 JPEG, `luneo mcp` turns them into MCP image content). Grant per IPC client
  (`PendingKind::Grant`, palette confirmation like irreversible calls); the palette's own
  claude-code session needs none.

## Measured (2026-12-03, installed build, both monitors)

- luneod 18.8 MB PSS after start, 20.1 MB after monitor (3440×1440), monitor (eDP-1), window,
  OCR and colour-picker captures; 0.03 wakeups/s idle afterwards, 5 threads (capture threads end).
- OCR of a 1190×1440 terminal: ~0.5 s for 200 rows; 2× / 3× upscaling didn't help (umlauts at
  small sizes still missed) and cost 30–50 % more time, so none.

## Not built

- wlr-screencopy fallback (Hyprland 0.56 has ext-image-copy-capture).
- Screen tools for the API providers' own tool loop (only claude-code gets them, via MCP).
