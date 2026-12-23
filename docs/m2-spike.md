# M2 rendering spike (2026-12-02)

Info panel (top strip + right column, sample content from the M1 mockup) as two Wayland
layer surfaces on the live Hyprland 0.56.2 session, eDP-1 1920x1200 @ scale 1.25
(AMD Radeon 840M/860M, Mesa 26.2.5). Code in `spike/`, measurement script `spike/measure.sh`.

## Variants

| Crate | What |
|---|---|
| `spike/common` | Shared Wayland part: sctk 0.21 layer surfaces, wl_shm pool, fractional-scale-v1 + viewporter, calloop timer (clock), signals (USR1 metrics, USR2 hide/show), offscreen `--bench` |
| `spike/own` | Own CPU renderer: tiny-skia (shapes) + cosmic-text/swash (text), font db limited to the 3 theme fonts |
| `spike/slint` | Slint 1.19 software renderer on a minimal custom platform, UI in `ui/panel.slint` |
| `spike/gpu-floor` | EGL + GLES2 context, same two surfaces, one glClear each: lower bound for any GPU renderer |

## Results

| | own (CPU) | Slint (CPU) | GPU floor (EGL, clear only) |
|---|---|---|---|
| PSS shown / hidden | **4.4 / 3.9 MB** | 7.7 / 7.2 MB | 16.2 MB (8.8 anon + 7.3 libs) |
| Threads | 1 | 1 | 10 |
| Idle (minute clock) 30 s | 0 wakeups, 0 % CPU, 0 commits | 0 wakeups, 0 % CPU | 0 wakeups |
| Clock every second | 2 wakeups/s, 0.033 % CPU | 2 wakeups/s, 0.033 % CPU | – |
| First frame / show from hidden | 4.7 / 1.4 ms | 3.1 / 2.3 ms | 20 ms / – |
| Full repaint strip / column (offscreen, 1.25) | 0.11 / 0.33 ms | 0.07 / 0.26 ms | – |
| Binary (stripped) | 3.1 MB | 7.6 MB | – |

Notes:
- Slint with a fontique collection restricted to 3 files read into the heap was *worse* (11.8 MB);
  its default system scan mmaps lazily. Slint's extra ~3 MB is framework (anon +1.6, binary +1.7).
- The GPU floor maps libLLVM, libgallium, libdrm, X11/xcb into the process.
- Glass blur: Hyprland ignores layer-rule blur while `decoration:blur:enabled = false` (the author's config).
  With blur on at runtime, Glass looks like the mockup. Hyprland CPU with the Glass panel shown:
  0.2–1.9 % blur off vs 2.3–2.4 % blur on, measured while the author was active (noisy, verify idle).

## Decision

The author chose an **own GPU renderer on Vulkan** (details in SPEC.md, 2026-12-02). The real GPU cost
is validated in M2b; threshold 40 MB PSS visible and zero idle wakeups.
