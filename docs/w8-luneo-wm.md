# W8: configuration and the daily switch to luneo-wm

W8 of B-133 (B-140). Three parts: **Config** (the sections and their schema, shared by luneo-wm,
luneod and Setup), **Compositor** (what luneo-wm does with them) and **Migration** (luneod takes
the user's `[hypr]` entries over).

## Config

luneo-wm has its own sections in `~/.config/luneo/luneo.toml`. luneo-wm reads them itself (it
works without luneod) and reloads them when the file changes; luneod checks them with the rest of
the file and writes them (Setup, the migration below). The parser is the small shared crate
`crates/wmconf` (`luneo_wmconf::parse`/`load`), so luneo-wm, luneod and Setup agree on every
name and default. Only these four sections are read by luneo-wm; an unknown key inside one of
them is an error that names the key and its line (luneo-wm keeps its previous config then).

```toml
[[output]]
name = "eDP-1"                  # connector, or "desc:<make model serial>" (a prefix is enough)
mode = "1920x1200@60"           # "WxH" or "WxH@Hz"; left out: the preferred mode
position = "1080x1440"          # "XxY" in logical pixels, negative allowed; left out: automatic
scale = 1.5                     # left out: 1 (luneo-wm doesn't guess from the DPI yet)
vrr = "fullscreen"              # off | on | fullscreen (default: fullscreen, as misc.vrr = 2)
enabled = true                  # false: the monitor stays off

[input]
kb_layout = "de"                # kb_layout/variant/options/model: XKB names; empty = libxkbcommon's default
kb_variant = ""
kb_options = ""
kb_model = ""
repeat_rate = 40                # repeats per second
repeat_delay = 250              # ms before a held key repeats
tap = true                      # touchpads: tap to click
clickfinger = true              # touchpads: two-finger click = right, three = middle
natural_scroll = false          # touchpads and mice
disable_while_typing = true     # touchpads
accel_profile = "adaptive"      # adaptive | flat
pointer_speed = 0               # -1 … 1
scroll_factor = 1.0             # touchpad scrolling × this, 0.1 … 10 (wheels keep their notches)
left_handed = false
focus_follows_mouse = true      # the window under the pointer gets the keyboard

[look]
gap = 0                         # px between two windows (grid islands), at most 200
gap_out = 0                     # px between a window and the screen edge, at most 200
rounding = 6                    # corner radius in px
dim_modal = true                # darken a window while its modal dialog is open
dim_strength = 0.5              # 0 … 1
fade = true                     # windows fade in and out
fade_ms = 170

[[window_rule]]
name = "wow-fullscreen"         # unique; rules are kept and edited by name
enabled = true
match = { app_id = "^steam_app_battlenet$", title = "^World of Warcraft$" }
output = "desc:Example Corp Wide34"   # an [[output]] name
fullscreen = true
# floating = true
# size = "1280x800"             # "WxH", logical pixels
# island = "games"              # name of the island the window goes to
```

- Defaults are luneo's Hyprland look (`assets/hypr/defaults.toml`), so a config without these
  sections looks the same in both sessions.
- Monitor matching: a `desc:` name matches when the monitor's description (make, model and
  serial joined by spaces, empty parts left out) starts with it, as in Hyprland. A connector
  name wins over a `desc:` match (`WmConfig::output_for`, `luneo_wmconf::output_matches`).
- Window rules: `app_id` is the Wayland app_id or the class of an X11 window. Patterns are
  regexes (regex-lite syntax) that must match the whole string. A rule needs `app_id` or
  `title`; every pattern given must match. Rules apply in file order.
- Not (yet) in the schema: transform/rotation and mirroring of outputs,
  opacity/position/tags of windows, shadows, blur, other animations (W9).

## Compositor (luneo-wm)

### Reading and reloading

- Path: `$LUNEO_CONFIG`, else `$XDG_CONFIG_HOME/luneo/luneo.toml`, the same as luneod
  (`luneo_wmconf::default_path`). The wm guest passes its own (`$G/cfg/luneo.toml`,
  scripts/wm-guest.sh).
- Reload: inotify on the file's folder (close-write, moved-to, create, delete: an editor's or
  luneod's atomic rename counts), read 120 ms after the last event of a burst (each event
  re-arms the timer). A folder that doesn't exist yet is watched for on its nearest existing
  parent; a watched folder that is deleted or moved away is watched again when it is back. Only
  the sections that changed are applied; the log says which (`config reloaded (input, look)`).
- A file that doesn't parse keeps the last good config; the error is logged once (again only
  when it changes). So does a file that is empty or missing on reload (a save in progress, or
  removed). At start a bad file means the defaults, a missing file the default config.
- A symlinked luneo.toml (dotfiles; luneod's migration writes through the link): edits of the
  link's target are not seen unless the target lies in the same folder (the link's folder is
  watched), luneod's writes through the link included.

### `[[output]]`

Matching as under Config (connector first, else a `desc:` prefix). On DRM make, model and serial come from the monitor's EDID the way libdisplay-info (and so
Hyprland's `desc:`) names them (`crates/wm/src/edid.rs`): make = the PNP manufacturer name from
`/usr/share/hwdata/pnp.ids` (hwdata, always installed with systemd; without it the three-letter
code), model = the product name descriptor (else `0xPPPP`), serial = the serial string (else
`0xSSSSSSSS`). wl_output make/model now carry these too (before: `luneo` / the connector).

- `mode`: that size at the refresh closest to the one asked for; without `@Hz` the highest at that
  size; no such size: the preferred mode (logged).
- `scale`: none = 1 (luneo-wm doesn't guess from the DPI yet).
- `vrr`: off | on | fullscreen (default fullscreen, as luneo's Hyprland `misc.vrr = 2`); an
  output that can't do VRR logs it only when an entry asked for it.
- `enabled = false`: the output stays dark and gets no camera; if every connected output is
  turned off, the first one stays on (logged).
- `position = "XxY"`: the output's place in the screen layout (logical px; negative allowed).
  Outputs without a position follow left to right after the rightmost edge so far, top at 0. The
  pointer crosses where outputs touch; a gap between them can't be crossed (as on Hyprland).
  wl_output/xdg_output positions report the screen layout (before: world coordinates or 0,0).
- Reload: positions at once; on DRM mode (`DrmOutput::use_mode`), scale, VRR and on/off live.
  A mode change that the driver refuses is logged and applies at the next plug-in.
- `LUNEO_WM_OUTPUTS` (W5) still overrides mode/scale/vrr/tearing per connector, for tests.
- Nested (winit, split test bed): positions apply (pointer crossing, `msg pointer`), mode and
  scale don't (the host window decides; the split halves can't have different scales).
- luneod's view (luneo_wm_v1 v6, A-08, `outputs.rs`): an `output` event for every connected
  connector, also one that is off (no wl_output then), on bind and when description, modes or
  on/off change; `output_removed` on unplug. description = `luneo_wmconf::description` of the
  EDID (what `desc:` matches; empty without EDID), modes = every DRM mode as `WxH@mHz`, preferred
  first, no duplicates; nested: the current size as the one mode, no description.
- `disable_output(name, 1|0)` (luneod only; `LUNEO_WM_OUTPUTS_ANY=1` in a debug test guest):
  runtime off, the same path as `enabled = false` (scan drops the head, windows stay in the
  world, the first output stays on when all are off), so a reload keeps it off. Forgotten on
  unplug, restart and when the luneo_wm_v1 object that set it goes away (tracked by object id:
  with the system libwayland a gone client's ClientId is null in `destroyed`). Nested: only the
  split test bed's LUNEO-2 can go off (also by `enabled = false` now); LUNEO-1 stays on (logged).
  `luneo-wm msg disable-output NAME 1|0 [S]` holds the override S seconds and prints the events.

### `[input]`

`kb_layout`, `kb_variant`, `kb_options`, `kb_model` and `repeat_rate`/`repeat_delay`
(default 40/s after 250 ms, luneo's Hyprland values; before: 25/s after 600 ms). Empty values are
left to libxkbcommon, so `XKB_DEFAULT_*` still work (options only when none are set). A keymap
libxkbcommon can't compile (unknown layout) is logged: at start libxkbcommon's default, on
reload the old keymap stays. A new keymap goes to every client; the virtual keyboard ledger
(A-04) is cleared, since Smithay sent every wl_keyboard the seat keymap (`vkbd::seat_keymap_changed`).

Pointer keys (A-06, DRM session only; nested, the host compositor configures its devices):
`tap`, `clickfinger` (click method: finger count instead of clickpad button areas),
`natural_scroll`, `disable_while_typing`, `accel_profile` (adaptive | flat), `pointer_speed`
(-1 … 1), `left_handed` go to every libinput device that offers the setting (a key a device
lacks is skipped for it), when the device appears and on reload (`inputdev.rs`). Defaults are
libinput's except `tap` (libinput: off) and `clickfinger` (luneo's Hyprland
`clickfinger_behavior = true`). `scroll_factor` is luneo-wm's: it scales finger and continuous
scrolling (touchpads, trackpoints), not wheels, whose notches (v120) stay whole. Hyprland's
`input:scroll_factor` (mice) has no counterpart.

### Games and remote desktops (A-06, `constraints.rs`)

- pointer-constraints v1 (lock, confine) and relative-pointer v1: a constraint holds only for the
  surface whose window has the keyboard and the pointer (inside the constraint's region). It is
  looked up on the pointer's focus surface first (a subsurface can hold one), then on its root
  surface, so a subsurface of a window with a constraint counts as that window. It is
  released when the keyboard moves on, the session locks, the map opens or the pointer leaves the
  surface (Smithay); a persistent one takes hold again on the next motion over it. Locked: mouse
  and touchpad motion only produce relative events (accelerated and unaccelerated deltas from
  libinput); confined: the target is clamped to the constraint surface's own size (a root
  without a buffer size: its window geometry; unknown: the pointer moves freely), a step that
  leaves the region moves along one axis or not at all. Over its own window (subsurfaces
  included) the pointer focus stays on the confined surface (Smithay releases a constraint on
  every leave of its surface, which would end a oneshot one), so subsurfaces are no walls but
  get no pointer events while confined. Another window, luneo's layers (grant questions,
  notifications, panel) or another output under the target get the pointer as usual, which
  ends the constraint (a oneshot one for good). Relative motion goes to the pointer's focus,
  whatever it is (popups, layer surfaces too). A click goes to what lies under the pointer
  after click focus (a held focus or a newly raised window is re-evaluated first). A cursor
  position hint moves the real pointer there while locked (it appears where the game's was).
  Absolute motion (tablets, luneod's virtual pointer `motion_absolute`) is not held. The virtual
  pointer's relative motion is (`luneo-wm msg rel DX DY [N]`). Lid: `SwitchToggle(Lid)` is only
  logged; luneod reads logind's LidClosed.
- keyboard-shortcuts-inhibit v1: an inhibitor is active while its surface's window has the
  keyboard (granted without asking; none while locked or with the map open), and only while
  luneod has a binding flagged `lock` and `always` (`set_bind_flags` bits 4 and 2): without one
  (an older luneod, none, the lock key unbound or rebound under a new id) luneo-wm can't be sure
  the lock key passes, so no inhibitor becomes active. While one is active, luneo-wm's rescue keys (Ctrl+Alt+Return terminal,
  Super+Shift+Escape quit) and luneod's bindings flagged `always` or `locked` run (lock, the agent
  kill switch, volume/brightness/media keys); luneo-wm's other keys and luneod's other binds go to
  the window. VT switching always works. A click on another window ends it (pointer bindings are not inhibited).
- Test client: `cargo build --release -p luneo-wm --example game_client`, then
  `game_client lock|confine|none [inhibit]` in the guest prints every event it gets.

### Activation, hold keys, maximize (A-07)

- xdg-activation v1 (`activation.rs`): a token is valid for 20 s when luneod made it (privileged
  check; no serial needed: launches, notification clicks) or when the client that has the keyboard
  made it with a serial no older than the keyboard's last enter (a key or click in that client: a
  link clicked in a terminal raises the browser). A valid activation focuses the window as
  luneod's `focus_window` does (the camera flies to its island, the map lands on it); any other
  marks the window urgent (`window_urgent`, v5; cleared when it gets the focus), the focus stays.
  A user's token is void once the person moved the keyboard to a different client after it was
  made (a key, a click, luneod's focus_window); a maker that closed itself (a launcher) still
  activates, and luneod's tokens always count. Tokens are used once. GTK 4's `present()` without a fresh input sends serial 0: invalid, urgent.
- `bind_released` (v5): a binding flagged release (`set_bind_flags` bit 8, any client for its own
  binds) remembers its key while held; the key's release sends `bind_released` (also after an
  unbind or a lock; a VT switch away releases every held one, an unplugged keyboard those held with its keys). `test_key` sends pressed and released at once. luneo-wm's
  real-key path is not reachable in the guest (wtype bypasses the key filter): hardware check.
- Maximize: an xdg maximize request or `set_maximized` (v5) on a tile of a grid island makes it
  fill the island's tiling area (the tile of a grid of one, same gaps) above the other tiles, with
  the Maximized state in its configure; a focused tile of the same island comes above it. On an
  islands layout or floating the request is answered with the current state; a maximized window
  that floats or whose island leaves the grid loses the state; fullscreen covers it meanwhile.
- `luneo-wm msg try-bind 'KEYS' [FLAGS]` binds for itself, presses and prints the binding events;
  `msg maximize ID 0|1|2`; `msg state` shows `urgent`.

Guest checks (2026-12-14): try-bind with flag 8 → pressed + released, without → pressed only.
Two GTK 4 clients: a token minted (GdkAppLaunchContext) by the focused one after a click and used
by the other → the other gets the focus (also across islands: flight 550 ms, 35 frames); minted
while kitty has the keyboard → urgent, focus stays; focus clears urgent. Grid of three: msg
maximize and a GTK title double-click fill 1590×890 (gaps 5), double-click again restores;
islands layout ignores it; leaving the grid or floating clears it.

### Minimize, floating geometry, pointer, frame timing (A-10, luneo_wm_v1 v7)

- The four v7 requests are luneod's only (as `disable_output`); in a debug test guest
  `LUNEO_WM_WINDOWS_ANY=1` opens them to `luneo-wm msg`. Window 0 for set_minimized: 1 the focused
  window, 0 the window minimized last, 2 the focused one (or, without one, the one minimized last).
  xdg_toplevel.set_minimized is honoured only while luneod is bound at v7 (else ignored and
  logged: nothing could restore the window); when the last such luneod disconnects every
  minimized window is restored. Minimizing deactivates the window, dismisses its popups (and
  their grabs; a popup it opens later is dismissed at once) and discards its pending presentation
  feedback; a layer surface with the keyboard (palette, panel) keeps it. focus_window_quiet leaves an open map
  open. A new window never takes a minimized window's cell.
- `set_minimized(window, 0|1|2)`, and xdg_toplevel.set_minimized from the client: the window
  leaves the layout and the space (`Isles::hide`): not drawn, no input, no frame callbacks, no
  `window_place` while minimized. Its island keeps it (the `window` event still names the island)
  and keeps its shape (the cell counts for the island's bounds, as a floating window's home cell
  does); an island with only minimized windows stays. Restored (0, `focus_window`,
  `focus_window_quiet`, a valid xdg-activation, the map landing on it) it takes its cell again, or
  the nearest free one when another window took it, or its floating place. The focus leaves a
  minimized window as if it had closed. Floating, maximize and swap ignore minimized windows;
  `move_window` moves one and it stays minimized there.
- `window_flags(id, flags)` after every window event to v7 clients: 1 floating, 2 fullscreen,
  4 maximized, 8 minimized.
- `set_window_geometry(window, x, y, w, h)`: floating windows only (world coords as
  `window_place`; w or h ≤ 0 keeps the size); a tiled or fullscreen window logs and ignores it.
  A minimized floating window comes back at the new place.
- `query_pointer()` → one `pointer(output, x, y, world_x, world_y)` + done to the asking client:
  x, y in the screen layout (as `luneo-wm msg pointer`), world as input sees it (map: the map's
  camera). No stream.
- `focus_window_quiet(window)`: as focus_window, but not the person's move (xdg-activation tokens
  stay good) and the camera stays when an output shows the whole window at rest.
- wp_presentation (clock CLOCK_MONOTONIC): feedback of the surfaces (windows, popups, layer
  surfaces) the frame drew, by Smithay's render element states (look.rs's rounded-corner element
  stands in for its surface: `look::drawn_as`). DRM: answered at the vblank with its time and
  sequence, Vsync | HwClock | HwCompletion (+ ZeroCopy when scanned out), refresh fixed or
  variable (VRR on). Nested: at submit, no flags. Surfaces a frame didn't draw keep their feedback
  until the next commit discards it. World surfaces and lock surfaces get none.
- wp_tearing_control_v1: accepted, the hint is stored per surface (`present::TearingHint`) but not
  used: Smithay 0.7's DrmCompositor has no async page flips.
- wp_cursor_shape_v1: Smithay's; the named cursor goes the usual way (host cursor nested, the
  XCursor theme on DRM). GTK 4.24 uses it (no cursor surfaces any more).
- Test client `crates/wm/examples/timing_client.rs`: N frames with feedback (JSON lines),
  `--minimize-at K`, `--shape NAME` on pointer enter, tearing hint async.

### Key capture for Setup → Keys (A-11, luneo_wm_v1 v8, `keycap.rs`)

- `capture_next_key()` (luneod's only; `LUNEO_WM_KEYS_ANY=1` opens it to `luneo-wm msg capture`
  in a debug test guest): the next key combination pressed goes to the client as
  `key_captured(mods, keysym, code)` + done, and nowhere else: no window, no binding, none of
  luneo-wm's own keys (Super+1, Super+Shift+Escape …), whether the map is open or a window
  inhibits shortcuts. The key's release is swallowed too. Modifier keys alone (Shift, Ctrl, Alt,
  Super, AltGr, Caps Lock, Num Lock) don't end it: they reach the focused window as usual, the key
  pressed with them is the combination. VT switching still switches. A `test_key` of the capturing
  client itself is captured like a real key, another client's runs as if no capture ran (it must
  not choose luneod's combination); virtual keyboards (wtype, luneod's vkbd) are not captured.
- keysym: the key's first-level keysym, Latin from another layout where the current one has none
  (Smithay's `raw_latin_sym_or_raw_current_sym`, lower case): Shift+1 is mods 1 + keysym `1`, as
  `bind` takes it. code: the XKB keycode (evdev + 8; 0 from a test_key by keysym).
- One capture at a time; it costs a timer only while it runs. Ends: the key; `cancel_capture()`
  (no event); the client goes (no event); after 10 s, at lock, or when another client starts a
  capture (each reported as `key_captured(0, 0, 0)`). While locked, the request is answered at
  once with 0, 0, 0. The same client asking again restarts the 10 s silently.
- What luneod must do (Setup → Keys record mode on luneo-wm, lane B/D): bind v8, send
  `capture_next_key` when the row enters record mode, take `key_captured` as the new combination
  (keysym 0 → leave record mode unchanged), `cancel_capture` when the user leaves the row or the
  panel; no submap as on Hyprland.

### X11 pids (A-11, `xpid.rs`)

> Superseded by W10a (docs/w10a-xwayland.md): with luneo-wm's own X window manager the pid comes
> from XRes when the window maps; `xpid.rs` is gone. The text below is the W8 state.

- Every X window is a toplevel of xwayland-satellite, so its Wayland client pid is the satellite's.
  luneo_wm_v1 `window` carries the X app's pid instead (0 while unknown, never the satellite's).
- A new satellite toplevel waits at its first commit (placement, focus and initial configure held
  back, at most 300 ms) while a thread asks the X server (connect included: nothing X-related runs
  on luneo-wm's loop; cut after 3 s): the root's mapped children (satellite 0.8 keeps no
  `_NET_CLIENT_LIST`; used where present), their `WM_CLASS`, title (`_NET_WM_NAME`/`WM_NAME`) and
  pid (XRes LocalClientPID, the connection's real pid; `_NET_WM_PID` without XRes). So luneod's
  first `window` event already has the pid. A toplevel that arrives while a query runs waits for
  the next one.
- Matching: title matches (class or instance = app id, same title) first, for every window, in
  X order; then, only while no other satellite toplevel is still unnamed, the single free X
  window of the class (checked again at the window's next title change).
- Unmatched windows are asked about again only on their own title change, at most 4 queries per
  window; Wayland windows never cause a query. No idle cost.
- Limit: satellite tells nobody which X window a toplevel is, so two X windows of one class with
  the same title may swap pids (mostly one program anyway).

### Desktop zoom (A-12, luneo_wm_v1 v9, `zoom.rs`)

- `set_zoom(name, factor)` (luneod's only; `LUNEO_WM_ZOOM_ANY=1` opens it to `luneo-wm msg zoom
  NAME FACTOR` in a debug test guest): factor 1.0 = off, at most 20, two decimals. `name` empty:
  the output the pointer is on (moves with the pointer to another output, like Hyprland's
  `cursor:zoom_factor`); a connector name: only that output, scaled around the pointer's nearest
  point when the pointer is elsewhere.
- Drawing only: the output's elements (map, fullscreen window or world; not the pointer, not the
  lock screen) are wrapped in `RescaleRenderElement` around the pointer, so the point under the
  pointer stays where it is and the view's top-left is pointer × (1 − 1/factor) (Hyprland's
  attached camera, the formula luneod's `desktop::zoom_view` uses). Input needs no mapping. The
  pointer grows with the picture around its hotspot (as Hyprland's): a named cursor is loaded at
  scale × factor (sharp) and drawn scaled; a client cursor surface is drawn scaled. A pointer that
  big leaves the cursor plane and is composited while zoomed (no cost at 1.0). Only where luneo-wm
  draws the pointer (DRM); a nested luneo-wm shows the host's cursor, unscaled, so the guest
  can't show it (not checked on hardware yet). Captures show the zoomed picture (they build the same elements).
  Pointer motion redraws while zoomed. At 1.0 nothing is wrapped.
- Runtime only: ends when the last luneod goes away (nobody could take it back), a named zoom
  when its output goes.
- The nested single-output path now builds its elements through `udev::elements` too (as DRM and
  the split test bed): one place decides map / fullscreen / world and the zoom.
- luneod's side (B-10): luneo_wm_v1 bound up to v9; system.zoom (binds, palette, MCP) sends
  `set_zoom("", f)` with Hyprland's steps and limits and keeps the factor itself (introspect
  `.wm.zoom`; 1.0 at every bind, as luneo-wm forgets it). No reset on lock (as Hyprland). Agent
  captures map the zoomed view from the factor and a pointer answer newer than the image
  (`wmc::pointer::fresh`, 100 ms budget); without one the image is unmappable and clicks are refused.
  A pan glides from a fresh answer or jumps straight to the target, never from an old one.
- Limit: luneod only knows its own zoom. A per-output zoom (`luneo-wm msg zoom NAME f`, debug
  guests with LUNEO_WM_ZOOM_ANY only) or a zoom from another client is invisible to it: captures
  of that output map as unzoomed. luneo-wm takes set_zoom only from luneod in a real session.

Guest checks (2026-12-14, debug luneo-wm with LUNEO_WM_ZOOM_ANY): kitty with numbered lines,
pointer at 60,200, zoom 3: line 31 (y 155) shows at y 65 = (155 − 200)·3 + 200; zoom 1 gives the
picture back (pixel-identical but for kitty's cursor blink). Moving the pointer moves the view.
Split (two outputs): `zoom LUNEO-2 2` with the pointer on LUNEO-1 zooms only LUNEO-2 around its
left edge; `zoom '' 2` zooms the pointer's output and follows the pointer to the other one;
unknown name logged and ignored. Restarting the guest luneod ends the zoom (logged). Idle zoomed
(2.5, 20 s) the same as unzoomed: 2.2 wakeups/s, 0 ticks.

### Idle cost and frame times after W8 (A-12)

`scripts/wm-perf.sh` in the wm guest (1600×900, three kitty windows on three islands; idle measured
20 s after the last input, since kitty blinks its cursor for 15 s after focus or input, which
otherwise reads as 8–12 wakeups/s), A/B against luneo-wm built from f532ab4 (just before
luneo_wm_v1 v5) in the same session:

| | before W8 (f532ab4) | after W8 + zoom (0d76bd5) |
|---|---|---|
| idle, map closed (30 s) | 2.43 wakeups/s, 0 ticks | 2.53 wakeups/s, 1 tick |
| idle, map open (30 s) | 2.63 wakeups/s, 0 ticks | 2.30 wakeups/s, 0 ticks |
| 16 flights | 36–39 frames, longest gap 17–22 ms (median 19) | 36–37 frames, longest gap 16–18 ms (median 17) |
| PSS | 34.1 MB | 34.6 MB |

Per thread: main loop ~0.9/s, winit's event pump ~1.4/s, as in W1 (host compositor traffic).
W2/W4 had 2.2–2.6/s and 36–39 frames with gaps of 16–19 ms. No regression; nothing to fix. The
longest gaps vary with the host's load (load average 1–15 during the runs; at ~9–15 single
flights reach 21–28 ms on both builds).

### `[look]`

- `gap` / `gap_out`: grid islands only (tiles, `isles.rs` `Gaps`): `gap` between two tiles,
  `gap_out` to the edge of the view. Each at most 200 px (wmconf; more is a config error), and a
  tile never gets smaller than 1 px. Island cells keep their own spacing (GAP, INFO, SPACE_X/Y are
  layout, not look). With luneo's default (0/0) the tiles touch, as on Hyprland with luneo's
  defaults; the author's migrated config says 5/5. (Proposal for the master: no minimum; a grid that
  needs air gets it from `gap`.)
- `rounding`: window corners in px (logical, scaled per output). `dim_modal`/`dim_strength`: a
  window whose modal dialog is open (xdg-dialog-v1 `set_modal`, which GTK 4 sends; luneo-wm now
  offers xdg_wm_dialog_v1) is darkened by `dim_strength`.
  Both are one texture shader over the window's surfaces (`look::Clip`): it cuts them to the window
  geometry with rounded, antialiased corners and darkens them; popups are not cut. Fullscreen
  windows are never rounded or dimmed, and a window that needs neither keeps Smithay's shader and
  direct scanout. A new look (dialog opened, radius changed) gives the surfaces new render ids, so
  damage tracking redraws them once.
- `fade` / `fade_ms`: windows fade in when placed and out when they close (not fullscreen ones).
  The fade-out uses the window's last texture, remembered while it is drawn (a client that quits
  destroys its buffers before luneo-wm hears the window is gone, so a snapshot at close time is
  empty). Fades ask for frames only while they run (nested: the flight timer; DRM: each vblank).
- All windows now go through `backend::world_elements` (also without luneod's world surfaces,
  nested and DRM): one place where windows are drawn.
- At rest nothing changes: guest, all look options on, 20 s idle: luneo-wm 1 tick, ~2.4 context
  switches/s, the same as with rounding and fade off; guest luneod 0 commits.

### `[[window_rule]]`

At placement (first commit) the enabled rules matching app_id (X11: class, through
xwayland-satellite) and title (whole-string regexes) are merged: the first rule that sets an
effect decides it (`rules.rs`).

- `output`: that output becomes the active one first (pointer to its middle), so the window opens
  on the island it shows (a new island when it shows none yet) and fullscreen covers that output.
- `island`: that island by name (created if missing); with `output` too, the island wins for a
  window that goes on an island: no output switch, no pointer warp, no island created for the
  output. A floating dialog gets no island and follows the output rule instead.
- `fullscreen`, `floating` (floating = above its island, like Super-floated; a dialog stays a
  dialog), `size` (floating windows).
- Title changes within 1 s of placement are matched again and the effects that changed are
  applied (Hyprland's initial title: WoW's window gets "World of Warcraft" after mapping). An
  output an island rule held back applies when a later title drops the island rule.
- luneod's island routing (wmc.rs `route`, 400 ms after a window opens: terminals to their
  project's island, other windows to their parent process' island) skips windows that an enabled
  rule with `island` or `output` matches (`wmc::placed_by_rule`, the same `WindowRule::applies` on
  the same app_id and title luneo-wm sends in luneo_wm_v1). As a second guard luneo-wm ignores
  `move_window` for a window its rules placed during its first 2 s (logged): luneod matches
  the title it has 400 ms after mapping, luneo-wm until 1 s, so a title that matches only later
  may have been routed first; luneo-wm then moves it to the rule's island.

### Workspaces

Super+1–9 is the n-th island of the active monitor: the middle one first, then by age
(`Isles::in_row`; since 2026-12-15 the islands lie round their monitor's middle, not in a row, and
where an island lies doesn't change its number). When another output shows that
island, that output takes the focus (W5 `follow_focus`); each output keeps the island it showed
last (`Screen::island`). luneo-wm's own binding: luneod's binds can't take these keys.

### Tests (wm guest, split, 2026-12-14)

Config: LUNEO-2 at 0x0, LUNEO-1 at 800x0, layout de, gaps 5, rounding 15, dim, fade, a rule
`{ app_id = "kitty", title = "World of Warcraft" }` → output LUNEO-2, fullscreen.

| Check | Result |
|---|---|
| Positions: `msg pointer 100 100` → LUNEO-2, `900 100` → LUNEO-1; swapped in the file (atomic mv) | ok, reload logged, crossing follows |
| Parse error (unknown key) twice | logged once, config kept |
| Rounded corners (screenshot), colours unchanged against rounding 0 | ok (window pixels identical, corner pixel cut) |
| Grid with gap 5 / gap_out 5 | 5 px to every edge and between tiles |
| Rule: kitty titled "World of Warcraft" with the pointer on LUNEO-1 | opens fullscreen on LUNEO-2 |
| Rule late: title "Battle.net", 0.4 s later "World of Warcraft" | `rules now wow`, fullscreen on LUNEO-2 |
| Fade in (1.5 s) / fade out | text brightness rises / falls 190 → 158 → 127 → 93 → 62 → 30 → 0 in 0.2 s steps |
| Modal dim (GTK 4 window + modal transient window) | parent 224 → 112 (0.5), back to 224 when the dialog closes |
| `[input]` reload de → us dvorak → unknown → de | new keymap in a new client (xkbcli dump-keymap-wayland), unknown layout logged and old kept; wtype types right before and after a keymap change |
| Idle 20 s, look on vs off | the same (see `[look]`) |

Not tested here: DRM mode/scale/VRR changes and EDID matching on real monitors (the author's hardware
check: the `desc:` of the author's `[[output]]` entries must equal what luneo-wm logs for the connector,
`output DP-2 (<make> <model> <serial>)`), WoW itself.

### Input on virtual outputs: test seats (A-14, luneo_wm_v1 v11, `tseat.rs`)

Goal: luneod's MCP mouse and keyboard reach windows on a virtual output (the test monitor, a
nested guest) while the person keeps working: their pointer, keyboard focus and grabs never move,
and test input never reaches their windows.

Design: **one wl_seat per virtual output**, named `luneo-test-seat-<id>`, taken from a pool of 16
seats that luneo-wm creates at start, before any client connects (A-15 fix, below); an output
gets the least recently used seat that no live client of an earlier output is tagged with, so a
new output never shares a seat with an old one's lingering clients.
- Visibility: a client whose process a virtual output claimed when it connected
  (`ClientState::vout`: the seat's id, so a later output of the same name is another seat;
  `state::insert_client`) sees **only** that output's seat; every other
  client (the person's apps, luneod, xwayland-satellite) sees **only** `seat0`. The person's apps
  can't pick a test seat by mistake (several apps take the last or first seat), and a test app
  can't grab, paste or activate on the person's seat: clipboard, primary selection and popup
  grabs are per seat. A process that connected before its claim keeps `seat0`; if its window is
  still taken (a later toplevel of a claimed process on that connection), a popup grab of it on
  `seat0` is dismissed. xwayland-satellite is never tagged, also when luneo-wm itself runs on a
  virtual output (it is luneo-wm's child, so descends from the claim).
- The test seat's keyboard focus and pointer only reach that output's windows and popups; `seat0`
  never reaches them (they are not in the space, `wins`, focus lists). A press focuses the window
  under the test pointer; a new window gets the test keyboard when no window there has it; the
  focused one closing passes it to the front window.
- Pointer: no new protocol. A zwlr_virtual_pointer_v1 created with a virtual output's wl_output
  (luneod does that per output already, `capture/control.rs`) moves that output's test pointer:
  absolute motion as a fraction of the output, relative motion clamped to it, buttons, axes.
  The seat argument is ignored there. A virtual pointer bound to an output that is no screen
  (a removed virtual output, one without a seat, an unplugged screen) drops everything: it never
  falls back to the whole layout, so it can't move the person's pointer (review).
- Keyboard: `route_virtual_keyboard(keyboard, name)` (v11): the protocol id of one of the
  client's zwp_virtual_keyboard_v1 objects is sent to the output's test seat (keymap ledger as
  usual, vkbd.rs). Empty name: back to `seat0`. While the output is gone, the board's keys are
  dropped, never sent to the person. A per-keyboard route (not per client) means luneod's own
  keyboard for the person's windows (typing, clipboard paste) can never be redirected by a
  forgotten state.
- Route ack (A-16, v13): every `route_virtual_keyboard` of a v13 client is answered with
  `keyboard_routed(keyboard, name, ok)`, in order. ok 0 (no virtual keyboard of that id of this
  client, no virtual output of that name with a test seat, a client that may not route) also
  *drops* the board: its keys and modifiers go nowhere until a later route is accepted or it is
  destroyed, and a route it had before ends. Chosen over a "routed before first key" mode because
  requests are handled in order: a client that sends the route before the keyboard's first key
  (luneod creates the board, routes it, sends the keymap, then waits for the ack) can never have a
  key reach `seat0`, and a refused route can't leave a board that silently types at the person.
  Empty name: ok 1, back to `seat0` (an explicit choice, not a fallback). luneod: bind v13, type
  only after ok 1, destroy the board on ok 0 (today a no-op arm; lane B).
  `luneo-wm msg vout-type NAME TEXT` waits for the ack and fails on ok 0; `--anyway` types after a
  refused route too (test of the drop).
  Guest check (2026-12-14, wm guest `a`, debug luneo-wm): kitty in the world on `seat0` (`cat >
  world.txt`), kitty on `LUNEO-TEST-v1` (`cat > vout.txt`). `vout-type LUNEO-TEST-missing` →
  `ok:false`, exit 1; with `--anyway` the keys were sent and dropped; `vout-type LUNEO-TEST-v1
  'hello A-16\n'` → `ok:true`, vout.txt `hello A-16`; world.txt stayed empty while `wtype` (the
  positive control) reached it; `seat0` focus stayed window 1.
- Not the person's activity: test input resets no idle timer and wakes nothing. While the
  session is locked it is dropped like all virtual input (review decision: the lock rule holds
  for test seats too; captures of virtual outputs still work while locked, A-13). The test seat's cursor image is drawn nowhere; pointer constraints and
  shortcut inhibitors follow `seat0` only.
- Popups: allowed for a virtual output's windows (dismissed only for orphans), constrained to the
  output, drawn in its captures, their commits tick the output's frame clock only. Their grabs
  must name the test seat; one on `seat0` is dismissed, so a menu can't take the person's input.
- Smithay limits: the wl_seat global has no data luneo-wm can read but its Debug text; luneo-wm
  reads the seat name from it and stops formatting there (`tseat::seat_name`). At start (before
  the seat pool is made) it checks this on `seat0`; if it fails (a Smithay update), virtual outputs get no
  seat (no input, as before) rather than a seat shown to the wrong clients. Virtual output names
  are now ASCII letters, digits and `-_.` only. When a virtual output goes, its seat loses
  keyboard (keymap file) and pointer and goes back to the pool; its global stays.
- Seat pool (A-15 fix of an A-14 bug): a seat global created per output while clients were
  connected was announced to **every** client and its bind then refused: luneod (sctk) and GTK
  apps, which bind every wl_seat, died with `global wl_seat (N) is unavailable` at `test_monitor
  create`. Cause: wayland-backend's sys backend (smithay's `use_system_lib`) registers a global as
  known only after `wl_global_create`, and its global filter lets unknown globals through, so
  `can_view` is skipped for the announcement but applied at bind. Globals that exist before a
  client's registry are filtered correctly, hence the pool at start (`VOuts::with_seats`). The
  unit test `filtered_globals_hide_only_when_made_before_the_client` pins the backend behaviour
  (it fails once wayland-backend is fixed). `luneo-wm msg seats [S]` binds every announced seat
  as GTK does. Guest check (debug luneo-wm): `msg seats 6` running while `msg virtual-output
  LUNEO-TEST-r1 … --exec msg seats` and a second output come and go: it stays alive and sees only
  `seat0`; the claimed one sees only `luneo-test-seat-1`; the guest luneod (installed build with
  b-11) survives `test_monitor create/remove` twice (it died before the fix). Idle with the 16
  empty seats: `wm-idle.sh wm 20` 2.10/s (no devices, no timers).
- Not done: touch on test seats; `[input]` keymap reloads don't reach test seats (they keep the
  keymap from their creation; virtual keyboards bring their own anyway).

`luneo-wm msg vout-click NAME X Y [right]` (output px) and `vout-type NAME TEXT` (newline =
Return) drive it in a debug guest (`WM_ENV="LUNEO_WM_VOUT_ANY=1 LUNEO_WM_VKBD_ANY=1 …"`).

Guest check (2026-12-14, wm guest `a`, debug luneo-wm): kitty in the world (`seat0` focus, running
`cat > file`), a GTK 4 app (entry, button, menu button with a popover) on `LUNEO-TEST-v1` 800x600
via `msg virtual-output … --exec`. Log: "client of process … sees only the test seat". The app got
keyboard focus at start; `vout-click` on the button → `clicked`; click into the entry,
`vout-type 'hello A-14\n'` → every character and `enter hello A-14`; click on the menu button →
popover drawn in the capture, click on its item → `item`; reopened, click outside → dismissed.
Meanwhile the guest's focus stayed on kitty (`msg state` focus window 1), kitty's file stayed empty,
and `wtype` afterwards typed into kitty only; the app saw no focus-out. Removing the output closed
the app. Idle (`wm-idle.sh wm 20`, debug): 2.90/s without, 2.15/s with the idle app on the virtual
output once GTK's cursor blink ended (29/s during the first ~10 s of blinking in the focused entry:
its own frames, the real output isn't repainted).

### Claims and layer surfaces on virtual outputs (A-15, luneo_wm_v1 v12)

Claims (`claims.rs` rules, `vout.rs` wiring):
- `claim_done(name, pid, ok)` answers every claim_process of a v12 client, in order: ok 0 for an
  unknown or foreign output, a pid that doesn't run, 16 live claims, a client that may not
  claim, and the person's processes (review): pid ≤ 1, luneo-wm, the claiming client, an
  ancestor of either (parent chain with start times), the leader of their sessions. luneod
  starts the program only after ok 1.
- Ended claims are dropped before a new one is counted and before claims are matched, so
  short-lived test programs no longer fill the 16 slots.
- Session claims: a claimed pid that leads its own session covers every process of that session
  started after it **while it runs** (same pid and start time: a session number is free for
  reuse once the session is empty, review). A pidfd watches the leader; when it ends, the
  processes the session has at that moment become plain claims (up to 64 per output) with their
  descendants. So a program that forked into the background and exited stays claimed, and a
  later session with the same number doesn't. Without pidfd (or before its event is read) the
  same happens at the next window or client match. luneod should start test programs with
  `setsid`, held before exec, and claim them. Limit: a program that calls `setsid` itself leaves
  the claim (a cgroup per program would close that).
- `luneo-wm msg virtual-output … --exec CMD` no longer claims itself (refused now): it starts
  CMD through `sh` waiting on a pipe, claims that pid, checks claim_done and only then lets it
  exec (if msg dies first, the pipe closes and the command never runs).

Layer surfaces (`vout.rs`, `tseat.rs`):
- Only the output's creator (luneod) may map layer surfaces on it; others' are closed at once
  (logged). They live in the output's own layer map: never in `screens`, so `seat0`, its layer
  focus, exclusive zones and real-output rendering never see them. Commits tick the output's frame
  clock (frame callbacks for windows and layers), never a real output's repaint.
- Captures of the output draw background/bottom below its windows, top/overlay above, popups
  with them; popups are constrained to the output relative to the layer surface.
- Input from the output's test seat only: the test pointer finds overlay/top, windows,
  bottom/background in that order; a press on a top/overlay surface that wants the keyboard
  gives it the test keyboard; an exclusive one keeps it, one that newly wants it gets it when it
  maps (as `seat0` does). A popup grab of a layer surface's popup on `seat0` is dismissed.
- luneod sees `seat0` only unless it sends `show_test_seats(1)` before `create_virtual_output`;
  it then gets `test_seat(name, seat)` and must bind that seat from a **new** wl_registry (the
  pool seat's global is older than its registry). Without it its layer surfaces there are drawn
  but get no input. A shown seat stays bound in that client after its output goes; while the
  client lives the pool gives that seat only to the same client's outputs (review), so its old
  wl_seat never reaches another client's output.
- Subsurfaces and popups of these layer surfaces tick the output's frame clock too (review).
- The output going away (request or client gone) closes its layer surfaces. A client's
  destruction runs that, and the test keyboard's refocus after a layer surface is destroyed, at
  the next idle moment: inside the destruction a focus change to the dying client's surfaces made
  wayland-backend panic (seen in the guest check). The same now holds for `seat0`: refocus,
  arrange and layer focus after any layer surface is destroyed run at the next idle moment
  (luneod dying with its panel focused).
- Exclusive zones of layer surfaces don't shrink the output's windows (they stay maximized to
  the output's full size).

Tools: `luneo-wm msg vout-claims NAME N` (N short-lived claimed children one after another, then
two refused claims) and `msg vout-layer NAME WxH [--no-seats] [--hold S]` (luneod's part: a top
layer surface on a new output, the test seat bound from a new registry, input printed per seat,
a second client's layer surface there must be closed).

Guest check (2026-12-14, wm guest `a`, debug luneo-wm, kitty focused in the world):
`vout-claims … 20` → 20/20 ok, both refusals ok 0 (no `MAX_CLAIMS` hit). `vout-layer` 800x600:
test seat `luneo-test-seat-1` bound from the second registry, the layer surface got the test
keyboard at map, `vout-click 50 50` → pointer enter at 50,50 and button press/release on the test
seat, `vout-type ab` → two keys on the test seat, a click at 600,500 (outside) → pointer leave;
no event on the client's `seat0` devices, the guest's focus stayed on kitty (window 1); the
capture shows the layer's colour at 50,50 and black outside; the foreign layer surface was
closed. `--no-seats`: drawn, no input events. A `setsid sh -c 'sleep 1.5; kitty & exit'` claimed
by pid: its kitty (reparented to init) went to the virtual output and saw only the test seat.
Idle (`wm-idle.sh wm 20`, debug): 2.40/s without, 2.25/s with a held layer surface on a virtual
output.

Review round (same guest): claims on pid 1, the calling shell (an ancestor of the client),
luneo-wm and the shell's session leader → all ok 0 (logged "refused"); `vout-claims … 20` still
20/20. The setsid kitty: the leader's end was seen ("session … ended its leader; 1 of its
processes stay claimed") and kitty still went to the virtual output. `virtual-output … --exec
kitty` through the pipe gate: claimed, its window on the output. `vout-layer`: test-seat input
only, foreign layer closed. Guest luneod restarted with its panel open: luneo-wm kept running.
Idle 2.35/s. Not exercised at runtime: ticks of layer subsurfaces/popups, a shown seat's reuse
(both small and covered by reading the code).

## Migration from `[hypr]` (luneod)

luneod takes the user's `[hypr]` entries over once per config file, at the first start that has
something to take over, on any compositor (also Hyprland, so the first luneo-wm session already
has the monitors and the keyboard layout):

| `[hypr]` | becomes |
|---|---|
| `[[hypr.monitor]]` output, mode, position, scale, vrr, disabled | `[[output]]` name, mode, position, scale, vrr, enabled (`[hypr.misc] vrr` for outputs without their own) |
| `[hypr.input]` kb_layout/variant/options/model, repeat_rate/delay | `[input]` |
| `[hypr.input]` accel_profile (adaptive/flat; custom and "" skipped), sensitivity, left_handed | `[input]` accel_profile, pointer_speed (clamped to -1 … 1), left_handed (C-11) |
| `[hypr.input.touchpad]` tap-to-click, clickfinger_behavior, natural_scroll, disable_while_typing, scroll_factor | `[input]` tap, clickfinger, natural_scroll, disable_while_typing, scroll_factor (clamped to 0.1 … 10) (C-11) |
| `[hypr.general]` gaps_in, gaps_out | `[look]` gap (right + left of gaps_in, the distance of two neighbours), gap_out (the largest side); both clamped to 0 … 200 with a note |
| `[hypr.decoration]` rounding, dim_modal, dim_strength | `[look]` |
| `[hypr.motion]`, `[hypr.animations] enabled` | `[look]` fade (off when animations or the motion style are off), fade_ms (173 ms × the style's factor) |
| `[[hypr.window_rule]]` match class/title + monitor/fullscreen/float/size | `[[window_rule]]` app_id/title + output/fullscreen/floating/size |

- Touchpad and pointer keys take the value Hyprland ran with: the user's `[hypr.input]`, else
  luneo's Hyprland default (`assets/hypr/defaults.toml`) where that differs from luneo-wm's own
  default. Today that is `[hypr.input.touchpad] scroll_factor = 0.4` (luneo-wm: 1.0), so every
  config with a `[hypr]` table gets `[input] scroll_factor = 0.4` (label "…, luneo's Hyprland
  default") and touchpad scrolling feels the same in both sessions. A config without any `[hypr]`
  is not migrated and keeps luneo-wm's 1.0. Bools may be true/false or 0/1. luneo-wm has one
  `natural_scroll` for touchpads and mice: it follows the touchpad's (Hyprland's mouse-only
  `input.natural_scroll` is not taken over; a note when it differed). A config migrated before
  C-11 doesn't get these keys (the one-shot already ran): luneo-wm's defaults apply, Setup →
  luneo-wm → Input sets them. Deleting the backup to redo would also bring back everything removed
  since, so doctor doesn't suggest it. Touchpad/pointer keys (the user's or luneo's 0.4) never
  make a file count as "missing": resetting them all on the Input page empties `[input]`. Hyprland's mouse
  `input.scroll_factor`, `touchpad.drag_lock`, `middle_button_emulation`, `numlock_by_default`
  and other keys without a counterpart are reported as not taken over.
- `[hypr]` lists are read as the Hyprland session reads them: a later `[[hypr.monitor]]` or
  `[[hypr.window_rule]]` with the same output/name replaces an earlier one; a monitor rule with
  `enabled = false` is not in effect and not taken over; a window rule with `enabled = false` and
  a match of its own is taken over switched off. Patterns with Hyprland's `negative:` prefix have
  no luneo-wm equivalent: such rules are reported, not migrated.
- One-shot: every luneod start checks for `luneo.toml.pre-w8` next to the config. Only when it
  doesn't exist (and `[hypr]` has something to take over) the migration runs: it writes the
  backup first (temp file + rename; also when the file already had everything, which closes the
  gate), then adds the sections. The backup is the file without the four luneo-wm sections (all
  else, comments included, as it was), so it is always a config an older luneod accepts. With the backup present nothing
  happens: entries removed or changed afterwards stay as they are, and `[hypr]` changes made later
  are not carried over (the Hyprland session is frozen after 0.1.3; luneo-wm settings are edited
  in the new sections and Setup). To redo it: delete `luneo.toml.pre-w8` and restart luneod; an
  output, rule or key the file already has is left alone then, only what's missing is added.
- A missing or empty luneo.toml, or one without anything to take over, is left alone (no backup).
  If writing luneo.toml fails, the backup is removed again, so the next start tries again (if
  that removal fails too, the error says to delete it by hand).
- Comments and the rest of the file stay; the new sections go to the end under a comment line. A
  symlinked luneo.toml (dotfiles) is written through the link and stays a link; a dangling or
  cyclic link is an error and nothing is written. `[hypr]` itself
  is not changed (the Hyprland session uses it until W9).
- Not taken over, with the reason in the report: rules without a match of their own (switches of
  luneo's default rules), rules matching on anything but class/title (initial_title, xwayland …),
  rules without an effect luneo-wm knows (opacity, pin …), sizes given as expressions,
  `[[hypr.workspace_rule]]` (islands, not workspaces), `[desktop] workspaces`, other input keys.
  Partly translatable entries are taken over with a note naming what was left out.
- Report: introspect `.wmconf` (`migrated`, `now` this start, `skipped` with reasons, `notes`,
  `backup`, `done_at`, `error`; after the first run recomputed from the backup) and `luneo doctor
  --all`, row "Config for luneo-wm": "N settings taken over from [hypr] on <date>; to redo it:
  delete …/luneo.toml.pre-w8 and restart luneod" plus what wasn't taken over (a warning only when
  the migration failed; nothing is written then). `migrated` and the count name only what the
  file still has.
- Going back to a luneod older than W8: it doesn't know these sections and rejects the whole
  file (it then runs on defaults, journal "config invalid, using defaults: … unknown field
  `output`"). Put the file from before the migration back first:
  `cp ~/.config/luneo/luneo.toml.pre-w8 ~/.config/luneo/luneo.toml && rm ~/.config/luneo/luneo.toml.pre-w8`
  (changes made since are in the current file; copy them over by hand). `cp` keeps a symlinked
  luneo.toml a link; removing the backup lets the next W8 luneod take the settings over again. If the backup stays while the file has none of the four
  sections, doctor warns "luneo-wm settings missing; to take them over again: delete … and
  restart luneod" (nothing happens automatically). A current `luneo doctor` names this case when the
  running luneod reports such an error.
- Before writing, the result must pass both `luneo_wmconf::parse` and luneod's own config check;
  if the target sections are already invalid, nothing is migrated.

## Monitors and the lid in luneod (b-06)

### Setup → Monitors, the palette's scale menu

On luneo-wm the monitor list comes from luneo-wm, not from Hyprland's `j/monitors`
(`crates/luneod/src/wmout.rs`):

- wl_output/xdg-output: connector name, make and model (EDID, as luneo-wm names them), the current
  mode, the position in the screen layout, the scale (mode width ÷ logical width, 1/120 steps).
- luneo_wm_v1 v6 `output` events (once luneo-wm sends them, lane A a-08): the full description
  (make, model, serial: what `desc:` matches), every mode of the connector (preferred first) and
  outputs that are turned off (they have no wl_output, so without v6 Setup can't list them to
  turn them on again). Before v6 the mode list holds only the current mode.
- Matching an `[[output]]` entry: as luneo-wm does (connector name first, else the first `desc:`
  entry the description starts with). Without the serial (before v6) an entry whose `desc:` starts
  with the monitor's "make model" counts too.
- New entries: `desc:<make model serial>` when the serial is known (the entry follows the
  monitor to another port), else the connector; internal panels (eDP/LVDS/DSI) always by
  connector.
- Edits go through the `monitor.set` action (journalled, `luneo undo`; a removed entry comes back
  at its index): mode ("preferred" removes it), scale ("1 (default)" removes it), VRR
  (off | on | fullscreen), enabled, and positions from the arrangement. Mode, scale and turning
  off ask "Keep?" for 15 s as on Hyprland. luneo-wm reloads the file itself.
- Not on luneo-wm (rows not shown): rotation, bit depth, mirroring (also not in the palette),
  colour management/HDR, reserved areas.
- Monitors is one of the Setup pages that work on luneo-wm (D-04 marks the Hyprland-only ones).

### Docked lid (`crates/luneod/src/lid.rs`)

luneod reads logind's `LidClosed` (org.freedesktop.login1.Manager, PropertiesChanged; read once
at start) and acts on luneo-wm only (Hyprland keeps its switch bind and `desktop.lid`):

| Lid | Other output on | `[desktop] lid_docked` | luneod |
|---|---|---|---|
| closed | yes | display-off (default) | internal output off: luneo_wm_v1 v6 `disable_output` (runtime only, nothing written to luneo.toml) |
| closed | yes | lock | locks once when the lid closes |
| closed | no | any | nothing: logind decides (`HandleLidSwitch`, suspend by default; lock before sleep works) |
| opened, or the last other output gone | | | the internal output on again |

- A lid change counts after it held 500 ms; output changes are looked at 300 ms after they settle.
- While the session is locked nothing is turned off (logind still does what it does); the state
  is checked again on unlock. Turning the panel back on is allowed while locked.
- logind's own `HandleLidSwitchDocked` (default `ignore`) keeps the docked laptop awake; luneo
  doesn't change it.
- `off` counts only once luneo-wm reports the panel off (v6 `output`, enabled 0); until then it is
  `asked`. Without that report within 2 s luneod logs a warning; opening the lid still sends the
  "on" (harmless if it never went off).
- introspect `.lid`: `known`, `closed`, `raw`, `off` (confirmed off by luneod), `asked`, `source`.
- Test switch (debug build in a test guest only): `LUNEO_TEST_LID_FILE=<file>` replaces logind;
  the file says `closed` or `open`, optionally followed by the output that plays the laptop
  panel (`closed LUNEO-1`). A test guest ignores logind's lid (the host's). Release binaries
  don't contain the name (`scripts/check-test-switches-release.sh` checks luneod too).
  `GUEST_ENV="LUNEO_TEST_LID_FILE=…" scripts/wm-guest.sh start` runs `target/debug/luneod`.

## Activation, hold keys and maximize in luneod (b-07)

- Launch tokens (`crates/luneod/src/activation.rs`): on luneo-wm a launch luneod makes for the
  user passes `XDG_ACTIVATION_TOKEN` to the child: palette apps and commands (`ui::exec_app`,
  `palette` shell/terminal/web entries, `app.run`, `app.launch`), binds with `exec = …` (not the
  `luneo = …` ones: the CLI opens no window) and the MCP's `app:exec`. A single-instance app
  (GApplication) forwards the token of its second start to the first one, whose window then takes
  the focus. The token comes over a short Wayland connection of its own per launch (luneod's main
  queue is driven by the event loop); luneo-wm's privileged check goes by the process, so it
  counts as luneod's. Waiting is capped at 300 ms; without a token the program still starts.
  Hyprland: no tokens (unchanged). With uwsm the token reaches the app only when uwsm keeps the
  environment (prüfen: uwsm is not installed on the author's system).
- Notifications: an invoked action sends `ActivationToken` (spec 1.2) right before
  `ActionInvoked`, so the app can present its window with it (luneo-wm only; the default action
  still focuses the sender's window from luneod as before).
- Dictation hold key: binds `luneo = "dictate start|ai <keysym>"` run `dictation.start` inside
  luneod (not through the CLI: the recording must exist before the release arrives) and are
  flagged release (`set_bind_flags` 8, v5). `bind_released` ends a held recording; shorter
  than `[dictation] tap_ms` is a tap (`tap`: until a pause, else nothing). Older luneo-wm and the
  key lookup's Enter (a replay, no key held) keep the Hyprland-style polling, which on luneo-wm
  always sees the key up (a tap).
- `window.fullscreen` with `mode = "maximized"` (Super+Shift+F) maps to `set_maximized` toggle
  (v5). `window.set fullscreen=maximized` still needs Hyprland.
- Key lookup: key binds luneo-wm takes itself (`luneo_wmconf::binds::intercepted`) are left out;
  a bind by key code is also checked by the symbol the key types in the seat's layout (the
  default workspace binds Super+`code:10`… are luneo-wm's Super+1…, so they leave the lookup).

Guest checks (2026-12-14): a GTK 4 single-instance app in the background, kitty focused: a second
start without a token marks it urgent, the focus stays; the same start through luneod
(`app.run`, and an `exec` bind via `msg key`) focuses it. A test notifier with an "open" action:
the click sends ActivationToken (32 chars) before ActionInvoked, the notifier presents with it and
gets the focus. `msg key code:135` (press and release at once) with `tap = true`: the recording
is in until-a-pause mode 35 ms after start (before the first 66 ms tick: from the event); with
`tap = false` it is cancelled. Super+Shift+F on a grid of two: 800 → 1600 wide and back.

## Autostart and environment in luneod (c-17)

`[hypr.env]` and `[[hypr.exec]]` work on luneo-wm as on Hyprland (`crates/luneod/src/sessenv.rs`).

- **Environment**: luneo's defaults merged with the user's `[hypr.env]` (`NAME = false` turns one
  off). A variable the user set always applies; a luneo default only fills a gap (a value the
  session already has, e.g. `XCURSOR_SIZE` from the login manager, stays). Never taken:
  `WAYLAND_DISPLAY`, `DISPLAY`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_TYPE`,
  `HYPRLAND_INSTANCE_SIGNATURE`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_RUNTIME_DIR`, `PATH`, `HOME`,
  `LUNEO_*`, and the Hyprland default `XDG_SESSION_DESKTOP` (unless the user sets it); Setup →
  Environment says why on such a row. Every program luneod starts gets them (`spawn::command`):
  palette apps, binds, autostart, `luneo launch`, helpers; a change in Setup reaches the next
  program without a new login.
- **Session export**: only the variables the user set in `[hypr.env]` (never luneo's defaults:
  those reach luneod's own children only), and only when the systemd user manager belongs to this
  session (its `WAYLAND_DISPLAY` is luneod's and `LUNEO_WM=1`, as `luneo-wm --session` exports it)
  and luneod is no guest: `dbus-update-activation-environment --systemd K=V…` (never `--all`) at
  start and after a change. Before anything is exported, the manager's earlier value of each name
  (or its absence) is written to `$XDG_RUNTIME_DIR/luneo-session-env` (first line `# WAYLAND_DISPLAY=…`,
  then `K=V` or bare `K`). A name dropped from the config gets its earlier value back at once (manager
  and D-Bus activation) and leaves the record only when that worked. `luneo-session` restores the
  record at logout (before the shutdown target), but only if the manager's `WAYLAND_DISPLAY` is
  still the record's (with `LUNEO_WM=1`) or already gone; another session's display there → the
  record is just deleted. A record left over from a session that ended without teardown is restored
  at the next `luneo-session` start. D-Bus activation has no unset: a name without an earlier value
  is set empty there. A value systemd prints escaped (`$'…'`) can't be restored and is left alone.
- **Autostart**: the `[[hypr.exec]]` commands run once per luneo-wm start, only in the session that
  owns the manager (never in a guest or a luneo-wm nested in another session: the user's programs
  would start twice, cf. 2026-12-06). Each runs as `sh -c` in its own scope: uwsm's
  (`session_argv`), else always `systemd-run --user --scope` (also with `app_scopes = false`);
  without either, autostart is skipped with a log line. So a luneod restart doesn't take them along
  and doesn't run them
  again: `$XDG_RUNTIME_DIR/luneo-autostart-<display>` holds the compositor socket's inode and change
  time. luneo's own default `dbus-update-activation-environment --systemd --all` is skipped
  (luneo-wm exports its display itself).
- Setup → Autostart and Environment are no longer marked "Hyprland only" on luneo-wm.

Guest checks (2026-12-14, wm guest c, config with `C17_TEST` and an exec entry that appends to a
file): first round (before the review) autostart ran once and not after `wm-guest.sh luneod`;
after the reviews the guest runs **no** autostart (no file, no marker) and writes no
`luneo-session-env`; `luneo launch -- kitty` has the `C17_TEST` value, a live `luneo set
hypr.env.C17_TEST …` reaches the next kitty; the host's `systemctl --user show-environment` was
byte-identical before and after every round. The real-session path (export, restore at logout,
autostart once) is a w8-probe item.
