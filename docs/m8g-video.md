# M8g – Screen recording and agent video

Decisions: SPEC 2026-12-03 (M8g grilling). Code: `crates/rec` (luneo-rec), `crates/luneod/src/capture/video.rs`
(start/stop, pill, toast), `capture/watch.rs` (agent tools), `capture/mod.rs` (overlay mode R).

## luneo-rec

Separate process, started by luneod (`luneo-rec --output NAME [--crop X,Y,W,H] | --window ID --out FILE …`).
stdin: `pause` / `resume` / `toggle` / `stop` (EOF stops too); stdout: JSON events (`started`, `paused`,
`resumed`, `stopped` with stats, `warning`, `error`). SIGTERM/SIGINT/SIGHUP finish the file. `--test FILE`
encodes a test pattern without a compositor.

Pipeline per frame:
1. ext-image-copy-capture into our own dmabuf (DRM modifier image, filtered by the modifier's max extent:
   some BGRA modifiers on radv stop at 2560 px). Implicit fence → `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` → semaphore.
2. Compute shader BGRA → NV12 (BT.709 limited), crop and fit with black borders, into a buffer, copied into
   the two planes of a CONCURRENT image (graphics + encode family). A timeline semaphore chains to encode.
3. Vulkan Video H.264 High: IDR + P, one reference, constant QP (rate control DISABLED), quality level 0,
   GOP 2 s. SPS/PPS from the session parameters. Encode is async: `submit` returns, `collect` runs before the
   next frame (a synchronous 8.7 ms encode capped DP-2 at 58 fps).
4. fMP4: moov with mvex, one moof+mdat per GOP and at least every 2 s; a clean stop patches the durations.

Pacing: capture requested 5 ms before the next 1/fps slot; on a 100 Hz output 60 fps means alternating
10/20 ms gaps. Frames without damage are skipped (VFR, sample duration = gap to the next pts).

Audio: a PipeWire thread with two F32 48 kHz stereo streams (desktop = default sink monitor via
`STREAM_CAPTURE_SINK`, mic = default source). Chunks are placed on the recording clock by arrival time
(gaps become silence, drift corrected by an EMA beyond 10 ms, jumps > 100 ms taken at once), mixed with
100 ms latency, Opus in 20 ms frames.

## luneod side

- Overlay mode R; D/M toggle audio (state `~/.local/state/luneo/record.json`). `luneo record` with no
  argument toggles (overlay or stop).
- Pill: outside the recorded area on the same output (top, else bottom), else on another output. On another
  output it is static ("REC", no running seconds): each commit on eDP-1 cost DP-2 one frame (measured: 11 drops
  in 13 s exactly on the second ticks; static: none). Otherwise a red dot in the marker.
- Toast after stop: first frame (grabbed at start, fitted to 480) as preview; open / folder / copy path / delete.

## Agent tools (MCP)

| tool | what |
|---|---|
| `screen_wait` | window / region / monitor; returns an image once the changed-pixel share exceeds `threshold` (0.005) or at `timeout` (≤ 120 s) |
| `screen_contact_sheet` | 2–16 frames over ≤ 120 s, grid with timestamps, JPEG long edge 1568 |
| `screen_record` | `start` (max_seconds ≤ 300, no audio) / `stop`; returns the path (`luneo-agent-…`) |

Same grant as see + control; the kill switch aborts waits/sheets and stops the agent's recording.

## Measured (radv, Radeon 860M)

| case | result |
|---|---|
| DP-2 3440x1440, 60 fps test pattern | 60.0 fps, no periodic drops (static pill) |
| window recording | 60.1 fps, encode 1.7 ms; resize: fitted, ~8 failed frames per resize |
| luneo-rec memory | 13.2 MB PSS, 6 threads |
| luneod | 0.03 wakeups/s idle after a recording, 22.5 MB PSS (19.4 before) |
| `kill -9` mid-recording | plays in mpv, ffmpeg and Chrome (with audio) |
| playback | mpv, Chrome OK; Firefox not installed; Nautilus preview lacks gst-plugins-good/base here |

## H.265 and constant frame rate (B-063, 2026-12-07)

- `[capture] video_codec = "h264" | "h265"` (luneo-rec `--codec`). H.265: Main profile, largest
  CTB the encoder offers, IDR + P with the previous picture as the only reference (each P slice
  carries its own short-term RPS), parameter sets in `hvcC` (`hvc1` sample entry). If the GPU or
  the size can't do H.265, luneo-rec warns and records H.264.
- `[capture] video_cfr = true` (luneo-rec `--cfr on`): every 1/fps slot is encoded, also without
  damage, and timestamps sit on the slot grid (a missed slot makes the previous frame last two).
  ffprobe then reports r_frame_rate = avg_frame_rate = fps.
- Frame durations now come from absolute times (rounded ticks of start and end): truncating
  each duration lost ~0.5 tick per frame, ~0.2 s against the audio after 10 min at 60 fps.
- AV1: radv offers VK_KHR_video_encode_av1, but ash 0.38 (Vulkan 1.3.281) has no AV1 encode
  structures; needs an ash update first.

Measured on radv (Arch mesa 26.3, 780M), constant QP 22 (high):

| content | H.264 | H.265 |
|---|---|---|
| test pattern (moving box), 240 frames | 259 KB | 166 KB |
| 60 lossless terminal frames (PNG sequence), size / PSNR | 3.92 MB / 28.18 dB | 3.94 MB / 28.15 dB |
| live mpv testsrc2 60 fps, 6 s, recorded at the same time | 2.36 MB | 2.53 MB |
| live terminal scrolling fast, 5 s, same time | 0.40 MB | 3.46 MB |

On this GPU H.265 brings no gain at equal QP and is much worse on fast scrolling text (its
motion search misses the small vertical shifts the H.264 encoder finds): the default stays
H.264. H.265 encodes take ~12–15 ms per 1600x900 frame (H.264 ~8–13 ms).
