# W5: luneo-wm on DRM/KMS, several outputs, the luneo session

W5 of B-133 (B-137) makes luneo-wm a real session: it runs on a TTY with the GPU and the input
devices of the seat, drives every connected output, and starts from a login manager as "luneo"
with luneod inside. The nested (winit) backend stays for development and the wm guest.

## Backends

- `luneo-wm --backend drm|winit`. Default: winit inside a graphical session (`WAYLAND_DISPLAY`
  or `DISPLAY` set), else drm. `--session` implies drm (see Session).
- **drm** (`crates/wm/src/udev.rs`): libseat opens the session (logind, or seatd), udev names
  the primary GPU (`LUNEO_WM_DRM_DEVICE=/dev/dri/cardN` overrides), libinput reads the seat's
  input devices. One GPU: its KMS device drives the outputs and its render node renders
  (GLES 3 on GBM/EGL, the same `GlesRenderer` and render elements as nested). Outputs on a
  second GPU (laptop dGPU ports, DisplayLink) are not driven yet.
- Smithay's `DrmCompositor` composes each output: it puts a client buffer straight on a plane
  where it can (direct scanout, see below), the pointer on the cursor plane, and composes the
  rest with GLES. `LUNEO_WM_NO_SCANOUT=1` turns plane use off (always compose; for comparing).
- linux-dmabuf v4 with feedback naming the render node (luneod picks its Vulkan device from it),
  shm formats as the renderer reports them.

## Frames

- Nothing renders while nothing changes: a commit, input or a flight asks for a frame; each
  output renders only when its picture changed (damage), then queues the frame for its next
  vblank. While a frame is queued, further changes wait for that vblank and render right after
  it (one frame in flight per output).
- Frame callbacks go out at the vblank that showed the frame, so clients draw at the output's
  real refresh (W1–W4 nested: a 60 Hz timer). A frame without damage still answers the clients'
  frame callbacks, after one refresh.
- Flights render one frame per vblank of the active output (the camera moves at each vblank);
  windows other outputs show get their frame callbacks from those outputs.
- `LUNEO_WM_STATS=1` logs per output every 10 s with frames: frames, longest gap between two
  back-to-back frames, frames later than 1.5 refreshes (`late`: only back to back; `slow`: also single ones, from the
  render's begin to the page flip, the first five of each 10 s as `slow frame` lines), VRR state. `LUNEO_WM_DEBUG=1` logs every
  render.

## Several outputs: one archipelago, a camera per output

- Every output is a camera onto the same world (SPEC). The output the pointer is on is the
  *active* one: its camera is `Wm::camera`; flights, the map and fullscreen happen there. The
  other outputs keep a parked camera resting on their island (`crates/wm/src/screens.rs`).
- Outputs sit side by side in the screen layout (left to right, in the order they came); the
  pointer crosses from one to the next there. Moving onto another output makes it the active one
  (the camera of the one left lands where it was going and parks).
- Focus: focusing a window whose island another output shows makes that output the active one
  (the pointer goes to its middle) instead of flying the active camera away. Island windows
  have one size everywhere: the smallest output's work area limits it (so a window fits wherever
  a camera shows it).
- Keys (luneo-wm's own): Super+Alt+Left/Right: the output beside becomes the active one, the
  window its camera shows in the middle gets the focus. Super+Alt+Shift+Left/Right: the focused
  window goes to the island the output beside shows, focus and pointer follow it.
- luneo_wm_v1 `camera` events: one per output (the active one last), as the protocol already
  described ("the world rectangle an output shows"); luneod ignores them so far.
- Layer surfaces go on the output the client names (luneod puts its background on every output),
  else the active one; keyboard focus for top/overlay layers looks at all outputs.
- Hotplug: an output that goes away takes its camera along; windows stay where they are in the
  world. When it was the active one, the next output takes over and its camera flies to the
  focused window. A new output shows an island no other camera shows (else the active one's).

## Per-output options (until W8 moves them to luneo.toml)

`LUNEO_WM_OUTPUTS="NAME:opt=…,opt=…;NAME:…"` (the session script passes it on), e.g.
`DP-2:mode=3440x1440@100,vrr=fullscreen;eDP-1:scale=1.5`:

- `mode=WxH[@Hz]`: the mode with that size closest to that refresh (default: the preferred
  mode).
- `scale=S` (0.5–4, default 1).
- `vrr=off|on|fullscreen` (default off): `on` keeps VRR on; `fullscreen` turns it on only while
  a fullscreen window is shown alone on that output (games, video) and off on the desktop, where
  luneo-wm draws only on changes anyway. Only on outputs whose connector says `vrr_capable`
  (else logged and off).
- `tearing=off`: no async flips on that output. Since W10c fullscreen games that ask for tearing get
  them by default (docs/w10c-tearing.md).

## Direct scanout

When a fullscreen window is shown alone (W4's `Wm::fullscreen_shown`), the frame holds only the
overlay layers, the window's surfaces and the black behind it
(`backend::fullscreen_elements`). The DrmCompositor then puts the window's buffer on the
primary plane when it covers the output, is opaque, and its format/modifier can be scanned
out (the dmabuf feedback's scanout tranche is not sent yet: clients allocate for rendering,
which on AMD usually still scans out). The cursor goes on the cursor plane; a single overlay
surface (a notification) may land on an overlay plane or force composition.

## The luneo session

Files in `contrib/session/` (luneo-git installs them):

- `/usr/share/wayland-sessions/luneo.desktop`: "luneo" in the login manager, runs
  `luneo-session`.
- `luneo-session`: imports the login session's variables (XDG_SESSION_ID, XDG_SEAT, XDG_VTNR,
  locale, XCURSOR_*, XKB_DEFAULT_*, LUNEO_WM_OUTPUTS) into the user manager, starts
  `luneo-wm.service` and waits for it; afterwards stops the session (`luneo-wm-shutdown.target`)
  and removes the variables again. From a TTY: just run `luneo-session`.
- `luneo-wm.service`: `Type=notify`, `BindsTo=graphical-session.target`,
  `Before=graphical-session.target`, `Wants=luneod.service`. luneo-wm (`--session`) puts
  WAYLAND_DISPLAY, XDG_CURRENT_DESKTOP=luneo, XDG_SESSION_TYPE=wayland and LUNEO_WM=1 into the
  systemd and D-Bus activation environments, then reports ready; graphical-session.target and
  luneod (`After=graphical-session.target luneo-wm.service`: the second part matters when the
  target is up already) follow.
- Quitting luneo-wm (Super+Shift+Escape) ends the session: back to the login manager or TTY.
- One graphical session per user: the user manager is shared, so a second session would take
  over the first one's graphical-session.target and stop it on exit (seen in the VM with Plasma
  on tty1). `luneo-session` refuses while `graphical-session.target` is active.

## VT switching

Ctrl+Alt+F1…F12 switch VTs through libseat (also with the map open). Leaving: input and
scanout stop (libinput suspended, DRM paused). Coming back: libinput resumes, the DRM state is
restored, outputs are rescanned (one may have changed meanwhile) and every output redraws.

## Privileged clients

The virtual keyboard (`zwp_virtual_keyboard_manager_v1`, typing as the user) is only offered to
luneod (`crates/wm/src/privileged.rs`): the client's process runs a binary named `luneod`
(`/proc/PID/exe`) and was started as luneod: it lives in the cgroup of `luneod.service`,
`luneod-dev.service` or the wm guest's `luneo-wm-guest[-N].service`, or it is luneo-wm's own
child (`--exec luneod`). A copied or symlinked binary run by hand is refused (tested: wtype
renamed to luneod). What remains: a process of the same user can edit the user unit or ptrace
luneod, as on any desktop that trusts its user; the pid is the one at connect time
(SO_PEERCRED; wayland-server exposes no pidfd). `LUNEO_WM_VKBD_ANY=1` opens it to every client
(tests with wtype; `WM_ENV=LUNEO_WM_VKBD_ANY=1 scripts/wm-guest.sh start`; debug luneo-wm in a
guest only since W7, see docs/w7-luneo-wm.md).

## Test beds

- Nested, two outputs: `WM_ENV=LUNEO_WM_SPLIT=2 scripts/wm-guest.sh start` splits the window
  into LUNEO-1 (left) and LUNEO-2 (right). Super+Ctrl+Alt+O unplugs/replugs LUNEO-2 (split mode
  only). `luneo-wm msg state` lists every output's camera (`cameras`), `msg pointer X Y` takes
  layout coordinates.
- VM (os-tester): `scripts/vm-wm.sh bundle` on the host, copy the bundle in, `sh vm-wm.sh install
  BUNDLE`, then `tty direct|session`, `go` (tty3 with autologin), `unplug`/`replug` (sysfs
  connector status). The script refuses everything but `bundle` outside a VM.
- The os-tester VM has one head (`virtio-vga-gl` without `max_outputs`): DRM there covers one
  output, unplug/replug of it, VT switching and the session; two outputs are covered by the
  split test bed (same `screens.rs` code) and the hardware check list.

## Results (VM, 2026-12-13)

os-tester CachyOS VM (virtio-gpu with virgl/venus, one head `Virtual-1` 1280×800, QEMU usb
tablet + keyboard), bundle from `scripts/vm-wm.sh`:

| Check | Result |
|---|---|
| TTY start (`luneo-wm --backend drm --exec luneod`, tty3 autologin) | ok: GPU card1, output Virtual-1, luneod "on luneo-wm" |
| `luneo-session` from tty3 | ok: luneo-wm.service (notify) → graphical-session.target → luneod; polkit agent registers (right session) |
| Login manager entry (plasmalogin, `Session=luneo`) | ok: session Desktop=luneo, Type=wayland; quitting returns to the greeter |
| Panel, kitty on an island, keyboard, pointer | ok |
| VT switch (Ctrl+Alt+F1 to Plasma, Ctrl+Alt+F3 back) | ok: "session paused/active", picture back, typing without stuck modifiers |
| Quit (Super+Shift+Escape) | ok: tty3 console back; session: units inactive, environment cleared, no processes left |
| Unplug/replug (sysfs + uevent) | ok: windows kept, camera back, luneod's background back (after the fix below) |
| Virtual keyboard | `wtype` gets "does not support the virtual keyboard protocol"; luneod keeps it |
| Idle 30 s (luneo-wm, kitty + luneod) | 0.07 wakeups/s, 0 CPU ticks, no frames; PSS 29.7 MB |
| Flights (75 Hz mode) | 18–29 frames per 0.55 s flight, max gap 36–67 ms: the VM's page flip completes only when QEMU took the frame (egl-headless), so pacing needs hardware (check list 6) |
| Nested (winit) | W2/W4 flows in guest a: float, fullscreen, grid, flight (36 frames/552 ms, max gap 21 ms), map, Super-drag; idle 1.2 wakeups/s, PSS 28.9 MB (W4: 2.6/s, 28.6 MB) |

Found in the VM and fixed: luneod started before the compositor when graphical-session.target
was up already; a second session stopped the first one on exit; luneod recreates its background
on `closed` before it sees the output's global go, so luneo-wm now closes layer surfaces asked
for an output that is gone; virtio-gpu sends no uevent for a forced connector status
(`vm-wm.sh` triggers one); a fresh system lacks `libseat.so.1` (`seatd` is in the depends).

## Hardware check list (the author's laptop, with the master)

Superseded by the one ordered probe checklist in docs/w8-probe.md (every item below is in it,
with the W6–W8 checks and the way back for each risky one); kept for the history.

Only on real hardware; luneo-wm must not run on the author's TTYs before this is done together. Start:
log out of Hyprland (or Ctrl+Alt+F3 and log in), then
`LUNEO_WM_STATS=1 LUNEO_WM_OUTPUTS="DP-2:mode=3440x1440@100;eDP-1:scale=1.5" luneo-session`
(session.log: `journalctl --user -u luneo-wm -b`). The way out: Super+Shift+Escape.

1. **Outputs**: DP-2 3440×1440@100 and eDP-1 at 1.5 come up (log lines `output DP-2 …`), both
   show luneod's background; pointer crosses at the edge between them in the order logged.
2. **Cameras**: two kitty on different islands; Super+Alt+Left/Right focuses the other output,
   Super+Alt+Shift+Left/Right sends a window there; clicking a window on the other output works
   without a flight on either output. Text sharp on both (mixed scales).
3. **Hotplug**: DP-2 cable out and in: windows stay, the focused one stays in view on eDP-1, DP-2
   comes back showing an island.
4. **VT switch**: Ctrl+Alt+F2 and back (Ctrl+Alt+F3 or wherever the session runs): picture and
   input back, no stuck modifier (type a few letters, Super+arrows).
5. **Idle and PSR**: nothing moving, 30 s: `stats` lines stop (no frames); eDP-1 stays
   frames=0 while a video plays on DP-2 (the PSR pitfall: a commit on an idle eDP-1 made DP-2
   drop frames under Hyprland).
6. **Frame pacing**: flights between islands on DP-2: `stats DP-2 … max_gap_ms` ≈ 10 (100 Hz),
   `late=0`; flight events (`luneo-wm msg watch`) max gap ≈ 10 ms.
7. **Direct scanout**: `mpv --fs` (or a game) fullscreen on DP-2, alone: GPU load lower than
   with `LUNEO_WM_NO_SCANOUT=1`; `sudo cat /sys/kernel/debug/dri/*/state` shows the primary
   plane's fb with the video's size/format (not luneo-wm's swapchain).
8. **VRR**: `LUNEO_WM_OUTPUTS="DP-2:mode=3440x1440@100,vrr=fullscreen"`: log says
   `vrr Fullscreen (Supported…)`; a fullscreen game: the monitor's OSD shows the refresh
   following the fps, `stats … vrr=true`; back on the desktop `vrr=false`. `vrr=on` keeps it on.
9. **Tearing**: see docs/w10c-tearing.md.
10. **Input latency**: typing and pointer feel as on Hyprland (same machine, same app); if in
    doubt, a 240 fps phone video of a key press vs. the glyph, Hyprland vs. luneo-wm.
11. **Session**: "luneo" in greetd's/the login manager's list (luneo-git installed): log in,
    luneod and the panel come, Super+Shift+Escape returns to the login manager; `systemctl
    --user show-environment | grep WAYLAND` is empty afterwards.
