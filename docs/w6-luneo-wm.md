# W6: XWayland, lock, idle, nightlight, displays off

W6 of B-133 (B-138) gives luneo-wm what a daily session needs besides windows: X11 apps, the
lock screen, idle timeouts with inhibitors, the nightlight and switching displays off. luneod
needs almost nothing new: it already spoke these protocols to Hyprland.

## XWayland (`crates/wm/src/xwayland.rs`)

> Superseded by W10a (docs/w10a-xwayland.md): luneo-wm now runs Xwayland itself and is its
> window manager; xwayland-satellite is gone. The text below is the W6 state.

- luneo-wm does not embed an X server. It runs **xwayland-satellite** (an ordinary Wayland
  client that starts Xwayland rootless and maps X windows to xdg toplevels), like niri.
- **On demand**: at start luneo-wm takes a free X display number (lock file `/tmp/.X<n>-lock`,
  sockets `/tmp/.X11-unix/X<n>` and the abstract `@/tmp/.X11-unix/X<n>`; a lock file of a dead
  pid is taken over) and exports `DISPLAY=:N` with the session's variables. The first X client
  that connects starts `xwayland-satellite :N -listenfd …` with the listening sockets; until
  then no X server runs (no memory, no wakeups for sessions without X apps). The satellite stays
  up after the last X client closes (it has no idle exit); if it exits, luneo-wm listens again,
  and after three exits within 10 s it gives X up for the session (logged).
- Why not at session start: most of the author's apps are Wayland; an always-running Xwayland costs
  memory and a process for nothing. The first X window takes ~0.3 s longer to appear.
- `LUNEO_WM_XWAYLAND=0`, or no `xwayland-satellite` in PATH: no X display, DISPLAY unset.
- X windows are xdg toplevels of the satellite, so they follow the island rules like Wayland
  windows: dialogs (transient for a parent) float on the parent's island. Their pid is the
  satellite's, not the app's (luneod's pid-based routing sees one process for all X apps).
- On SIGTERM/SIGINT/SIGHUP luneo-wm quits like Super+Shift+Escape: the X lock file and sockets
  are removed, the session's variables unset. Children start with an empty signal mask.

## Lock (`crates/wm/src/lock.rs`, ext-session-lock-v1)

- Only the luneo-lock process luneod started may lock: luneod announces its pid
  (`luneo_wm_v1.expect_locker`, v4; also after a luneod restart that adopts a lock), and
  luneo-wm checks at the lock request that the client is that pid, its parent is luneod and its
  binary is `luneo-lock` beside luneod's (in a test guest: luneod's `LUNEO_LOCK_BIN`). Anything
  else is refused with one log line. The expectation ends at unlock. `LUNEO_WM_LOCK_ANY=1` opens
  it for any client (tests; debug luneo-wm in a guest only since W7). luneo-lock goes
  non-dumpable only after binding its globals: luneo-wm reads `/proc/<pid>/exe` of the client,
  which a non-dumpable process hides.
- Lock: at once nothing but the lock surfaces and black is drawn on every output (outputs
  without a lock surface yet are black), keyboard and pointer grabs end, a drag and the map
  close, the keyboard goes to the lock surface, the cursor is reset to the default (only the
  lock client may set a cursor image while locked). `locked` is sent once every output has
  queued a locked frame (outputs that are off count); a failed frame is retried (16 ms doubling
  to 1 s). On a VT return while locked the CRTCs go dark before the next locked frame.
- While locked: only the lock surfaces get input; luneo-wm's own binds are off (VT switch
  stays); of luneod's bindings only those it marked `locked` (`set_bind_flags`, from
  `locked = true` in luneo.toml, like Hyprland's `bindl`: volume, brightness, media, keyboard
  light, eject, the agent kill switch) run; popups are dismissed; the map does not open.
  Virtual keyboard and pointer input is dropped (no agent typing into the password field);
  debug builds in a test guest can let it through (`LUNEO_GUEST=1 LUNEO_WM_TEST_LOCK_INPUT=1`).
- **Fail-safe**: when the locker dies without unlocking (crash, kill -9), the session stays
  locked and black (`the locker is gone; the session stays locked`). A new locker that asks to
  lock takes over (`allow_session_lock_restore` semantics) and gets `locked` once every output
  shows a locked frame (normally at once). luneod
  restarts luneo-lock when it dies. Only the current locker can unlock (`unlock_and_destroy`
  from another lock object, or before `locked`, is a protocol error), and a second lock while a
  locker lives is refused (`finished`).
- Unlock: the windows come back, focus returns to the window (or layer) that had it.
- For captures (W7): when `wm.lock.locked`, a frame of an output must be built from
  `lock::elements(wm, renderer, output)` (lock surface + black), never from the windows.

## Idle (`crates/wm/src/idle.rs`)

- ext-idle-notify-v1 (v2: `get_input_idle_notification` ignores inhibitors) and
  zwp_idle_inhibit_manager_v1 from Smithay. Activity: every input event (keyboard, pointer, touch, gestures, tablets; not the lid switch) and the
  virtual pointer. The virtual keyboard does not count (Smithay delivers it straight to the
  focus), so luneod's own key injection does not reset idle timers (M8f agent input).
- An inhibitor holds only while its surface is alive and shown (a window on an output, or a
  layer surface); a minimised or off-screen video does not keep the screen on.

## Nightlight (`crates/wm/src/ctm.rs`, hyprland-ctm-control-v1)

- luneo-wm offers Hyprland's CTM protocol, so luneod's nightlight works unchanged (one code path
  for both compositors). Only luneod may bind it; a second manager gets `blocked`.
- DRM: the matrix goes to the CRTC's `CTM` property (S31.32 sign-magnitude blob); a CRTC
  without CTM gets a legacy gamma ramp with the matrix's diagonal. Identity clears it. The
  matrix is reapplied when an output appears and after a VT switch back; when luneod goes away
  all outputs are reset.
- Nested: nothing is applied (debug log); luneod reports success.
- virtio-gpu (the test VM) has neither CTM nor a gamma ramp: luneo-wm logs
  `ctm <output>: the CRTC has neither CTM nor a gamma ramp`. Not checked on real hardware yet
  (docs/w8-probe.md 6.1).

## Displays off (`crates/wm/src/power.rs`, wlr-output-power-management-v1)

- luneod's idle chain (`screen_off_after_s`) switches displays off through this protocol on
  luneo-wm (`crates/luneod/src/outpower.rs`), through `dpms off` on Hyprland as before.
- DRM: off clears the output (no plane, CRTC inactive), on resets its buffers and renders.
  Any input switches every output back on (like Hyprland), then luneod's `resumed` follows.
- Nested: recorded only (introspect still says `screens_off`).

## Tested

- wm guest (nested): xeyes and a GTK X11 app with a dialog (floats, focused, closing returns
  focus); lock/unlock with the guest's fake password, two outputs (split), kill -9 of the locker
  with luneod stopped (stays black, typed text goes nowhere), new locker takes over; idle with
  `screen_off_after_s = 30`, `lock_after_s = 45`; mpv holds an inhibitor; nightlight on/off.
- VM (os-tester, virtio-gpu, DRM): lock/unlock with the VM user's PAM, kill -9 of the locker,
  display off by the idle chain and back on at a pointer move, X app in the session (`luneo-session`
  exports DISPLAY), clean environment and X files after quitting.

Real hardware (CTM on a real CRTC, lock and displays off on two DRM outputs): docs/w8-probe.md
6.1–6.3.

## Guest-only test hooks

- luneo-lock's fake password (`LUNEO_LOCK_FAKE_PASSWORD`) exists only in debug builds and only
  with `LUNEO_GUEST=1`; release binaries don't contain it (`scripts/check-lock-release.sh`).
  luneod honours `LUNEO_LOCK_BIN` only in a guest. A guest's lock marker files carry the guest's
  display name, so a guest and the user's luneod never adopt each other's lock.
