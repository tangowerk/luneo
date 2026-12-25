# M7a: lock screen and idle chain

## What was built
- `luneo-lock` (crates/lock): ext-session-lock-v1 client. Locks before the first frame, one
  surface per output (hotplug included), Vulkan renderer from crates/render, CPU fallback
  (tiny-skia + swash into wl_shm) when Vulkan fails or with `--cpu`.
- Unlock: PAM service `luneo` (pam/luneo: system-auth with faillock deny=10 / 120 s, preauth not
  silent so the wait is shown, no nullok) on a worker thread with a 30 s watchdog; fingerprint
  via fprintd on the system bus in parallel (5 misses per lock, counted across worker restarts;
  VerifyStatus accepted only from fprintd's unique name). Password bytes live in a fixed-capacity
  buffer wiped on drop; the process is not dumpable (no core dumps, no ptrace) except `--demo`.
- Protocol to luneod: stdout `locked` / `unlocked`; `$XDG_RUNTIME_DIR/luneo-lock.locked` marks a
  real lock (pid inside), removed on unlock.
- luneod (`lock.rs`): starts luneo-lock in its own systemd scope (survives luneod restarts),
  restarts it after a crash while locking or locked (3rd start within 30 s: `--cpu`; 5 crashes:
  urgent "Screen not locked" item), adopts a running lock after its own restart (marker),
  logind: delay inhibitor released once locked (3 s safety net), session `Lock` signal,
  `LockedHint`, `Suspend`.
- luneod (`idle.rs`): ext-idle-notify-v1 timeouts (lock 1200 s, suspend 36000 s, like the author's
  hypridle/Omarchy setup), `org.freedesktop.ScreenSaver` (Inhibit/UnInhibit bound to the sender,
  cookies dropped when the client leaves the bus, GetActive, Lock), `luneo awake` / palette
  action `system.stay_awake` (undoable, shown as a needs item), logind idle inhibitors hold only
  the suspend (the author).
- Actions `system.lock`, `system.stay_awake`; CLI `luneo lock`, `luneo awake [on|off]`; runtime binds
  Super+Ctrl+L and the lid switch.

## Measurements (2026-12-02, x13, eDP-1 1.5× + DP-2 3440×1440)
| | PSS | threads | idle |
|---|---|---|---|
| luneo-lock, Vulkan, 2 outputs | 11.8–12.7 MB | 4 | 7 context switches / 30 s, 1 tick |
| luneo-lock, CPU fallback | 52.7 MB | 2 | – |
luneod after the test session (palette, panel, several locks): 23.9 MB PSS; its own idle cost was
not separated from Hyprland's title events this time (verify with
`env -u HYPRLAND_INSTANCE_SIGNATURE`). The new sources (logind, ScreenSaver bus, idle-notify)
only wake on events. Lock to `locked`: ≤ 1 s by journal timestamps (systemd-run scope ~17 ms).

## Checks
Demo mode (overlay, real PAM/fprintd): wrong password, foreign finger (1 of 5), matching finger,
correct password. Real lock: password, finger, Super+Ctrl+L, palette, idle (30 s test), kill -9
twice (restart, then `--cpu`), luneod restart while locked (adopted), DP-2 unplug/replug while
locked, ScreenSaver inhibit lifecycle, stay awake + undo. Snapshots of all themes, GPU vs CPU
identical. Security review by a separate agent: forged fprintd signals (fixed), inhibitor not
re-taken after unlock (fixed), crash before `locked` not restarted (fixed), unlock before
`locked`, adoption of demo runs, stuck PAM, nullok (all fixed).

Open: suspend/resume with the lock before sleep (a download held a sleep block inhibitor).
