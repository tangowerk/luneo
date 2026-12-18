# B-141 step 2: luneo-wm on the CPU (Pixman)

luneo-wm draws with GLES (Smithay's GlesRenderer on GBM/EGL) or, without a usable GPU, with
Pixman on dumb buffers. Decisions: SPEC 2026-12-17 "B-141 W9-Rest".

## Choice

`[render] backend = "auto" | "gles" | "pixman"` in luneo.toml (read at luneo-wm's start; a change
needs a new login; `LUNEO_WM_RENDER` overrides it for tests). `auto` takes GLES unless EGL/GBM
fails or GL_RENDERER is a software rasteriser (llvmpipe, softpipe, swrast): drawing through
llvmpipe costs more CPU than Pixman. `gles` fails the start instead of falling back.

`[render] overlay_planes = false` (default; read per frame): frames use the primary plane (direct
scanout of a fullscreen game) and the cursor plane, never overlay planes. With overlay planes a
window vanished for one frame on amdgpu when right/middle clicks were spammed into it (2026-12-18).

luneo-wm writes what it chose to `$XDG_RUNTIME_DIR/luneo-wm-render` (`gles\t<GL renderer>` or
`pixman\t<why>`); `luneo doctor` shows it as "Compositor drawing" (warn on Pixman).

## Code

- `crates/wm/src/gfx.rs`: trait `Gfx` (what luneo-wm needs of a renderer, implemented for
  GlesRenderer and PixmanRenderer): `EFFECTS`, the corner/tone shader, `draw_clip`, fades
  (`remember`, `ghost_elements`), capture offscreen buffers. `staircase()` cuts rounded corners
  in whole pixels for the shader-free clip.
- Every element type (`MapElement<R>`, `DrmElement<R>`, `SplitElement<R>`, `Clip<E>`, `Tile<R>`)
  and builder is generic over `R: Gfx`.
- `udev.rs`: trait `Stack` (renderer, allocator, exporter): `GlesStack` (GBM) and `PixStack`
  (dumb buffers, `DrmDeviceFd` as exporter); `Gpu<S>`, `Head<S>`; `AnyGpu` holds one; the
  functions that touch the GPU are `*_s::<S>`, the public entry points dispatch with `on_gpu!`.
- capture.rs: `capture_with::<R>`, Pixman captures into shm only (no dmabuf constraints).

## Pixman mode

Windows, layers, the lock, the cursor, captures and the zoom work. Rounded corners as a pixel
staircase (no antialiasing), the modal dimming as a black veil; no grey/flash focus tone, no
fades (`look.cpu`), no direct scanout, no async flips, no linux-dmabuf global (clients send
shared memory; luneod uses its wl_shm path, B-134).

## Checks (2026-12-17, os-tester CachyOS VM, virtio-gpu)

| Check | Result |
|---|---|
| GLES on DRM (virgl) after the refactor | ok: windows, background, two kitty windows |
| `backend = "pixman"` | ok: "drawing on the CPU (Pixman): pixman asked for", windows, corners cut |
| `auto` with Mesa on llvmpipe (`GBM_ALWAYS_SOFTWARE=1`) | ok: "only a software rasteriser (llvmpipe …)" → Pixman |
| Screenshot (`luneo capture screenshot monitor`) on Pixman | ok: full picture, corners as staircase |
| Pixman idle | 0 CPU ticks and 0 context switches in 10 s, 17.3 MB PSS |
| `luneo doctor` | "Compositor drawing" warn with the reason; luneod "Render path" shm |
