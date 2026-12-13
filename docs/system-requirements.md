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
| `yt-dlp` | music mode: YouTube search and streams (B-100) | `yt-dlp --version` | installed with pacman 2026-12-05 | `optdepends` |
| `ffmpeg` (+ the GPU's VA-API driver, e.g. mesa for AMD, `intel-media-driver`) | screen recording where the GPU has no Vulkan Video encode (B-054): luneo-rec feeds ffmpeg NV12 frames (VA-API, else libx264) | `ffmpeg -encoders \| grep h264_vaapi` | present | `optdepends` |
| `poppler` (`pdftoppm`, `pdfinfo`) | PDFs in the chats media viewer (B-116): the first 40 pages rendered as PNG into `$XDG_RUNTIME_DIR/luneo-docview-<pid>` while the viewer shows them | `luneo doctor` (pdftoppm) | present | `optdepends` |
| `mpv` | music mode: playback (B-100) | `mpv --version` | present | `optdepends` |
| `mpv-mpris` | music in the media row, media keys (B-100) | `/etc/mpv/scripts/mpris.so` | installed with pacman 2026-12-05 | `optdepends` |
| BlueZ | Bluetooth mode | `org.bluez` on the system bus | present | `optdepends` |
| `systemd-coredump` | crash toasts (B-051) | `/var/lib/systemd/coredump` readable | present (systemd) | — |
| `fprintd` | fingerprint in lock screen and polkit dialog; enrolling in Setup (B-025, runs `fprintd-list/-enroll/-delete`) | `net.reactivated.Fprint` | installed 2026-12-06 | `optdepends` |
| `/usr/local/lib/luneo/net-reset` + polkit action `org.luneo.net-reset` | reset a hung USB network adapter | `introspect .wired.helper` | `sudo scripts/install-net-helper.sh` | `/usr/lib/luneo/net-reset` + `/usr/share/polkit-1/actions/` |
| `python-gobject` | `scripts/fprint-orphans.py`: lists/deletes prints a match-on-chip reader kept from before a reinstall (they block enrolling that finger again) | `python3 -c 'import gi; gi.require_version("FPrint","2.0")'` | installed with pacman 2026-12-06 | `optdepends` (only for the script) |
| `/usr/local/lib/luneo/battery-threshold` + polkit action `org.luneo.battery-threshold` | battery charge limit in Setup (B-025) | `introspect .charge.helper` | `sudo scripts/install-battery-helper.sh` | `/usr/lib/luneo/battery-threshold` + `/usr/share/polkit-1/actions/` |
| `/usr/local/lib/luneo/sleep-delay` + polkit action `org.luneo.sleep-delay` (allow_active yes) | hibernate after suspend (B-059, Setup → Idle): writes `HibernateDelaySec` to `/etc/systemd/sleep.conf.d/luneo.conf` right before an idle/lid suspend-then-hibernate, only when the delay differs from the file and only after the user decided (C-05): `hibernate_after_s` written in luneo.toml (Setup → Idle, or the answer to luneo's one-time question after a battery suspend) or the file already exists. Until then a battery suspend is a plain suspend and the helper never runs. Without the helper (or logind's `CanSuspendThenHibernate` ≠ yes) luneo never asks | `introspect .idle.hibernate` | `sudo scripts/install-sleep-helper.sh` | `/usr/lib/luneo/sleep-delay` + `/usr/share/polkit-1/actions/` |
| `tailscaled` running and `tailscale set --operator=$USER` | optional: Tailscale on/off from the panel (network mode, `network.tailscale`): luneo writes `WantRunning` through tailscaled's local API, which needs root or the operator user | `luneo doctor` (tailscaled, tailscale-operator), `introspect .tailscale` | `sudo systemctl enable --now tailscaled; sudo tailscale set --operator=$USER` | not shipped (Tailscale is the user's choice); doctor says what is missing |
| swap ≥ RAM + `resume=` on the kernel command line | hibernate (B-059) | logind `CanHibernate` = yes | present (32 GB swap partition) | note in the README; luneo only offers hibernate when logind says yes |
| `/usr/local/lib/luneo/browser-color` + `/etc/sudoers.d/luneo-browser-color` | Chrome theme colour (M8d); runs only with `[theme] browser = true` (B-132 N5) | `introspect .apptheme` (`browser_enabled`), `luneo doctor` | `sudo scripts/install-browser-helper.sh` | `/usr/lib/luneo/browser-color` + polkit action `org.luneo.browser-color` (allow_active yes; luneod uses pkexec when the action file exists) |
| `vulkan-icd-loader` + a Vulkan 1.3 driver (`vulkan-radeon`, `vulkan-intel`, `nvidia-utils`; in VMs without GPU `vulkan-swrast`, with Venus `vulkan-virtio`) | all of luneo's drawing. A GPU driver on the compositor's device gives the zero-copy dmabuf path; any other device with the core features (incl. lavapipe) works through the wl_shm fallback (B-134, slower: a copy per frame) | `luneo doctor` (vulkan, render-path), luneod's log line `render path: …`, `introspect .render` | `vulkan-radeon` present | `depends` (`vulkan-driver` is provided by every Mesa Vulkan driver, `vulkan-swrast` included) |
| `adwaita-fonts`, `ttf-jetbrains-mono-nerd` | text (Adwaita Sans) and icons/monospace theme (JetBrainsMono Nerd Font) | `luneo doctor` (font-adwaita, font-jetbrains) | present | `depends` |
| `/etc/pam.d/luneo` | lock screen and polkit dialog password check (M7a) | file present | `sudo install -m644 pam/luneo /etc/pam.d/luneo` | `/etc/pam.d/luneo` (backup) |
| `systemd-run` (systemd) | each app in its own scope (B-049) | `command -v systemd-run` | present | — (systemd) |
| `tesseract` + data (`tesseract-data-eng`, plus the user's language, e.g. `-deu`) | text recognition in captures (`auto` reads the keyboard layout's language first, then English) | `tesseract --list-langs` | present | `optdepends` |
| luneod as the only polkit agent | polkit dialog (M7b) | `introspect .polkit.error` | other agents disabled | conflict note / check for running agents |
| `fastflowlm` + `flm pull whisper-v3:turbo` + user unit `luneo-stt.service` | dictation (B-061): speech to text on the NPU, OpenAI-compatible endpoint 127.0.0.1:52625 (any other endpoint in `[dictation] endpoint` works too, e.g. a whisper.cpp server) | `luneo doctor` (fastflowlm, stt-model, luneo-stt) | installed 2026-12-09; service waits for the re-login | `optdepends`; unit shipped in /usr/lib/systemd/user, enabled by the user |
| unlimited locked memory: `* soft/hard memlock unlimited` in `/etc/security/limits.d/`, `DefaultLimitMEMLOCK=infinity` in `/etc/systemd/system.conf.d/` (effective after a new login) | the NPU (amdxdna/XRT) maps its buffers locked; with the default 8 MB `flm serve` fails ("could not raise memlock limit") | `luneo doctor` (luneo-stt detail), `ulimit -l` | files installed 2026-12-09 | not shipped (system policy): doctor names both files |
| NPU stack: kernel driver `amdxdna`, `xrt` + `xrt-plugin-amdxdna` of matching versions | FastFlowLM on AMD Ryzen AI NPUs | `flm validate` | xrt held at 2.21.75 (`IgnorePkg = xrt`) until Arch rebuilds the plugin for xrt ≥ 2.25 | dependencies of `fastflowlm` |
| a Secret Service provider (`gnome-keyring`, `keepassxc` or `oo7`), unlocked at login | API keys of AI providers (`[ai.providers]` with `key = true`, Setup → AI `k`, B-120); the key of luneo-wa's SQLCipher store (B-116 encryption at rest: item `service=luneo whatsapp=store-key`; without an unlocked keyring the store stays plain and Setup → WhatsApp warns, a plain store is converted at the next start with a key) | `luneo doctor` (keyring: running/locked, read without activating it; keyring-pam: `pam_gnome_keyring` in `/etc/pam.d/greetd`; whatsapp-store: encrypted or not); `busctl --user status org.freedesktop.secrets` | `gnome-keyring` installed 2026-12-11; unlocked at login by `sudo scripts/install-keyring-pam.sh` (adds optional `pam_gnome_keyring.so` auth + session lines to `/etc/pam.d/greetd`, `--remove` undoes it). The keyring password must equal the login password | `optdepends` + Setup → System check (the PAM line stays a documented step: the package can't edit the display manager's PAM file) |
| `systemd-timedated` (systemd) + its polkit actions `org.freedesktop.timedate1.set-timezone/set-ntp/set-time` (auth_admin_keep) | Setup → Date & time (B-123): time zone, automatic time, time by hand through `timedatectl` children (luneod is the polkit agent and never waits on timedated itself); automatic time needs `systemd-timesyncd` enabled (CanNTP) | `timedatectl show` (CanNTP=yes) | present; asks the admin password in luneo's dialog | — (systemd); no extra polkit rule shipped, the password prompt is wanted |
| a logind seat session (or `seatd` running and the user in its group) + `libseat` (package `seatd`) | the luneo session (luneo-wm on a TTY, W5): libseat hands luneo-wm the DRM and input devices of the seat and switches VTs; with systemd-logind nothing extra is needed when the session is started from a TTY login or a login manager | `loginctl show-session $XDG_SESSION_ID -p Seat -p Active` (seat0, yes) | not used (KC runs Hyprland) | `depends` (`seatd` for libseat; the seatd *service* only on systems without logind) |
| `libinput`, `libgudev`, `libdrm`, `mesa` (libgbm), `libglvnd` (libEGL) + a GLES 3 driver | luneo-wm's DRM backend (W5) | `ldd /usr/bin/luneo-wm` | present | `depends` (luneo-git; the release PKGBUILD at the next tag) |
| `/usr/share/wayland-sessions/luneo.desktop`, `/usr/bin/luneo-session`, user units `luneo-wm.service` + `luneo-wm-shutdown.target` | "luneo" in the login manager: luneo-wm as a user service bound to `graphical-session.target`, luneod after it (`luneod.service` is pulled in by `luneo-wm.service` and ordered after it); one graphical session per user (`luneo-session` refuses a second) | `ls /usr/share/wayland-sessions/luneo.desktop`, `systemctl --user cat luneo-wm.service` | not installed | shipped by luneo-git (`contrib/session/`); nothing to enable |
| `xwayland-satellite` + `xorg-xwayland` | X11 apps in the luneo session (W6): luneo-wm reserves an X display at start (`DISPLAY=:N` in the session's environment) and starts xwayland-satellite on the first X client. Without it luneo-wm runs Wayland-only and leaves DISPLAY unset | `command -v xwayland-satellite`; `systemctl --user show-environment | grep ^DISPLAY` in the session | not used (KC runs Hyprland) | `optdepends` (luneo-git) |
| hyprland-protocols (CTM XML) | nightlight (B-083) | — | vendored in the repo, build only | — |

Helper paths: luneod tries `/usr/lib/luneo` (package) before `/usr/local/lib/luneo` (scripts/)
(`luneo_proto::helper`). The packages: `packaging/aur/luneo/PKGBUILD` (release tag) and `packaging/aur/luneo-git/PKGBUILD` (B-047), local test build
`scripts/test-pkgbuild.sh`.

## Changes to other programs' configs in the user's home

- **`~/.config/hypr/shaders/surface.frag`** (B-099, focus effects): only while "Inactive windows
  grey / darker" is on. Generated from the installed Hyprland's own shader
  (`/usr/include/hyprland/src/render/shaders/surface.frag.inc`, part of the `hyprland` package),
  marked as luneo's; a file luneo didn't write is never touched; removed when the effect is off.
  Applied with `hyprctl reloadshaders`. Check: `luneo --json introspect | jq .focus`. The AUR
  package needs nothing extra (the header comes with hyprland); after a Hyprland update luneo
  regenerates it at the next start, and drops it with an error if the shader changed shape.

Also part of the first-login setup / system check (B-095) and of `luneo uninstall` (B-004): each
is offered (opt-in where it changes behaviour), done by luneo itself, and undone on uninstall.

| What | Needed for | How luneo does it | Undo |
|---|---|---|---|
| `~/.config/hypr/hyprland.lua` → loader of the generated `luneo.lua` | Hyprland config (M12a) | backup `hyprland.lua.luneo-bak-*`, then the loader | restore the backup |
| `include ~/.local/state/luneo/theme/kitty.conf` in `~/.config/kitty/kitty.conf` (likewise foot/alacritty/ghostty) | app theming (M8d, B-088) | one appended include line | remove that line |
| GTK settings (gsettings color-scheme, gtk-theme, accent-color) | app theming | applied on theme switch, last value in `apptheme.json` | previous values |
| `@import` of `~/.local/state/luneo/theme/gtk/gtk-{3,4}.0.css` at the top of `~/.config/gtk-{3,4}.0/gtk.css` | GTK window backgrounds from the theme | luneod adds it when app theming is on (file created if missing, backup otherwise) | remove the comment + import line |
| `statusLine` in `~/.claude/settings.json` → `luneo claude-statusline` | KI-Abo gauges (B-096) | switch in Setup; an existing status line command is kept and chained (its output is shown) | put the previous `statusLine` back |
