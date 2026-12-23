# B-134: wl_shm output as fallback without dmabuf (2026-12-13)

luneod, luneo-lock, luneo-edit and osd-demo share `crates/render`. Until now it rendered only into
its own dmabufs on the compositor's GPU (M2b). Where that isn't possible it failed: lavapipe
("Unable to find a Vulkan driver", B-132 B7), Mesa Venus in a VM (SIGSEGV right after start,
B-132 B6), cryptic Vulkan error words (B1). Now the renderer checks what it needs first and falls
back to rendering on any capable device with a copy per frame into a wl_shm buffer.

## Path selection (`crates/render/src/probe.rs`)

1. The Vulkan instance is created with lavapipe disabled (`VK_LOADER_DRIVERS_DISABLE=*lvp*`, as
   before: it maps libLLVM for nothing) unless the user set `VK_LOADER_DRIVERS_*`.
2. Every physical device is checked before any device is created:
   - **core** (any path): Vulkan 1.3, a graphics queue, the features `dynamicRendering`,
     `synchronization2`, `timelineSemaphore`, `bufferDeviceAddress`, `runtimeDescriptorArray`,
     `descriptorBindingPartiallyBound`, `descriptorBindingSampledImageUpdateAfterBind`,
     `descriptorBindingUpdateUnusedWhilePending`, `shaderSampledImageArrayNonUniformIndexing`,
     1024 update-after-bind sampled images, and `B8G8R8A8_UNORM` as blendable colour attachment
     and copy source;
   - **dmabuf**: `VK_KHR_external_memory_fd`, `VK_EXT_external_memory_dma_buf`,
     `VK_EXT_image_drm_format_modifier`, `VK_KHR_external_semaphore_fd`,
     `VK_EXT_queue_family_foreign`, `VK_EXT_physical_device_drm` (to find the compositor's
     device), timeline semaphores exportable as opaque fd (drm-syncobj), and at least one
     exportable ARGB8888 modifier the compositor accepts.
3. **dmabuf** when the compositor's main device (linux-dmabuf feedback) has everything: the path
   as before, unchanged (explicit sync with drm-syncobj, implicit sync without).
4. Otherwise **shm** on the compositor's device if it has the core features, else on another GPU,
   else on a software device. If nothing qualifies and lavapipe was skipped, the instance is made
   again with lavapipe.
5. Nothing qualifies: an error that names each device and what it lacks, e.g.
   `luneod: no usable Vulkan device: AMD Radeon 860M Graphics (RADV KRACKAN1) lacks bufferDeviceAddress`;
   luneod exits with status 1 (no crash, no core dump).

Log line at start (luneod, luneo-lock):

```
luneod: render path: dmabuf on AMD Radeon 860M Graphics (RADV KRACKAN1), explicit sync
luneod: render path: shm on llvmpipe (LLVM 23.1.5, 256 bits) (software); no dmabuf: no Vulkan device is the compositor's GPU (found: llvmpipe (LLVM 23.1.5, 256 bits)), copy per frame
```

`luneo --json introspect | jq .render` gives `{present, device, software, sync, reason}`;
`luneo doctor` shows a "Render path" row (Ok on dmabuf, Warn on shm; `--all` shows it when Ok).
The Vulkan driver row no longer calls lavapipe-only systems broken (Warn: works, but slow).

Switches (tests, workarounds):

| Variable | Effect |
|---|---|
| `LUNEO_RENDER=shm` | shm path even where dmabuf works (on the same GPU) |
| `LUNEO_RENDER=dmabuf` | dmabuf or a clear error, never shm |
| `LUNEO_VK_HIDE=name,…` | treat these extensions/features as missing (spec names, e.g. `VK_EXT_image_drm_format_modifier`, `bufferDeviceAddress`; `timelineExport` for the semaphore export) |
| `VK_ICD_FILENAMES=…/lvp_icd.json` | Vulkan loader: only lavapipe (simulates a machine without GPU driver) |

## The shm path (`crates/render/src/shm.rs`, `gpu.rs`)

- Per image: an optimal-tiling `B8G8R8A8_UNORM` image, a host-visible readback buffer (host
  cached preferred: the CPU reads every byte), a sealed memfd mapped into luneod, and a plain
  (not exported) timeline semaphore.
- A frame: same draw commands; then image → readback buffer copy, host-read barrier, submit
  (signals the acquire point). `try_render` waits for that point (≤ 2 s) and copies the buffer into
  the memfd: the frame is complete when it returns. This is a CPU wait in the frame path by design.
- The caller makes one `wl_shm_pool` per image over the memfd (format argb8888, premultiplied, as
  the dmabuf path), one `wl_buffer`, and destroys the pool. wl_buffer.release signals the image's
  release point from the host (as the implicit-sync fallback did), so `ImagePool` reuses it.
- shm buffers carry no drm-syncobj points: on the shm path luneod and the lock drop their
  syncobj manager, so no syncobj surfaces are created (attaching a shm buffer to one is a
  protocol error).
- When all images are busy the pool doesn't wait (the release arrives as a Wayland event, which
  can't be read while blocking) but grows up to `MAX_IMAGES`, as before.
- Whole frames are copied; damage-only copies were left out (see numbers).

luneo-lock: the GPU renderer now also comes up without drm-syncobj when it chose shm (the
tiny-skia CPU renderer stays as last resort). luneo-edit: shm buffers work; dmabuf without
explicit sync still shows nothing (unchanged). luneo-rec has its own Vulkan device and needs the
GPU for encoding; it is unchanged.

## Numbers

Guest (`scripts/guest.sh`, nested Hyprland 1600×900 at scale 1, no drm-syncobj there, so the
dmabuf path runs with implicit sync), same config, `scripts/measure-render-paths.sh` (lavapipe via `LVP_ICD`): PSS from
`smaps_rollup` 10 s after start, idle 30 s (ctxt switches of all threads, commits from the
SIGUSR1 metrics), then panel open and 16 keys typed 80 ms apart (`wtype -d 80`), panel closed,
idle 30 s again. "Paint" is luneod's CPU time per frame from canvas start until `try_render`
returns: on dmabuf only the submit, on shm it includes the GPU work, the readback and the copy.
Two runs for dmabuf and shm (ranges), one for lavapipe.

| | dmabuf (radv) | shm (radv, `LUNEO_RENDER=shm`) | shm on lavapipe |
|---|---|---|---|
| PSS closed (anon) | 29.1–31.9 MB (7.4–7.5) | 31.8–34.6 MB (7.4–7.5) | 81.9 MB (24.5) |
| PSS panel open | 35.7–36.2 MB | 40.2–42.0 MB | 103.0 MB |
| idle 30 s: commits | 0 / 0 | 0 / 0 ¹ | 0 / 0 |
| idle 30 s: wakeups/s | 0.00–0.23 | 0.00–0.93 ² | 0.00–0.10 |
| panel open: paint avg / max | 3.1–3.7 / 5.0–6.5 ms | 6.1–7.2 / 9.5–10.8 ms | 7.9 / 26.9 ms |
| typing: paint avg | 9.7–10.0 ms ³ | 6.0–6.9 ms | 7.4 ms |

¹ The first shm run counted 9 commits in its first idle window: a "High CPU load" item (other
workers were building) updated the card; the repeat and every window after the panel had 0.
² The guest luneod's own wakeups come from the nested session and other sources and vary between
runs of the same mode; commits stay 0, i.e. nothing is drawn while idle on any path.
³ dmabuf in the nested Hyprland waits for wl_buffer.release under implicit sync (the known
`ImagePool` 100 ms pitfall at bursts); on the author's Hyprland with explicit sync that wait doesn't occur.
The shm path never waits for a release (it grows the pool instead), so typing looks faster here.

- shm on the GPU costs ~3 MB more PSS (readback buffers and shared files per image, ~5.8 MB per
  1600×900 image pair) and ~3 ms more per full frame at 1600×900; idle cost is unchanged.
- lavapipe adds libLLVM and lavapipe's own heap (~50 MB PSS more); its frame times are close to
  the GPU's for luneo's light scenes, the first panel frame is the slowest (27 ms).
- Screenshots (guest, lavapipe): panel, palette search ("network"), toast, OSD, background and the
  lock screen (`luneo-lock --demo`) render as on the GPU; luneo-edit too. luneo-wm guest
  (`scripts/wm-guest.sh`): panel, search and OSD on forced shm and on lavapipe.

## Venus (CachyOS VM)

os-tester VM `cachyos-plasma` (CachyOS, KDE Plasma Wayland, mesa 26.3.2, `Virtio-GPU Venus
(AMD Radeon 860M …)`, Vulkan 1.4), `osd-demo` and `luneo-lock --demo` under KWin:

- Before: SIGSEGV in `libvulkan_virtio.so + 0x9129b ← 0x9b685` (same offsets as in B-132 B6),
  called from `Gpu::render`'s `vkQueueSubmit2` on the first frame. Venus offers every dmabuf
  extension, but the per-image timeline semaphore exported as opaque fd (for drm-syncobj) is not
  supported there; signalling it crashes the driver. `LUNEO_RENDER=shm` already worked.
- The probe now asks `vkGetPhysicalDeviceExternalSemaphoreProperties` (timeline, opaque fd) and
  Venus answers "not exportable":
  `luneod: render path: shm on Virtio-GPU Venus (AMD Radeon 860M Graphics (RADV KRACKAN1)); no dmabuf: Virtio-GPU Venus (…) lacks exportable timeline semaphores (opaque fd), copy per frame`.
  The OSD and the lock screen render (paint avg 2.4 ms for the OSD); no crash.
- radv on the author's machine passes the check: dmabuf + explicit sync as before (`luneo-lock --snapshot`
  on the author's display, no surface: `render path: dmabuf on AMD Radeon 860M Graphics (RADV KRACKAN1), explicit sync`).

## Open

- Damage-only copies (the panel redraws the whole card per keystroke anyway).
- Importing the memfd as Vulkan host memory (`VK_EXT_external_memory_host`) would save the CPU
  copy; not needed at the measured cost.
