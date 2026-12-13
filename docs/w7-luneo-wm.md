# W7: capture on luneo-wm, luneo's own portal, screen sharing

W7 of B-133 (B-139) makes everything that looks at the screen work on luneo-wm: luneod's
screenshots and recordings, the agents' screen tools, the panel's window snapshots, and screen
sharing for other apps through an xdg-desktop-portal backend of luneo's own. The Hyprland path
is unchanged (capture there still goes through Hyprland's protocols).

## Protocols in luneo-wm

- `ext-image-capture-source-v1` with output sources and foreign-toplevel sources,
  `ext-image-copy-capture-v1` (sessions, frames, damage, cursor sessions) and
  `ext-foreign-toplevel-list-v1` (`crates/wm/src/capture.rs`, `toplevels.rs`; the list names
  every window and title, so it is privileged like capture).
- Toplevel identifiers are luneo's window ids as luneod names them (`0x<id hex>`), so
  `luneo_wm_v1` ids, luneod addresses and capture sources line up without a lookup table.
- Buffers: shm (XRGB8888, ARGB8888) and dmabuf (ARGB/XRGB/ABGR/XBGR of the renderer's render
  formats, on the render node named in `dmabuf_device`). dmabuf frames render straight into the
  client's buffer; shm frames render into a texture and copy rows out.
- An output frame renders the output's picture as it is (world, windows, luneod's layers, the
  cursor on DRM; nested, the host draws the cursor). A window frame renders the window alone at
  its own size and the scale of the output that shows it, also when it is on a hidden island
  (an agent may look at it there).
- Frames wait for damage: a capture asked for while nothing changed is answered after the next
  repaint that changes the source (no polling; idle stays idle). A session whose source goes
  away is stopped; a size change sends new constraints and stops the frame in flight.
- `ext-data-control-v1` for luneod (`clipctl.rs`): the colour picker and the text mode put their
  result on the clipboard with it.
- Lock screen: `capture::capture_blocked(wm)` (= `wm.lock.locked`, lane A's `lock.rs`) is the
  single hook. While locked an output source shows what its screen shows (`lock::elements`: the
  lock surface on black, no pointer), a window source a black frame. Running streams stay open:
  they get that one frame and then nothing (no damage) until the unlock; luneod refuses new
  portal requests and screenshots meanwhile (`control::sealed`).

### Who may capture

Only luneo's own programs: the capture globals are privileged like the virtual keyboard
(`privileged::may_capture`): the client is luneod (its executable is `luneod` and it runs in a
cgroup of a unit that runs luneod: `luneod`, `luneod-dev`, the wm guest units, or it is
luneo-wm's own child), or a child of luneod whose executable is exactly `luneo-rec` or
`luneo-cast` beside luneod's own binary (canonical paths, as for luneo-lock: a copy or symlink
of that name elsewhere, or another program luneod started, is refused). Test switches open
them to every client: `LUNEO_WM_CAPTURE_ANY=1` (capture and the toplevel list: `grim`, a gst
pipeline) and `LUNEO_WM_DATA_CONTROL_ANY=1` (the clipboard: `wl-paste`), like lane A's
`LUNEO_WM_VKBD_ANY` (wtype) and `LUNEO_WM_LOCK_ANY` (other lockers). All four exist only in
debug builds and work only in a nested luneo-wm with `LUNEO_GUEST=1` (`privileged::test_switch`;
scripts/wm-guest.sh sets LUNEO_GUEST=1 and picks target/debug/luneo-wm when WM_ENV holds a
switch); `scripts/check-test-switches-release.sh` (run by scripts/ci.sh and the PKGBUILD's
check()) fails on a release luneo-wm that contains a name.

Other apps get the screen only through the portal (below), after the user chose in luneo's
panel.

## luneod on luneo-wm

- Outputs come from luneo_wm_v1 (left to right, scale per output); windows from luneod's island
  world (`capture/wmlayout.rs`): position on the output whose camera shows most of the window,
  else hidden. Everything that asked Hyprland for clients or the active window asks wmlayout on
  luneo-wm: screenshot targets (monitor, window, region, overlay modes S/T/A/C), MCP
  `screen_capture`/`zoom`/`ocr`/`wait`/`record`, agent window sources, `screen_wait` on a window,
  the panel overview's window snapshots (all windows, also on hidden islands).
- luneo-rec records through the same capture protocol (privileged as luneod's child beside its binary).

## The portal

`org.freedesktop.impl.portal.desktop.luneo` with ScreenCast (v5), Screenshot (v2),
RemoteDesktop (v2) and Access. `contrib/portal/luneo.portal` names it for
`UseIn=luneo`; `contrib/portal/luneo-portals.conf` prefers it for those four interfaces and gtk
for the rest. luneo-wm exports `XDG_CURRENT_DESKTOP=luneo` (W5), so the frontend
(`xdg-desktop-portal`, started on demand, `PartOf=graphical-session.target`) picks it.

### Decision: D-Bus in luneod, streams in a child (luneo-cast)

- The D-Bus side lives in luneod (`capture/portal.rs`): the user's choice is a list in luneo's
  panel, the screenshot and colour picker reuse luneod's capture and overlay, and RemoteDesktop
  needs luneod's virtual pointer/keyboard. A separate portal process would have to talk to
  luneod for all three anyway.
- Each ScreenCast stream is a `luneo-cast` process (`crates/cast`), a child of luneod: PipeWire
  brings its own loop and threads, and its real-time work (60 frames/s of copies) must not stall
  luneod's UI loop or take luneod down with it. luneo-cast captures through
  ext-image-copy-capture (privileged: luneod's child running luneo-cast from beside luneod's
  binary, canonical path, see above) and publishes a
  node (BGRx, memfd buffers it allocates itself) of class `Stream/Output/Video`, not
  `Video/Source`: WirePlumber chooses its default video source (what a camera app opens) among
  `Video/Source` nodes only, and a shared screen must never become that. Portal clients link to
  the node id (a defined target), which works for streams. It dies with luneod
  (`PR_SET_PDEATHSIG` set by luneod before exec and by luneo-cast itself, plus "parent already
  gone" check and EOF on stdin) and with its session (Session.Close → `stop` on stdin, SIGTERM).
  A stream whose source goes away (window closed) ends its process; luneod then closes the
  session (`Session.Closed`).
- Accepted gap: the node lives on the user's normal PipeWire daemon, so any unsandboxed
  PipeWire client of the same user can see and read it while a share runs (as it can read the
  microphone and the cameras: PipeWire gives such clients every permission). Sandboxed clients
  (Flatpak) only reach it through the portal's restricted remote, which lists just the granted
  node. Plan to close it: a WirePlumber access rule (or luneo-cast as a client with
  `permissions` manager rights) that hides `luneo-cast` nodes from every client but the one
  whose remote the portal opened; until then the stream only exists between the user's choice
  and Session.Close.

### The user's choice

- ScreenCast/RemoteDesktop `Start`, interactive `Screenshot` and `AccessDialog` open the panel
  with a question and one row per choice: every screen, "A region…" (drawn with the capture
  overlay; the stream is that rectangle of the output), every window (also on hidden islands),
  and "Don't allow", which is selected: Enter alone never shares anything, and a pick in the
  first 300 ms after the question appeared is ignored (an Enter meant for something else).
  Enter on another row is the approval; Esc, closing the panel, opening another panel mode or
  query, or 120 s without an answer is "no" (response 1).
- Agents can't answer it: while a question waits, agent mouse/keyboard input is refused
  (`control::blocked`), `panel.type` refuses, and the rows are no registry actions (no MCP
  `run`). `panel_show` with a query replaces the question and so cancels it.
- Only xdg-desktop-portal may call the backend: every `org.freedesktop.impl.portal.*` call
  (Start, Notify*, Session.Close …) must come from the unique name owning
  `org.freedesktop.portal.Desktop`, else AccessDenied. Otherwise any program on the session bus
  could claim `permission_store_checked` or inject input into another app's session. When the
  frontend goes away (NameOwnerChanged from the bus itself; one sent directly by a client is
  ignored), every session, its streams and devices end.
- The client giving up (Request.Close) ends what it asked for at every stage: the question, the
  region overlay, a stream still starting (its luneo-cast is stopped), PickColor's overlay.
- A session counts as started only once its stream runs (or, RemoteDesktop alone, once allowed):
  a failed Start allows no input.
- While the screen is locked or a polkit dialog is up (`control::sealed`) new requests are
  refused (response 2).
- A non-interactive screenshot (`interactive=false`) goes through the frontend's permission
  check: the first time it asks with `AccessDialog` (in the panel), afterwards its permission
  store answers and luneod takes the focused output without a second question.
- RemoteDesktop: keyboard and pointer only (no touch), injected through luneo-wm's virtual
  pointer (absolute motion per stream: the stream's output, or the window's current place) and a
  virtual keyboard with the default keymap (keycodes and keysyms). Devices are dropped with the
  session. RemoteDesktop without ScreenCast offers only "Allow control of …". Remote input is
  dropped while luneo itself asks or shows something it must not answer: a portal question, an
  AI confirmation, the panel's "Enter again to confirm", polkit, the lock screen
  (`control::blocked`), or the capture overlay. Releases (button/key up, scroll end) always go
  through, so nothing stays held.
- No restore tokens yet (`persist_mode` 0): every session asks.

### Testing (wm guest)

`scripts/portal-test.py serve` runs the frontend on the wm guest's private bus with the files
from `contrib/portal`; `cast monitor|window [--frames DIR|fake] [--n N]`, `shot`, `color`,
`remote --move X,Y --click --type TEXT` act as a client; the choice is made in the guest
(`scripts/wm-guest.sh run wtype -k Return`). Frames come only through the portal's restricted
PipeWire remote, so a wrong node id can't reach another source (a camera).

Pitfalls found on the way:
- `pipewiresrc` with `path=`/`target-object=` that doesn't resolve falls back to the default
  video source (a webcam!) unless `stream-properties="props,node.dont-fallback=true"`; target by
  `object.serial` or node name, or use the portal's fd. Never point a test consumer at a bare
  node id on the user's PipeWire.
- A stream with `ALLOC_BUFFERS` must give every buffer its memory in `add_buffer` (memfd, type
  MemFd); otherwise the data type stays MemId with fd −1 and consumers get empty buffers.
- `pipewiresrc ! fakesink` (caps ANY) fails with "defined target not found"; give caps
  (`video/x-raw,format=BGRx`).
- `Message::duplicate()` (dbus-rs) resets the serial: a reply built from the copy aborts libdbus
  (`reply_serial != 0`). Deferred replies keep the call's `method_return()`.
- The first `wtype` key after luneod (re)started its own virtual keyboard arrives with the
  previous keymap (wtype's code 1 = Escape): luneo-wm sends the new keymap only after the key.
  Tests send a harmless key first. (luneo-wm, lane A.)
- luneo-cast sends a capture to PipeWire in the process call the frame triggers; with no free
  buffer then (a slow consumer) the frame waited for the next one. A source that then stops
  changing (a locked screen) left the stream on the frame before: the pacing timer now
  triggers again until the newest capture went out.
- An empty virtual keyboard keymap (`size` 0) made Smithay pass `size - 1` to xkbcommon: a panic
  in a debug luneo-wm (it happened twice in the lock tests, client not identified), a read past
  the mapping in release. luneo-wm ignores such a keymap (`vkbd.rs`).
- Lock tests need a debug luneo-wm and luneo-lock: `WM_BIN=target/debug/luneo-wm
  WM_ENV="LUNEO_GUEST=1 LUNEO_WM_TEST_LOCK_INPUT=1 LUNEO_WM_VKBD_ANY=1"
  GUEST_ENV="LUNEO_LOCK_BIN=target/debug/luneo-lock LUNEO_LOCK_FAKE_PASSWORD=…"
  scripts/wm-guest.sh start`; `restart` needs WM_BIN again (else it copies the release binary).
  PNG frames of long streams fill /tmp quickly: delete them after each run.

## Numbers (wm guest 1600×900, nested, host load 3–7)

- Screenshot latency: the capture itself (request → frame ready) 1.4–1.6 ms median when the
  output has a fresh frame; a request on a changing screen waits up to one refresh for the next
  repaint (median 15 ms at 60 Hz). MCP `screen_capture` end to end (process start, grab, JPEG):
  320–530 ms.
- Sharing a 60 fps video (mpv testsrc, whole output) through the portal: 600 frames in 10.0 s
  (59.9 fps). CPU (% of one core): luneo-wm 10.8 (5.2 without sharing: +5.6 for the shm read-back),
  luneo-cast 3.0, luneod 0.0, the gst consumer 0.5.
- Static screen while shared: frames only on damage (a static window: 1 frame in 20 s).
- Idle with the portal served, no agents, 30 s: 0 commits, 0.30 wakeups/s, 0 CPU ticks.
- Recording on luneo-wm (W7, mpv probe): 10.8 s, 52 fps, 565 frames, encode 14 ms average.
- Lock with a running share (debug wm guest, 3 runs each): a window stream gets one black frame
  while locked and the window again after the unlock; a monitor stream shows the lock screen
  (clock and password field, no desktop) and the desktop again after the unlock. Screenshot and
  a new ScreenCast while locked: response 2, "refused while the screen is locked".

## Open

- Cursor: output frames paint the cursor only on DRM; cursor sessions exist but are stopped
  right away (no client of luneo uses them). ScreenCast's cursor modes: hidden or embedded only.
- dmabuf for luneo-cast (zero copy to the consumer) and for luneo-rec; luneo-cast uses shm.
- Restore tokens for ScreenCast/RemoteDesktop. A stream keeps the size it started with: a window
  that grows or moves to an output of another scale is cropped or padded with black (renegotiating
  the PipeWire format is not done yet).
- Off-screen windows get frame callbacks throttled; a captured hidden window may update slowly.
