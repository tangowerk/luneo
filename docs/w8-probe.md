# W8 probe: first luneo session on real hardware

The ONE ordered checklist for the first switch from Hyprland to the luneo session (luneo-wm +
luneod) on the laptop with the external monitor. It replaces the hardware lists of
docs/w5-luneo-wm.md and docs/w6-luneo-wm.md and collects every check that the guest and the VM
could not do (docs/w8-luneo-wm.md, lane handoffs a-03 … a-11, b-03 … b-08, c-13, d-04 … d-08).

Each item: **do** → **expect** → *note if not*. Write the notes next to the item and send them
back with the logs from section 7. The order goes from safe to risky: sections 2–5 never turn a
screen off on purpose; section 6 can leave a screen dark, and each item there says how to get it
back. Skip anything in section 6 you don't want to try today.

Connector names below are the usual ones (external `DP-2`, internal `eDP-1`); use what
`luneo-wm msg state` lists if they differ.

## 0. Before (in Hyprland)

`scripts/install-user.sh` installs luneo-wm with luneod: `luneo-wm` and `luneo-session` to
`~/.local/bin`, the user units `luneo-wm.service` (ExecStart → `~/.local/bin/luneo-wm`) and
`luneo-wm-shutdown.target` to `~/.config/systemd/user`. Nothing gets enabled or started, the
Hyprland session stays as it is. The system files (login manager entry, portal backend) need
root: the script stages them in `~/.local/share/luneo/system/` and prints the `sudo` lines that
copy them (only when they are missing or differ):

```sh
cd ~/projects/luneo
scripts/install-user.sh --wm-stats     # --wm-stats: frame statistics in the journal for the probe
# then the sudo lines it printed, e.g.
sudo install -Dm644 ~/.local/share/luneo/system/wayland-sessions/luneo.desktop /usr/share/wayland-sessions/luneo.desktop
sudo install -Dm644 ~/.local/share/luneo/system/xdg-desktop-portal/portals/luneo.portal /usr/share/xdg-desktop-portal/portals/luneo.portal
sudo install -Dm644 ~/.local/share/luneo/system/xdg-desktop-portal/luneo-portals.conf /usr/share/xdg-desktop-portal/luneo-portals.conf
# the frame-timing test client for 4.8 (stays in target/, nothing is installed)
cargo build --release -p luneo-wm --example timing_client
```

`scripts/install-user.sh --dry-run` shows what it would change without touching anything. A
second run changes nothing; `--wm-only` updates just the luneo session part (luneod is not
restarted); a running luneo session is never stopped (a new luneo-wm takes effect at the next
login). (The package installs the same files to `/usr/bin`, `/usr/lib/systemd/user` and
`/usr/share`; see `packaging/aur/luneo-git/PKGBUILD` and docs/system-requirements.md. The portal
files only take effect where `XDG_CURRENT_DESKTOP=luneo`, so Hyprland keeps its own portal.)

The staged login entry is single-user: its `Exec=` starts `~/.local/bin/luneo-session` of the
user who ran the script, yet `/usr/share/wayland-sessions` lists it for everyone on the machine.
The script warns when the home, `~/.local` or `~/.local/bin` is writable by others (whoever can
write there controls what the entry starts) and notes when other users can read the home. The
package's entry (`Exec=luneo-session` from `/usr/bin`) has neither issue.

- [ ] **Doctor, session rows**: `luneo doctor --all` → group "luneo session": "Login entry",
  "Portal backend", "luneo-wm service" all `ok` (`opt` until the first luneo session, `MISS`
  after it; either names the sudo line still to run) → *copy the group*.
- [ ] **Doctor, config rows**: `luneo doctor --all` → rows "Config for luneo-wm" (settings taken
  over from `[hypr]`, no error) and "Binds on luneo-wm" (binds that do nothing there yet) →
  *copy both rows*.
- [ ] **Dependencies**: `pacman -Q seatd xwayland-satellite xorg-xwayland xdg-desktop-portal-gtk
  hwdata` → all installed.
- [ ] **Unit**: `systemctl --user cat luneo-wm.service | grep ExecStart` →
  `~/.local/bin/luneo-wm --session`.
- [ ] **Palette AI on Hyprland first** (c-13): one palette AI (claude-code) request that changes
  something (e.g. "turn the volume to 30 %") → it runs without a grant question → *note if a
  grant question shows*. (Repeated in the luneo session in 4.4.)
- [ ] Save open work, then log out of Hyprland. Only one graphical session per user:
  `luneo-session` refuses while Hyprland still runs on another VT.

## 1. Rescue (read before starting)

Keys that always work, also without luneod and while a game inhibits shortcuts:

| Key | Does |
|---|---|
| `Super+Shift+Escape` | ends the luneo session → back to the login manager |
| `Ctrl+Alt+Return` | opens kitty (luneo-wm's own key) |
| `Ctrl+Alt+F2` | text login on VT 2 (VT switching always works, also while locked) |

- **From the text login**: `systemctl --user stop luneo-wm.service` ends the session;
  `journalctl --user -u luneo-wm -b` shows why it hung. Back to the session's VT with
  `Ctrl+Alt+F1` (or wherever the login manager started it).
- **Back to Hyprland**: in the login manager pick the Hyprland session again (tuigreet: `F3`
  lists the sessions; its default command stays Hyprland). Nothing in `[hypr]` was changed; the
  migration only added `[[output]]`, `[input]`, `[look]`, `[[window_rule]]`.
- **After Hyprland is back**: `systemctl --user show-environment | grep -E
  'WAYLAND|DISPLAY|XDG_CURRENT'` → Hyprland's values, no `luneo` → *note if luneo's are left*
  (they are cleared when the luneo session ends cleanly; W5 item 11).
- **Nothing reacts at all** (no VT switch): hold the power button; note the time for the journal
  (`journalctl -b -1`).

What luneo-wm does to never leave every screen dark (a-08): when no output would be on (all
turned off in luneo.toml, or the only one left turned off at runtime), it brings one up anyway,
preferring an output that is off only at runtime (the closed lid) over one luneo.toml turned
off. Setup refuses to turn off the last monitor. Section 6 checks this.

## 2. First start

- [ ] **Login**: the login manager lists "luneo"; pick it and log in → background on both
  monitors, the panel opens with `Super+Space`; no "luneod isn't running" rescue notice →
  *note how far it got*.
- [ ] **Outputs**: `luneo-wm msg state | jq .outputs` → DP-2 at its full mode (3440×1440 @
  100 Hz), eDP-1 at scale 1.5, both `enabled` → *modes/scales actually seen*.
- [ ] **EDID `desc:`**: `journalctl --user -u luneo-wm -b | grep 'output '` shows
  `output DP-2 (<make> <model> <serial>)` → the `desc:` of the `[[output]]` entries in
  luneo.toml starts with exactly that text (else the migrated mode/scale/position don't apply)
  → *both texts*.
- [ ] **Arrangement**: the pointer crosses between the monitors at the edge where they touch, in
  the order of the migrated `position` values.
- [ ] **Scale/sharpness**: text in kitty sharp on both monitors (mixed scales).
- [ ] **VRR in the log**: `vrr Fullscreen (Supported…)` for DP-2 (default `vrr = "fullscreen"`).
- [ ] **Keymap**: German layout in kitty (ä ö ü ß, AltGr+Q = @); key repeat after ~250 ms,
  fast (40/s) as on Hyprland.
- [ ] **Touchpad values** (C-11 migration): tap = click, two-finger click = right, three =
  middle; natural scroll as on Hyprland; scrolling speed the same (migrated
  `scroll_factor = 0.4`); the palm is ignored while typing → *note each value that feels
  different*. Setup → luneo-wm → Input: change one value → applies at once; change it back.
- [ ] **Pointer**: mouse speed/acceleration as on Hyprland (`pointer_speed`, `accel_profile`).
- [ ] **Input latency**: typing and pointer feel as on Hyprland → *anything sluggish* (if in
  doubt: a 240 fps phone video of a key press vs. the glyph, Hyprland vs. luneo-wm).

## 3. Windows and apps

- [ ] **Launch apps**: from the panel (Chrome, Files, a terminal): the window opens on an island
  and gets the focus; a second launch of a running app focuses it (b-07 launch tokens; also a
  single-instance GTK app started again from the palette while another window has the focus).
- [ ] **Islands/cameras**: two kitty on different islands; `Super+1…9` goes to the n-th island;
  `Super+Alt+Left/Right` makes the other monitor the active one, with Shift the window goes
  there; a click on a window on the other monitor focuses it without a flight on either one.
- [ ] **Links** (activation tokens): a link clicked in kitty or a chat opens the browser and
  raises/focuses it, also when the browser sits on another island.
- [ ] **Notifications**: a click on a notification (or its action button) focuses its app; a
  window that asks for attention without a fresh click is marked urgent instead of stealing the
  focus.
- [ ] **Maximize**: on a grid island (`Super+G`) a GTK title-bar double-click fills the island,
  again restores; `Super+Shift+F` does the same for the focused tile.
- [ ] **Minimize from apps** (a-10/b-08): Chrome's own minimize button (title bar) → the window
  leaves its island and shows in the panel's side column (MINIMIZED); the palette lists it with
  "· minimized", Enter brings it back focused. Same with `luneo minimize` / `luneo restore` in
  kitty → *note an app whose minimize button does nothing*.
- [ ] **Window pills on both monitors** (d-08, only one output tested before): pills sit at their
  windows on DP-2 and on eDP-1, none hang over the other monitor; they hide during a flight and
  come back; a click on a pill focuses its window.
- [ ] **Hot corners**: the configured corner (top left: panel) fires on each monitor; the corner
  on the edge shared by the two monitors does not fire when the pointer crosses over.
- [ ] **X11 app**: `xeyes` (or any X11 app) → appears after ~0.3 s the first time, follows the
  pointer; `echo $DISPLAY` in kitty is set. Its pid (A-11): `luneo-wm msg state | jq
  '.windows[] | select(.app_id|test("xeyes";"i")) | .pid'` equals `pgrep -x xeyes` (not
  xwayland-satellite's pid) → *both numbers*.
- [ ] **Polkit dialog on the active monitor** (d-07): focus a window on eDP-1, run `pkexec true`
  in kitty there → the password dialog shows on eDP-1; press Escape/Cancel (don't enter the
  password). Same on DP-2.

## 4. luneo features

- [ ] **4.1 Screenshot**: luneo's capture (all modes) on both monitors.
- [ ] **4.2 Recording**: a short recording of DP-2, then of eDP-1; optional with the webcam
  bubble: drag the bubble during the recording → it follows the pointer on both monitors (b-08
  pointer query; positions with a non-default arrangement were not checked) → *note an offset*.
- [ ] **4.3 Screen sharing**: in Chrome open a getDisplayMedia test page (e.g. the WebRTC
  samples' "getDisplayMedia" demo) → luneo's panel asks, "Don't allow" is preselected; pick a
  screen → the page shows it live; pick a window, then a region; stop → the panel question is
  gone, nothing keeps sharing.
- [ ] **4.4 Palette AI without a grant question** (c-13): one palette AI (claude-code) request
  that changes something runs without a grant question in the luneo session too.
- [ ] **4.5 Dictation hold key** (real key; the guest can't press one): hold the dictation key
  (Menu, or Super + the key left of Y), speak, let go → recording stops on release and the text
  is typed into the focused window; a short tap dictates until a pause → *note if the release
  isn't seen (then it behaves like a tap)*.
- [ ] **4.6 Idle cost and PSR**: nothing moving for 30 s → the `stats` lines in the luneo-wm
  journal stop; eDP-1 keeps `frames=0` while a video plays on DP-2 → *DP-2 stutters?*
- [ ] **4.7 Frame pacing**: flights between islands on DP-2 → `stats DP-2 … max_gap_ms` ≈ 10,
  `late=0`.
- [ ] **4.8 Presentation time on DRM** (a-10): on DP-2 run
  `~/projects/luneo/target/release/examples/timing_client 300` → every frame line has
  `"presented":true`, `flags` 7 (vsync + hw clock + hw completion; 15 when scanned out),
  `refresh_ns` ≈ 10000000; the summary has `discarded` 0 and `max_gap_ms` ≈ 10 → *the summary
  line*. On eDP-1: `refresh_ns` of its mode.
- [ ] **4.9 Direct scanout**: `mpv --fs` a video on DP-2 alone → GPU load lower than with
  `LUNEO_WM_NO_SCANOUT=1` (drop-in `Environment=`, next login); optional:
  `sudo sh -c 'cat /sys/kernel/debug/dri/*/state'` shows the video's size on the primary plane
  (the glob must expand as root: debugfs isn't readable for the user).

## 5. WoW

- [ ] **Fullscreen + output**: start WoW → the migrated rule puts it fullscreen on DP-2 (also
  when the title appears only after mapping).
- [ ] **VRR**: the monitor's OSD shows the refresh following the fps; `stats … vrr=true`; back on
  the desktop `vrr=false`.
- [ ] **Mouse look**: hold the right button and move → the camera turns, the pointer neither
  leaves the window nor jumps when let go; nothing reaches the other monitor.
- [ ] **Keys**: WoW's own keys (also Super combinations it doesn't use) don't trigger luneo.
  Exceptions that must still work while WoW has the focus: volume/media keys, `Ctrl+Alt+Return`
  (kitty opens), and the lock key (tried in 6.2).
- [ ] **Alt-tab out and back**: focus another window and return → mouse look still works.

## 6. Things that can turn a screen dark (each with its way back)

Do these last, one at a time, with nothing unsaved open. If a screen stays dark and the item's
own way back doesn't help: `Ctrl+Alt+F2`, log in, `systemctl --user stop luneo-wm.service`
(section 1).

- [ ] **6.1 Nightlight**: turn it on (panel search "nightlight") → both monitors turn warm; off
  → neutral; on again, `Ctrl+Alt+F2` and back → still warm → *note a monitor that doesn't
  change* (the log then says `ctm <output>: the CRTC has neither CTM nor a gamma ramp`).
  *Way back*: nightlight off; odd colours that stay: `systemctl --user restart luneod` in kitty
  (luneo-wm resets every output when luneod goes away).
- [ ] **6.2 Lock on both monitors**: `Super+Ctrl+L` → lock screen on both monitors, nothing of
  the desktop visible, volume/brightness/media keys still work (real keys); unlock with the
  password → the focused window is focused again. Lock again while WoW (or a VM) has the focus
  → it locks. Locked, `Ctrl+Alt+F2` and back → the lock screen comes first, no frame of the
  desktop in between (a-03; the VM could only sample this) → *note any desktop flash*.
  *Way back*: a black screen that takes no password means the locker died; luneod restarts it
  within a few seconds. Else `Ctrl+Alt+F2` → `systemctl --user stop luneo-wm.service`.
- [ ] **6.3 Idle**: leave it alone for the configured times → screens off, then lock; any input
  turns the screens back on. *Way back*: move the mouse / press Shift.
- [ ] **6.4 VT switch**: `Ctrl+Alt+F2` and back (`Ctrl+Alt+F1` or the VT the session runs on)
  → picture and input back on both monitors, typing without stuck modifiers (a few letters,
  `Super+arrows`). *Way back*: switch to the other VT and back once more; else stop the unit from
  VT 2.
- [ ] **6.5 Monitor Setup** (b-06, a-09): Setup → Monitors lists both monitors with make/model,
  DP-2's full mode list, no "not connected" duplicates of the migrated entries. Change DP-2's
  refresh rate → the "Keep?" question shows ABOVE the Setup panel (a-09 layer order); answer
  Revert → back; again and Keep → `[[output]]` in luneo.toml changes, the screen follows.
  *Way back*: a mode that leaves DP-2 black: do nothing, it reverts after 15 s; else
  `luneo undo` in kitty on eDP-1 (luneo-wm reloads luneo.toml itself).
- [ ] **6.6 Hotplug**: DP-2 cable out and in → windows stay, the focused one stays in view on
  eDP-1, DP-2 comes back showing an island. *Way back*: plug it in again; DP-2 stays dark after
  replug: unplug/replug once more, else log out with `Super+Shift+Escape`.
- [ ] **6.7 Lid, docked** (b-06): lid closed with DP-2 connected → eDP-1 dark within ~1 s,
  windows reachable on DP-2; open → eDP-1 back. Lid closed while locked → eDP-1 stays on until
  unlock (then goes dark). `luneo introspect | jq .lid` while closed → `closed: true`, `off:
  true` → *copy it*. *Way back*: open the lid.
- [ ] **6.8 Rescue order, last monitor** (a-08): lid closed, DP-2 the only one on. Setup →
  Monitors → turn DP-2 off → Setup refuses ("the last monitor can't be turned off"); if it goes
  through instead, luneo-wm brings eDP-1 (off only because of the lid) on rather than leave
  every screen dark, and the Keep? question reverts DP-2 after 15 s → *note which happened*.
  *Way back*: wait 15 s; open the lid (eDP-1 shows the Keep? question: Revert); else
  `Ctrl+Alt+F2`, delete the `enabled = false` line of DP-2 in `~/.config/luneo/luneo.toml`
  (luneo-wm reloads it), back with `Ctrl+Alt+F1`.
- [ ] **6.9 Dock unplug with the lid closed**: lid closed, unplug DP-2 → luneod turns eDP-1 on
  again, then logind suspends as configured (`HandleLidSwitch`, suspend by default). Open the lid
  → lock screen on eDP-1, then the desktop after the password. *Way back*: open the lid / press
  the power button briefly to wake it.
- [ ] **6.10 Suspend/resume**: laptop alone, lid closed → suspends; open → lock screen, then
  picture and input on all monitors (plug DP-2 back in: it comes up), no stuck modifier. *Way
  back*: power button briefly; nothing at all: hold it, note the time (`journalctl -b -1`).

## 6b. Second probe: fixes since the first one (2026-12-14)

Short list for the next luneo session; the rest of sections 2–6 that were not done yet (4.3,
4.9, 5, 6.x) still apply.

- [ ] **Explicit sync**: `journalctl --user -u luneo-wm -b | grep -i syncobj` → no line (a line
  "no drm syncobj eventfd" means the device can't, clients stay on implicit sync). luneod:
  `journalctl --user -u luneod -b | grep -i -E 'syncobj|implicit'` → no fallback to implicit
  sync. Panel, Chrome, kitty and a Vulkan game draw normally. *Way back* if windows freeze or
  never show their first frame: `systemctl --user edit luneo-wm.service` →
  `Environment=LUNEO_WM_NO_SYNCOBJ=1`, log out and in.
- [ ] **Second monitor empty at login** (e738fe5): after login one monitor shows the first
  island, the other an empty sky. Move the pointer there (or `Super+Alt+arrow`), open kitty →
  it starts a new island right there, no flight, nothing moves on the other monitor.
  `Super+Alt+Shift+arrow` sends the focused window onto an empty monitor the same way.
- [ ] **One island on both monitors** (frame pacing): fly one monitor to the other's island
  (`Super+1…9`), play a video there → no stutter on DP-2; `stats DP-2` keeps `max_gap_ms` ≈
  8–10.
- [ ] **Cursor reset** (11a3ae2): hover a link in Chrome (hand), move to the background → arrow;
  close a window under the pointer with a text cursor → arrow.
- [ ] **Monitor positions**: `luneo introspect | jq -c '.wm.outputs[] | {name, pos}'` → the
  `[[output]]` positions (DP-2 0,0; eDP-1 1080,1440), not side by side (the guest reports them
  right, so note what the real session shows).
- Known, not luneo-wm: a shaped X window (`xeyes`, `xclock -shape`) shows leftovers of its first,
  smaller picture outside its shape (xwayland-satellite gives no shape; `xeyes +shape` is clean).

## 7. What to send back

Run in the luneo session (or from `Ctrl+Alt+F2` if it hangs), the files go to the master:

```sh
mkdir -p ~/w8-probe && cd ~/w8-probe
journalctl --user -b -u luneo-wm > luneo-wm.log
journalctl --user -b -u luneod > luneod.log
journalctl --user -b -u xdg-desktop-portal > portal.log
luneo doctor --all > doctor.txt 2>&1
luneo-wm msg state > wm-state.json
luneo introspect | jq '{lid, wm: .wm.outputs, wmconf}' > introspect.json
systemctl --user show-environment > environment.txt
```

Plus the notes per item above. After a crash or a forced power-off: `journalctl -b -1 --user`
(the session before). The logs hold window titles and app names; look them over before sending
them anywhere outside this machine.

Afterwards: `scripts/install-user.sh --wm-only --no-wm-stats` (frame statistics off from the next
luneo session).

## 8. Before installing the AUR package

The package ships the same files under `/usr`; the copies from `install-user.sh` would shadow or
duplicate them (user units in `~/.config` win over the package's, the session entry would point
at `~/.local/bin`, and pacman refuses to install over files it doesn't own). Remove them first,
from Hyprland (it refuses while a luneo session runs):

```sh
cd ~/projects/luneo
scripts/install-user.sh --uninstall-wm   # luneo-wm, luneo-session, the units and drop-ins, the staged files
# then the sudo rm line it printed for the system files, e.g.
sudo rm -f /usr/share/wayland-sessions/luneo.desktop /usr/share/xdg-desktop-portal/portals/luneo.portal \
  /usr/share/xdg-desktop-portal/luneo-portals.conf
```

(`--dry-run` lists what it would remove. It also removes a `probe.conf` drop-in left by the
earlier hand-made setup.) `luneo doctor` warns when luneo-wm is in both `~/.local/bin` and
`/usr/bin`, and when a unit or the login entry starts a program that is gone. The same holds for
the rest of `install-user.sh`: `~/.config/systemd/user/luneod.service` (pointing at
`~/.local/bin/luneod`) wins over the package's unit, so the package's luneod only runs once that
file and the `~/.local/bin/luneo*` binaries are gone too.
