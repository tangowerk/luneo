# System services formerly from Omarchy (2026-12-05)

Omarchy is gone since the 2026-12-04 reinstall; these functions now live in luneod. All are
configurable on Setup → Desktop (defaults in parentheses).

## B-046 – never without a screen (`desktop.rs`)

On every monitor add/remove/reload (`desktop::layout_changed`, before `wsmap::reconcile`):

- luneo turned the laptop panel off for a closed lid (`lid_docked = display-off`) and the last
  external monitor goes → the panel comes back on (its configured rule) and `lid_alone` runs
  (lock).
- No monitor is on at all and an internal panel is disabled (e.g. by a rule) → enabled at runtime.

Unit-tested decision (`recover`); the real unplug needs the author.

## B-052 – power profile (`power.rs`, `[power]`)

At start and when the power source changes (UPower DisplayDevice state → plugged), luneod sets
`profile_ac` (balanced) / `profile_battery` (power-saver) through power-profiles-daemon
(`org.freedesktop.UPower.PowerProfiles.ActiveProfile`, allowed for the active user without a
password). A profile picked in between stays until the next change; empty leaves it alone.
`luneo --json introspect | jq .power`. A desktop without battery is never touched.

## B-051 – crash toasts (`crash.rs`, `[crash] toasts`)

inotify on `/var/lib/systemd/coredump` (systemd-coredump links cores in: CREATE). The file name
gives program, uid and pid; only the user's own count. A 2 s batch, one toast per program per
10 min, "Details" runs `coredumpctl info <pid>` in a terminal. Left out: Rust test threads
(`tests::x`), names starting with `test`, cargo artefacts (`name-<hex>` at comm length).
Live-tested with a SIGSEGV'd `sleep`. `luneo --json introspect | jq .crash`.

## B-045 – removable drives (`drives.rs`, `[drives] automount`)

udisks2 installed 2026-12-05 (was missing on the fresh system). luneod keeps its own system bus
connection with matches on UDisks2's ObjectManager and Filesystem property changes; the list comes
from `GetManagedObjects` (300 ms after a burst). A filesystem that appears on a removable drive
(Drive.Removable / MediaRemovable) or a loop device set up by the user is mounted with
`udisksctl mount --no-user-interaction` as a child; the toast "<label> mounted" opens the folder
(item target `open` → xdg-open). `drive.eject` (default: the last mounted; also "Eject <label>" in
the panel search) unmounts and powers off. Internal disks (HintSystem) are never listed.

Tests: `cargo test -p luneod drives -- --ignored` reads the real bus (root filesystem found with
its mount point, filtered out of the normal list). A loop device can't be set up from Claude's
shell (polkit asks for authentication): the plug test needs the author with a USB stick or SD card.

## B-083 – nightlight without hyprsunset (`ctm.rs`)

hyprsunset is not installed on the fresh system. luneod now binds Hyprland's
`hyprland_ctm_control_manager_v1` (XML vendored from hyprland-protocols, BSD-3) only while the
nightlight is on and sets a diagonal matrix (Tanner Helland's Kelvin fit, as hyprsunset) on every
output, again for outputs that appear later. Off = destroy the manager, which resets all outputs
to identity (also when luneod dies). If another client holds the CTM (`blocked`), luneo falls back
to a hyprsunset child as before. `luneo --json introspect | jq .display` (backend ctm/hyprsunset).
Tested: on/off via `display.nightlight`, no protocol error; `grim` doesn't show the matrix, so the
colour itself needs the author's eyes.

## Wired network health and adapter reset (`wired.rs`, 2026-12-05)

Background: unplugging the author's USB-C dock and plugging it back left its RTL8153 Ethernet with
carrier but receiving nothing (rx_packets stuck at 18): DHCP never answered, NetworkManager
retried every 45 s. A USB de-/re-authorize fixed it at once.

- luneod checks NetworkManager's wired device on every NM change (sysbus) and every 15 s only
  while a cable waits for its address. After 50 s (longer than one DHCP try) a toast: received
  < 5 packets on a USB adapter → "Wired network adapter hangs" with Reset; otherwise "Wired
  network: no address" with Network (opens the panel's network mode).
- `network.reset_adapter` (also "Reset wired adapter" in the network mode and the search) runs
  `pkexec /usr/local/lib/luneo/net-reset <iface>`: luneo's own polkit dialog asks for the
  password (auth_admin_keep). The helper only takes an interface name on a USB device and
  toggles that device's `authorized`. Install once: `sudo scripts/install-net-helper.sh`
  (helper + polkit action `org.luneo.net-reset`; `--remove` takes them away).
- The "No network" toast opens the panel's network mode (was nmtui in a terminal).
- Network list: Enter on a connection that is still coming up tries again (was: disconnect);
  a wired one waiting for DHCP says "waiting for an address". Activating a wired connection
  re-reads the device first (a replugged adapter is a new NetworkManager device).
- `luneo --json introspect | jq .wired` (verdict ok / no cable / waiting / adapter hangs / no
  dhcp, helper installed, usb).
