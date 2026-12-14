# W8 probe: first luneo session on real hardware

One ordered checklist for the first switch from Hyprland to the luneo session (luneo-wm +
luneod) on the laptop with the external monitor. It collects the hardware checks of
docs/w5..w8-luneo-wm.md and the lane handoffs (a-03 … a-08, b-03 … b-06). Each item: **do** →
**expect** → *note if not*. Write the notes next to the item; send them back with the logs from
the last section.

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

- [ ] `luneo doctor --all` → group "luneo session": "Login entry", "Portal backend", "luneo-wm
  service" all `ok` (`opt` until the first luneo session, `MISS` after it; either names the sudo
  line still to run) → *copy the group*.
- [ ] `luneo doctor --all` → rows "Config for luneo-wm" (settings taken over from `[hypr]`, no
  error) and "Binds on luneo-wm" (binds that do nothing there yet) → *copy both rows*.
- [ ] Dependencies: `pacman -Q seatd xwayland-satellite xorg-xwayland xdg-desktop-portal-gtk hwdata`
  → all installed.
- [ ] `systemctl --user cat luneo-wm.service | grep ExecStart` → `~/.local/bin/luneo-wm --session`.
- [ ] Save open work, then log out of Hyprland. Only one graphical session per user:
  `luneo-session` refuses while Hyprland still runs on another VT.

## 1. Rescue (read before starting)

- **Quit**: `Super+Shift+Escape` ends the luneo session → back to the login manager.
- **Terminal**: `Ctrl+Alt+Return` opens kitty (luneo-wm's own key; works without luneod and
  while a game inhibits shortcuts).
- **VT switch**: `Ctrl+Alt+F2` → text login. From there: `systemctl --user stop luneo-wm.service`
  ends the session; `journalctl --user -u luneo-wm -b` shows why it hung.
- **Back to Hyprland**: in the login manager pick the Hyprland session again (tuigreet: `F3`
  lists the sessions; its default command stays Hyprland). Nothing in `[hypr]` was changed; the
  migration only added `[[output]]`, `[input]`, `[look]`, `[[window_rule]]`.
- After Hyprland is back: `systemctl --user show-environment | grep -E 'WAYLAND|DISPLAY|XDG_CURRENT'`
  → Hyprland's values, no `luneo` → *note if luneo's are left*.
- Nothing reacts at all (no VT switch): hold the power button; note the time for the journal
  (`journalctl -b -1`).

## 2. First start

- [ ] **Login**: the login manager lists "luneo"; pick it and log in → background on both
  monitors, the panel opens with `Super+Space` → *note how far it got*.
- [ ] **Outputs**: `luneo-wm msg state | jq .outputs` → DP-2 at its full mode (3440×1440 @
  100 Hz), eDP-1 at scale 1.5, both `enabled` → *modes/scales actually seen*.
- [ ] **EDID `desc:`**: `journalctl --user -u luneo-wm -b | grep 'output '` shows
  `output DP-2 (<make> <model> <serial>)` → the `desc:` of the `[[output]]` entries in
  luneo.toml starts with exactly that text (else the migrated mode/scale/position don't apply)
  → *both texts*.
- [ ] **Arrangement**: the pointer crosses between the monitors at the edge where they touch, in
  the order of the migrated `position` values.
- [ ] **Scale/sharpness**: text in kitty sharp on both monitors (mixed scales).
- [ ] **VRR**: log says `vrr Fullscreen (Supported…)` for DP-2 (default `vrr = "fullscreen"`).
- [ ] **Keymap**: German layout in kitty (ä ö ü ß, AltGr+Q = @); key repeat after ~250 ms,
  fast (40/s) as on Hyprland.
- [ ] **Touchpad**: tap = click, two-finger click = right, three = middle; natural scroll as
  on Hyprland; scrolling speed feels the same (migrated `scroll_factor = 0.4`); the touchpad
  ignores the palm while typing. Setup → luneo-wm → Input changes apply at once.
- [ ] **Pointer**: mouse speed/acceleration as on Hyprland (`pointer_speed`, `accel_profile`).

## 3. Daily things

- [ ] **Launch apps**: from the panel (Chrome, Files, a terminal): the window opens on an island
  and gets the focus; a second launch of a running app focuses it.
- [ ] **Islands/cameras**: two kitty on different islands; `Super+1…9` goes to the n-th island;
  `Super+Alt+Left/Right` makes the other monitor the active one, with Shift the window goes there;
  a click on a window on the other monitor focuses it without a flight.
- [ ] **Links**: a link clicked in kitty or a chat opens the browser and raises/focuses it
  (xdg-activation).
- [ ] **Notifications**: a click on a notification focuses its app; a window that asks for
  attention without a fresh click is marked urgent instead of stealing focus.
- [ ] **Maximize**: on a grid island (`Super+G`) a GTK title-bar double-click fills the island,
  again restores.
- [ ] **Dictation hold key**: hold the dictation key (Menu, or Super + the key left of Y),
  speak, let go → recording stops on release and the text is typed into the focused window; a
  short tap dictates until a pause → *note if release isn't seen (it cancels after 300 ms)*.
- [ ] **Lock on both monitors**: `Super+Ctrl+L` → lock screen on both monitors, nothing of the
  desktop visible, volume/brightness keys still work; unlock with the password → the focused
  window is focused again.
- [ ] **Idle**: leave it alone for the configured times → screens off, then lock; any input
  turns the screens back on.
- [ ] **Nightlight**: turn it on (panel search "nightlight") → both monitors turn warm; off →
  neutral; still warm after a VT switch and back → *note a monitor that doesn't change*.
- [ ] **Lid, docked**: lid closed with DP-2 connected → eDP-1 dark within ~1 s, windows reachable
  on DP-2; open → back. Lid closed while locked → eDP-1 stays on until unlock. Unplug DP-2 with
  the lid closed → eDP-1 comes back on (then logind suspends as configured).
- [ ] **Monitor Setup**: Setup → Monitors lists both monitors with make/model, DP-2's full mode
  list, no "not connected" duplicates of the migrated entries. Change DP-2's refresh rate:
  answer Revert, then again and Keep → `[[output]]` in luneo.toml changes, the screen follows.
- [ ] **Hotplug**: DP-2 cable out and in → windows stay, the focused one stays in view on eDP-1,
  DP-2 comes back showing an island.
- [ ] **Suspend/resume**: laptop alone, lid closed → suspends; open → lock screen, then picture
  and input on all monitors, no stuck modifier.
- [ ] **VT switch**: `Ctrl+Alt+F2` and back (`Ctrl+Alt+F1` or the VT the session runs on) →
  picture and input back, typing without stuck modifiers.
- [ ] **Screen sharing**: in Chrome open a getDisplayMedia test page (e.g. the WebRTC samples'
  "getDisplayMedia" demo) → luneo's panel asks, "Don't allow" is preselected; pick a screen →
  the page shows it live; pick a window, then a region; stop → the panel question is gone,
  nothing keeps sharing.
- [ ] **Screenshot**: luneo's capture (all modes) on both monitors.
- [ ] **X11 app**: `xeyes` (or any X11 app) → appears after ~0.3 s the first time, follows the
  pointer; `echo $DISPLAY` in kitty is set.
- [ ] **Idle cost and PSR**: nothing moving for 30 s → the `stats` lines in the luneo-wm journal
  stop; eDP-1 keeps `frames=0` while a video plays on DP-2 → *DP-2 stutters?*
- [ ] **Frame pacing**: flights between islands on DP-2 → `stats DP-2 … max_gap_ms` ≈ 10,
  `late=0`.
- [ ] **Direct scanout**: `mpv --fs` a video on DP-2 alone → GPU load lower than with
  `LUNEO_WM_NO_SCANOUT=1` (drop-in `Environment=`); optional:
  `sudo sh -c 'cat /sys/kernel/debug/dri/*/state'` shows the video's size on the primary plane
  (the glob must expand as root: debugfs isn't readable for the user).
- [ ] **Input latency**: typing and pointer feel as on Hyprland → *anything sluggish*.

## 4. WoW

- [ ] **Fullscreen + output**: start WoW → the migrated rule puts it fullscreen on DP-2 (also
  when the title appears only after mapping).
- [ ] **VRR**: the monitor's OSD shows the refresh following the fps; `stats … vrr=true`; back on
  the desktop `vrr=false`.
- [ ] **Mouse look**: hold the right button and move → the camera turns, the pointer neither
  leaves the window nor jumps when let go; nothing reaches the other monitor.
- [ ] **Keys**: WoW's own keys (also Super combinations it doesn't use) don't trigger luneo,
  except lock, volume/media and the rescue keys.
- [ ] **Alt-tab out and back**: focus another window and return → mouse look still works.

## 5. What to send back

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

## 6. Before installing the AUR package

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
