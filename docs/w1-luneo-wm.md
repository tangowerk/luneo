# W1: luneo-wm skeleton (nested)

luneo-wm is luneo's own Wayland compositor (Smithay 0.7), replacing Hyprland step by step (B-133,
milestones W1–W9). W1 is the skeleton: it runs nested in a window of the host compositor (winit
backend, GLES) with one output, and luneod runs inside it as a client.

## What is there

- `crates/wm`, binary `luneo-wm [--socket NAME] [--exec CMD]…`; prints `WAYLAND_DISPLAY=…` once it
  listens. Clients it starts get `WAYLAND_DISPLAY`, `LUNEO_WM=1` and no Hyprland/X11 variables.
- Globals: wl_compositor 5, wl_subcompositor, xdg_wm_base, xdg-decoration (server side: no title
  bars), wlr-layer-shell, wl_shm, linux-dmabuf v4 with default feedback (the EGL render node, which
  luneod's Vulkan renderer needs to pick its device), wl_seat (keyboard + pointer), wl_output +
  xdg-output, wl_data_device, primary selection, viewporter, fractional-scale (preferred scale is
  sent at once: luneod sizes its buffers only after it), zwp_virtual_keyboard_v1 (open to every
  client for now; tests type with `wtype`).
- Windows side by side over the work area (layer exclusive zones subtracted), click to focus and
  raise, popups placed inside the output (xdg_positioner unconstrain).
- Layer keyboard focus as in wlroots compositors: a top/overlay surface that wants the keyboard
  gets it when it appears, an exclusive one keeps it (clicks on windows don't take it), the
  active window gets it back when the layer goes away or stops wanting it.
- Rendering only on damage (`OutputDamageTracker`); frame callbacks paced at 60 Hz (Smithay's
  winit backend swaps without vsync).
- Ctrl+Alt+Enter opens a terminal (`$LUNEO_WM_TERMINAL`, else the first installed: xdg-terminal-exec, foot, kitty, alacritty, …).
- luneod: with `LUNEO_WM` set it runs without a Hyprland session and leaves its Hyprland
  features off.

## Test environment

`scripts/wm-guest.sh start|run|shot|restart|log|stop` puts luneo-wm on an invisible headless
monitor of the user's Hyprland (window rule by app_id `luneo-wm-guest`, floating at full size)
with a guest luneod inside (own config, state, Claude dir, private session bus). `run wtype …`
types into it, `shot` captures the headless monitor.

Checked there: luneod's background, toasts and panel render through layer-shell + dmabuf
(implicit sync); `luneo panel show` takes the keyboard, typing reaches the search, two Esc close
it and the keyboard returns to kitty; two windows tile; a GTK4 context menu (Nautilus) opens as a
placed popup.

## Measured (guest, idle, kitty open, panel closed)

- luneo-wm: 34 MB PSS.
- No Wayland traffic at idle (`WAYLAND_DEBUG=server`: 0 messages in 10 s).
- Wakeups: ~0.9/s main thread, ~1.4/s winit's event pump thread: host compositor traffic of the
  nested backend; the DRM backend (W5) has no such thread.

## Not yet (later milestones)

- Pointer input from tests (no virtual pointer protocol yet), popup grabs, interactive move and
  resize, client cursor surfaces (only named cursors, on the host window).
- drm-syncobj (luneod uses its implicit-sync fallback), data-control, idle-notify, foreign
  toplevel list, image capture: luneod's optional protocols for clipboard history, idle, window
  list and screenshots.
- luneod's Hyprland calls have no luneo-wm counterpart yet (private protocol, W2+): workspaces,
  windows and binds are empty or inactive in the panel.
- Islands, camera and flights (W2), world surfaces (W3), DRM/KMS (W5).
