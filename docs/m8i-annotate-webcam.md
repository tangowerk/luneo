# M8i – Annotation editor and webcam in recordings

Decisions: SPEC 2026-12-04 (M8i grilling). Code: `apps/edit` (luneo-edit, an optional app: docs/apps.md), `crates/luneod/src/capture/edit.rs`
(spawn, events, clipboard, headless export), `capture/agent.rs` (`image_annotate`), `crates/rec/src/cam.rs`
(V4L2), `crates/rec/src/gpu.rs` + `shaders/convert.comp` (compositing), `capture/video.rs` + `capture/mod.rs`
(W key, placeholder box, pill button).

## luneo-edit

Own process, one floating xdg toplevel (app id `luneo-edit`; luneod sends a runtime window rule before each
spawn: float, 80 % of the monitor). `luneo-edit FILE [--out PATH] [--objects JSON] [--theme T] [--override K=V]
[--scale120 N]`; `--apply` reads a document on stdin and writes the PNG without a window; `--snapshot DIR`
writes `window.pam` (GPU) and `export.pam` (CPU).

- Object model (`model.rs`): arrow, rect, pen, text, number, pixelate, highlight; colour index + width; crop.
  Undo/redo keeps whole document copies (small). The JSON document is the same for `--objects`, `--apply`
  and the MCP tool (colours by name or `#hex`, widths s/m/l or px).
- One drawing code (`paint.rs`, trait `Paint`) for both targets: `luneo_render::Canvas` (window) and
  tiny-skia (export, `cpu.rs`; text via swash glyph masks, Adwaita Sans). The renderer gained two SDF
  kinds for this: capsule segments (arrows, pen, highlighter) and triangles (arrow heads).
- Pixelation averages blocks of the original pixels (≥ 12 px, scaled with the image) on a fixed grid, in both
  targets, so the window shows what the file gets. It is irreversible in the file, never a blur.
- The window shows only the visible part of the image, resampled on the CPU to the exact drawn size (the GPU
  never scales images); margins are covered with the surface colour, which also clips annotations.
- Events on stdout (JSON lines): `copy` (temporary PNG in `$XDG_RUNTIME_DIR`, luneod reads and removes it:
  the clipboard belongs to luneod and outlives the window), `saved` (path, copy, close), `closed`.
- Idle: no timers; frames only on input (frame callbacks + dirty flag), key repeat only while typing text.

## Webcam

- `cam.rs`: raw V4L2 ioctls (no libv4l): MJPEG capture nodes only; `auto` takes the first camera whose name
  doesn't say "integrated", else the first. Size: the smallest 16:9 mode at least as wide as needed
  (`TRY_FMT`, no streaming, at recording start). 3 mmap buffers, a thread polls, dequeues and decodes with
  zune-jpeg, at most one frame per 30 ms (some cameras ignore `S_PARM` and deliver 60–120 fps), and pings the
  recorder's event loop.
- Compositing: the frame is copied into a staging buffer, uploaded in the convert command buffer and sampled by
  the BGRA→NV12 compute shader (rounded box with a border ring in the accent colour; cover-cropped to 16:9).
  The box is given as fractions of the frame (left, top, width), so it fits window recordings that resize.
- On a still screen no screen frames come (VFR): a new camera frame re-encodes the last capture image.
- stdin: `camera on|off|toggle`, `camera rect FX,FY,FW`; events: `camera` (on, device, size); `started` names
  the camera found.
- luneod: W in the record overlay; the box sits in the frame that would be recorded (hovered window, dragged
  region, else the monitor); drag and wheel there. The pill gets a camera button when a camera exists. While
  paused the box is a small layer surface over the recorded area. Agents' recordings never get `--camera`.
- Live picture in the box (the author, after first seeing a placeholder): luneod still never opens the camera.
  In the overlay it runs `luneo-rec --preview [--camera DEV]` (camera only, no Wayland); while paused the
  recorder itself. Both write 16:9 frames (≤ 480 px wide, ≤ 15/s) to `$XDG_RUNTIME_DIR/luneo-cam-<pid>.rgba`
  (atomic rename) and print `{"event":"preview","path","w","h"}`; luneod resamples to the box's exact pixel
  size and draws it with the accent border (placeholder until the first frame). Closing the helper's stdin
  ends it; luneo-rec retries opening a busy camera for up to 1 s, as the helper may still hold it when the
  recording starts.

### Dragging a moving layer surface

Hyprland keeps the implicit pointer grab while the button is held, but reports positions relative to wherever
it has the surface at that moment. A box that follows the pointer therefore sees stale coordinates (the drag
overshot to the frame edge); a full-output catcher didn't help either (luneod's own pointer routing mixed
the two). The drag now follows Hyprland's cursor position (`j/cursorpos`) minus the grab offset taken at the
press: exact.

## Measurements (2026-12-04, release build)

| | PSS | idle |
|---|---|---|
| luneod (installed, after start) | 22.7 MB (anon 7.0, file 15.7) | 0.07 wakeups/s, 0.000 % CPU |
| luneo-edit, 1099×720 image, window 1228×768 | 18.9 MB (anon 11.1, file 7.7) | own wakeups 0; Hyprland's `xdg_wm_base.ping` (~0.65/s) |
| luneo-rec, window recording + webcam 1280×720 | 18.1 MB (anon 8.6, file 9.5) | – (recording: ~7–8 % of one core; without webcam ~1 %) |

M8 goal (luneod ≤ 30 MB PSS) holds. The editor's only wakeups are the compositor's ANR pings that every xdg
toplevel must answer (verified with `WAYLAND_DEBUG=client`: 13 ping/pong pairs in 20 s, nothing else).
