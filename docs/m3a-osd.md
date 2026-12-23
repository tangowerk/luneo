# M3a: renderer crate + OSD (2026-12-02)

Workspace at the repo root: `crates/render` (luneo-render, all Vulkan `unsafe`), `crates/proto`
and `crates/luneo` (stubs for M3b), `crates/luneod` (lib + `osd-demo`). spike/ stays separate.

## Renderer
- From spike/vk: dmabufs with the compositor's modifiers, one timeline semaphore per image,
  one descriptor-less pipeline (buffer device address + push constants), SDF shapes, vector text.
- New: **glyph atlas** for text ≤ 14 px (logical). cosmic-text `SwashCache::get_image_uncached`
  (hinted, same look as the CPU renderer) appended back to back into one byte buffer; glyphs sit
  on whole pixels, the fragment shader reads the byte directly. No texture, sampler or packing.
- New: soft shadows (SDF with a smoothstep edge), global alpha and offset for enter/leave motion,
  `ImagePool` per surface, `Renderer::snapshot` (offscreen render + readback, no compositor needed).

## OSD
Volume, brightness, mic, keyboard backlight (+ muted); bottom centre, 300 px box; Ember segmented
track and stepped motion (4 repaints / 120 ms), Lunar/Glass pill + shadow + eased slide. Hidden by a
null buffer, layer surface and images kept; freed after 60 s hidden; Vulkan context stays.

## Measurements (eDP-1, scale 1.25, `spike/measure.sh`, IDLE=30)

| run | PSS shown | hidden | threads | idle wakeups/s | idle commits | show latency |
|---|---|---|---|---|---|---|
| Ember, held visible | 14.6 MB | 14.4 | 3 | 0.00 | 0 | 0.5 ms |
| Glass, held visible | 14.5 MB | 14.7 | 3 | 0.00 | 0 | 0.6 ms |
| Ember, auto-hide (hidden idle) | 14.7 MB | 14.8 | 3 | 0.00 | 0 | 0.7 ms |

- Paint + submit per frame: avg 130–270 µs, max ~1.7 ms (first frames with new glyphs).
- Text memory for all three themes and all OSD kinds: atlas 27 glyphs / 3.2 KB, vector data 16 KB,
  GPU text buffers 2 × 64 KB (minimum size).
- Freeing after 60 s did not change PSS measurably (images are small and GPU memory is not in PSS).
- The author checked the tour (all kinds × 3 themes) on eDP-1: accepted.
