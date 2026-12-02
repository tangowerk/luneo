# M2b Vulkan prototype (2026-12-02)

Info panel (strip + column, same layout code as the CPU variant, `spike/common/src/layout.rs`)
rendered by an own Vulkan renderer: `spike/vk`. Live Hyprland 0.56.2, eDP-1 1920x1200 @ 1.25,
AMD Radeon 860M (radv, Mesa 26.2.5). Measured with `spike/measure.sh` (IDLE=30).

## Design as built
- `ash` 0.38, Vulkan 1.3 (dynamic rendering, synchronization2, timeline semaphores, buffer device address).
- Presentation without swapchain: images with a DRM format modifier from Hyprland's linux-dmabuf
  feedback (main device, ARGB8888 = `B8G8R8A8_UNORM`), exported as dmabuf, wrapped in `wl_buffer`.
- Explicit sync: one exportable timeline semaphore per image; its opaque fd (a DRM syncobj on Mesa)
  is imported with `wp_linux_drm_syncobj_manager_v1.import_timeline`. Acquire point 2k+1 is
  signalled by our submit, release point 2k+2 by the compositor; an image is reused once its
  counter reached the release point. No CPU waits in the frame path.
- One pipeline, no descriptors, no vertex input: instances and glyph data are read through buffer
  device addresses in push constants; 6 vertices per instance.
- Shapes: rounded-rect SDF (fill or border) per instance.
- Text: cosmic-text shaping, swash outlines (unhinted, font units, `wght` variations), quadratic
  curves split into ≤ 8 horizontal + ≤ 8 vertical bands per glyph, sorted by max along the ray;
  fragment shader computes coverage from +x and +y rays (Lengyel's root classification, weighted
  combination). Glyph data is append-only (frames in flight never see changes).
- Shaders: GLSL, compiled by `glslc` in `build.rs`.

## Results

| | Vulkan floor (clear only) | Full panel Ember | Full panel Glass | for reference: own CPU (M2) |
|---|---|---|---|---|
| PSS shown / hidden | 12.5 / 12.5 MB¹ | **14.9 / 14.9 MB** | **15.0 / 15.0 MB** | 4.5 / 4.0 MB |
| Threads | 3 | 3 | 3 | 1 |
| Idle 30 s | 0 wakeups, 0 commits | 0 wakeups² | 0 wakeups, 0 commits | 0 |
| First frame / show from hidden | 12–20 / 0.7 ms | 19 / 1.7 ms | 15 / 1.1 ms | 4.8 / 1.6 ms |
| Frame (CPU side incl. layout + shaping) | – | ~0.5–1 ms | ~0.5 ms | ~1 ms |

¹ floor binary alone; with fonts and text code linked in, `--floor` measures 13.5 MB.
² one commit from the minute clock during the window.

- PSS breakdown (floor): libvulkan_radeon 4.8 MB, libLLVM 3.1 MB (radv links it on Arch), loader
  0.6 MB, heap ~1 MB. The Vulkan loader also opened lavapipe (+2.4 MB lvp, LLVM shared) until we set
  `VK_LOADER_DRIVERS_DISABLE=*lvp*` when the user has no own driver selection.
- Result: the GPU route is far below the 40 MB threshold (−25 MB headroom) with zero idle wakeups.
  Compared with EGL floor (M2, 16.2 MB, 10 threads) Vulkan is both smaller and has fewer threads.

## Pitfall found
Random corruption (blocks, partially drawn glyphs, once full noise; ~10–40 % of runs) came from
choosing the *last* DEVICE_LOCAL memory type: on radv that is an AMD device-coherent/uncached type,
invalid without the `deviceCoherentMemory` feature. With the first plain type it was 0/40 (DCC and
non-DCC modifiers), without any CPU wait. CPU-wait and DCC workarounds tried on the way were removed.

## Text comparison
`mockups/m2b/` (served locally): blind A/B of GPU vector text vs swash bitmaps at 11–14 px,
mono and sans, regular and bold, both live screenshots at scale 1.25. Verdict: see SPEC.md.
