# System requirements outside the user's home (2026-12-05)

Everything luneo needs beyond `~/.local` and `~/.config`. Source for the AUR package and for the
planned system check (Setup → System on first login, `luneo doctor`). Keep it current: a feature
that needs root, a system package or a system service adds its row here when it is built.

| What | Needed for | Check | Today (KC's machine) | AUR package |
|---|---|---|---|---|
| `udisks2` | drive automount/eject (B-045) | UDisks2 on the system bus (`introspect .drives.connected`) | installed with pacman 2026-12-05 | `depends` |
| `power-profiles-daemon` | power profile per power source (B-052) | `org.freedesktop.UPower.PowerProfiles` on the system bus | present | `optdepends` |
| `upower` | battery, power source | UPower on the system bus | present | `depends` |
| NetworkManager | network mode, wired check | NM on the system bus | present | `optdepends` |
| BlueZ | Bluetooth mode | `org.bluez` on the system bus | present | `optdepends` |
| `systemd-coredump` | crash toasts (B-051) | `/var/lib/systemd/coredump` readable | present (systemd) | — |
| `fprintd` | fingerprint in lock screen and polkit dialog | `net.reactivated.Fprint` | missing since the reinstall | `optdepends` |
| `/usr/local/lib/luneo/net-reset` + polkit action `org.luneo.net-reset` | reset a hung USB network adapter | `introspect .wired.helper` | `sudo scripts/install-net-helper.sh` | `/usr/lib/luneo/net-reset` + `/usr/share/polkit-1/actions/` |
| `/usr/local/lib/luneo/browser-color` + `/etc/sudoers.d/luneo-browser-color` | Chrome theme colour (M8d) | `introspect .apptheme` | `sudo scripts/install-browser-helper.sh` | `/usr/lib/luneo/browser-color`; replace the sudoers rule by a polkit action (allow_active yes) |
| luneod as the only polkit agent | polkit dialog (M7b) | `introspect .polkit.error` | other agents disabled | conflict note / check for running agents |
| hyprland-protocols (CTM XML) | nightlight (B-083) | — | vendored in the repo, build only | — |

Not yet decided: helper paths. luneod looks in `/usr/local/lib/luneo` (dev install); the package
will use `/usr/lib/luneo`. luneod should try both (package first) before the AUR release.
