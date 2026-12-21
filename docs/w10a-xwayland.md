# W10a: native Xwayland (luneo-wm as X window manager)

W10a of the gaming milestone (SPEC "W10 Gaming", B-164). xwayland-satellite drew Steam's windows
and popups black, broke Proton fullscreen and mouse look, gave wrong resolutions and froze X apps
in the background. luneo-wm now runs Xwayland itself and manages its windows with Smithay 0.7's
`X11Wm` (feature `xwayland`, no fork).

## Server (`crates/wm/src/xwayland.rs`)

- On demand as before: luneo-wm takes an X display at start (lock file, path and abstract socket)
  and exports `DISPLAY=:N`; the first X client starts Xwayland.
- Handover: Smithay's `XWayland::spawn` is the only way to the Xwayland client data its window
  manager needs, and it makes its own lock and sockets. luneo-wm removes its lock file (Smithay
  takes it), Smithay binds a fresh path socket, and Xwayland also gets luneo-wm's abstract socket
  and the old path socket (with the first client in its backlog) as extra `-listenfd`. Smithay runs
  `Xwayland` from PATH; for that one start PATH begins with `$XDG_RUNTIME_DIR/luneo-wm-xwl-<pid>`
  whose `Xwayland` links to `/proc/<pid>/exe` (luneo-wm, also after an install replaced the file).
  luneo-wm started as `Xwayland` (`xwayland::wrapper`, first thing in `main`) restores PATH and
  execs the real Xwayland with the extra descriptors (`LUNEO_XWL_FDS`, `LUNEO_XWL_PATH`).
- Idle end: Xwayland's `-terminate` never fires (the window manager is a client of it). 30 s after
  the last X window closes luneo-wm counts the X clients with XRes (all but the server itself and
  luneo-wm's own connections); with none it ends Xwayland and takes the display again. A client
  without windows (a tray app) keeps it; the check repeats every 30 s.
- A crash: the X windows go, the display is taken again (100 ms steps until the abstract socket
  is free); three crashes within 10 s stop X for the session.
- Measured (guest, 2026-12-15): Xwayland idle 40 MB PSS, 0 wakeups in 10 s.

## Window manager (`crates/wm/src/xwm.rs`)

- X windows are `Win`s like Wayland ones (`Window::new_x11_window`): islands, rules, focus,
  minimize, fullscreen, luneod's window events with the app's pid (XRes, `_NET_WM_PID` as fallback).
  A window joins at its map request and is placed at its first buffer (commit, or the association
  of its wl_surface when it has one already).
- Dialogs: transient-for, `_NET_WM_STATE_MODAL`, fixed size, or the types dialog, utility, splash,
  toolbar, menu, dropdown, popup menu, tooltip, notification float like xdg dialogs.
- Override-redirect windows (menus, tooltips) are not `Win`s: they lie in the space above all
  windows, placed by their X offset from the window they belong to (transient-for, else the
  focused X window), else through the desk.
- Coordinates: an X window's X place is where it shows on the desk (an output's xdg-output place
  plus the offset from its camera), sent at each layout and after a flight (not during one).
  X sees the monitors where xdg-output puts them (`xrandr --listmonitors`).
- Fullscreen: `_NET_WM_STATE_FULLSCREEN` (before or after mapping), or a borderless window (Motif
  hints, Smithay's `is_decorated`) exactly the size of a monitor at its place (Wine, old games,
  `glxgears -fullscreen`), also when it asks for that later (configure request).
- Configure requests: unplaced windows get what they ask; floating windows move and size
  themselves; tiled and fullscreen windows keep their place (a synthetic configure says so).
- Keyboard focus: the seat focus is the X window's wl_surface; the X side (SetInputFocus unless
  WM_HINTS input is false, WM_TAKE_FOCUS when listed) goes through a small X connection of
  luneo-wm on a thread (`x-focus`), open only while X windows exist. Focus also raises the X
  window in X's stacking order.
- Clipboard and primary selection both ways (Smithay's selection bridge). X clients may read the
  Wayland selection only while an X window has the focus.
- Scale: Xwayland's client scale is the smallest output scale (docked with a monitor at 1: 1, so
  X apps see real pixels there; a laptop at 1.5 alone: 1.5). Wayland has no per-output client scale, so on
  mixed scales X windows on the higher-scale output are scaled up.
- Virtual outputs (test monitors, B-211 step 4): each gets an X display of its own, announced to
  its creator with luneo_wm_v1 test_display (v34); luneod starts programs there with that DISPLAY.
  Its Xwayland starts with the first X client and ends with the output (or 30 s idle like this
  one). It sees only the output's test seat; every X window of it fills the output (fullscreen on
  request) and stays put, its menus and tooltips are drawn and hit at their X place relative to
  the output, the X focus follows the test keyboard, and it shares no clipboard. The person's
  Xwayland never shows on a test monitor and a test one never on the person's screens.
- Smithay matches X windows to wl_surfaces by serial in one map it never prunes, while every
  Xwayland counts serials from 1: each server run gets a map of its own (`Wm::xshell_blank`,
  `XwmHandler::xwm_state` notes which server Smithay works for). Without it a second test
  monitor's X window took a dead surface of the first one (black picture), and one could have
  taken a surface of the person's X server; the person's server after an idle restart had the
  same risk.
- `LUNEO_WM_XDEBUG=1`: override-redirect placement, selections and the idle check are logged.

## Tested (wm guest, 2026-12-15)

xterm (typing, X focus, `xdpyinfo`/`xrandr` show the guest output), `glxgears -fullscreen`
(becomes fullscreen), `vkcube --wsi xcb` (Vulkan over X11), zenity `GDK_BACKEND=x11` (dropdown as
override-redirect window at the right place, a click on an item works), clipboard X → Wayland
and Wayland → X, two outputs (`LUNEO_WM_SPLIT=2`: X place follows the island to the second
output), Xwayland's idle end and a new start on the next X client, Wayland windows unchanged.

## Open

- Agent typing into X windows: Xwayland reads virtual keys with the seat's keymap, not the
  virtual keyboard's (luneod's keymap with free codes types digits). A real keyboard is
  unaffected; with a known user layout luneod places characters on the user's codes, so plain
  text mostly works (to check).
- Steam, Proton and the reference games in a real session (multilib first).
