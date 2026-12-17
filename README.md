# luneo

A Wayland desktop for Arch Linux in Rust: its own compositor (luneo-wm, tiling workspaces 1–9 per monitor)
and one small daemon with a panel with search and dashboard, notifications, lock screen,
capture and recording, settings, and AI agents that can see and drive the desktop. Goals: low memory (the whole layer well below 50 MB
PSS), no wakeups while idle, one consistent style, every change undoable.

![The panel (Super+Space): search, clock, switches, status chips, gauges, workspaces, notifications and agents](docs/screenshots/panel.png)

## What it does
- **Panel** on Super+Space: search over apps, windows, actions, settings, key binds, emoji,
  clipboard history; calculator, shell and web search; every workspace with its windows
  (icon and title, or window pictures); scrolling notifications; quick settings for audio,
  network (incl. Tailscale) and Bluetooth; media; music from YouTube.
- **Notifications**: a freedesktop notification server (actions, inline reply, images,
  sounds, do not disturb, per-app rules) with toasts.
- **Lock and idle**: lock screen with fingerprint, polkit agent, idle chain, screensaver.
- **Capture**: screenshots, OCR, annotation editor, screen recording (Vulkan Video, VA-API or
  x264) with webcam picture.
- **File dialogs**: luneo's own open/save dialog for every app that asks through the portal
  (GTK, Qt, Chrome, Firefox, Flatpak) over the window that asked: preview, Recent, workspace
  folders, file search; agents with access can use it too (docs/file-chooser.md).
- **Setup**: sorted by topic (look, windows, desktop, input, power, assistants, system) with
  monitors, key binds, window rules, luneo-wm's look and input, hot corners, idle chain, AI
  providers; typing searches every setting. Everything lives in `luneo.toml`.
- **Chats**: WhatsApp as a linked device (opt-in): read, reply, voice messages, media, AI
  reply suggestions.
- **Agents**: Claude Code sessions in the panel (state, questions with Allow/Deny, reply,
  diff), an MCP server with desktop tools for agents, and AI input in the search (`<`).
- **Undo**: every change luneo makes can be taken back with Super+Ctrl+Z (`luneo undo`).
- **Crash toasts** in plain words, the technical report one click further.
- **System updates** in Setup: what pacman would update (and, if you use yay or paru, the AUR),
  a quiet entry in the panel when new updates wait, the update itself in a terminal you see,
  and a restart hint after kernel, systemd or Mesa updates.

| Themes | Setup |
|---|---|
| ![Theme picker](docs/screenshots/themes.png) | ![Setup → Desktop](docs/screenshots/setup.png) |

**Status: early (0.1).** It runs daily on one laptop with an external monitor; other
hardware is untested. Expect rough edges and say what breaks in an issue.

## Layout
- `crates/render`: Vulkan renderer (SDF shapes, glyph atlas for small text, GPU vector text),
  presenting its own dmabufs with explicit sync. All `unsafe` Vulkan code lives here.
- `crates/wm`: `luneo-wm`, the compositor (Smithay; DRM/KMS on a TTY, nested in a window for tests).
- `crates/wmconf`: luneo-wm's sections of luneo.toml (shared by luneo-wm and luneod).
- `crates/luneod`: the daemon (one calloop loop for Wayland, IPC, luneo-wm, PipeWire, udev) and `osd-demo`.
- `crates/luneo`: the command line interface.
- `crates/lock`: `luneo-lock`, the lock screen and (with `--polkit`) the polkit dialog (separate
  processes: the password never enters luneod).
- `crates/rec`: `luneo-rec`, the screen recorder (Vulkan Video H.264, Opus, fragmented MP4,
  webcam picture via V4L2).
- `crates/edit`: `luneo-edit`, the screenshot annotation editor (GPU window, CPU export).
- `crates/wa`: `luneo-wa`, the WhatsApp helper (linked device, opt-in in Setup → WhatsApp; chats
  stay in `~/.local/state/luneo/whatsapp`).
- `crates/proto`: IPC types (JSON lines over a Unix socket).
- `spike/`, `mockups/`, `docs/`: measurement references, style mockups, analysis and results.

## Install (Arch Linux)
**Requirements**: Arch Linux (or an Arch-based distribution), a login manager that lists
Wayland sessions (greetd, SDDM, GDM …) and a Vulkan GPU driver (`vulkan-radeon`,
`vulkan-intel` or `nvidia-utils`). Without a usable GPU (a VM without 3D acceleration) luneo
still runs, slower: luneo-wm draws on the CPU (Pixman, without shadows, blur and animations) and
luneod needs `vulkan-swrast`; `luneo doctor` says which way it draws. luneo is its own session
("luneo" at the login screen); it does not run inside Plasma, GNOME or Hyprland. Releases up
to 0.2 ran on Hyprland; from 0.3 on luneo brings its own compositor, luneo-wm. Coming from 0.2:
your luneo.toml is carried over on the first start (backups next to it), see
[the 0.3.0 notes](docs/release-notes/v0.3.0.md).

**NVIDIA** (proprietary driver): untested so far, reports are welcome (an issue with the output
of `luneo doctor` and `journalctl --user -u luneo-wm -b`). It needs kernel modesetting
(`nvidia_drm.modeset=1`, the default since driver 560) and a driver with explicit sync (555 or
newer; older ones flicker). The package installs an application profile
(`/etc/nvidia/nvidia-application-profiles-rc.d/50-luneo-wm.json`) without which the driver keeps
about 1 GiB of video memory for the compositor; `luneo doctor` checks both. luneo-wm uses one GPU:
on a laptop with two, monitors wired to the second GPU stay dark.

luneo is not in the AUR; the package recipes live in this repository.

**Release package**: download the package and its checksums from the
[latest release](https://github.com/tangowerk/luneo/releases/latest) (built by GitHub Actions),
check and install it:

```sh
v=$(curl -fsSL https://api.github.com/repos/tangowerk/luneo/releases/latest | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p')
curl -fLO "https://github.com/tangowerk/luneo/releases/download/v$v/luneo-$v-1-x86_64.pkg.tar.zst"
curl -fLO "https://github.com/tangowerk/luneo/releases/download/v$v/sha256sums.txt"
sha256sum -c --ignore-missing sha256sums.txt
sudo pacman -U "luneo-$v-1-x86_64.pkg.tar.zst"
luneo doctor                        # what is still missing (optional packages, MCP for Claude Code)
```

Then log out and choose the **luneo** session at the login screen; it starts luneo-wm and
luneod. If luneod doesn't come up, **Ctrl+Alt+Return** still opens a terminal (run
`luneo doctor` there) and **Super+Shift+Escape** ends the session.

**From source**: `packaging/aur/luneo` builds the latest release tag, `packaging/aur/luneo-git`
the current `main`:

```sh
git clone https://github.com/tangowerk/luneo.git
cd luneo/packaging/aur/luneo        # or luneo-git
makepkg -si                         # build dependencies come from the official repos
```

Update a `-git` build with `git pull` in the clone and `makepkg -si` again. The package ships
the lock screen's PAM file, the root helpers with their polkit actions and luneo's data;
optional features list their packages as optdepends. Before removing the package run
`luneo uninstall` as your user (it undoes luneo's changes in your home), then
`sudo pacman -R luneo` (or `luneo-git`). Don't use `-Rs` unless you want luneo's dependencies
gone too. AUR helpers can build the same directories (`paru -Bi .` or `yay -Bi .`).

## First steps
- **Super+Space** opens the panel. Type to search; Enter runs, Ctrl+Enter runs the
  alternative (a `>` command in the background, copy instead of paste), Tab shows actions.
- **F1** in the panel lists the keys of the view you are in, then every bind.
- **Workspaces**: every monitor has the workspaces 1–9. Super+1…9 shows one, Super+Shift+1…9
  sends the focused window there, Super+Tab goes through the workspaces in use. A new window
  opens on the workspace you are on; a window rule (`[[window_rule]] workspace`) can send an
  app elsewhere. Layouts per workspace, Super+L steps through them: master and stack
  (Super+Ctrl+Enter swaps with the master), grid, dwindle (a new window halves the focused one)
  and scrolling columns (the focused column scrolls into sight). Super+right-drag moves a
  divider or a column's edge, Super+left-drag swaps two windows; dragged over a monitor's edge
  a window moves to the other monitor. Setup → Look sets the layout a workspace starts with
  (`[look] layout`). The focus follows the mouse (Setup → luneo-wm → Input to turn it off).
- **Window headers**: hidden until asked for (a click on the small grip at a window's top, or
  Super+H for all windows; Esc hides them), a bar over each window shows the folder it works in (its agent's,
  its terminal's, from its title or open files; Folder › picks one by hand), git, the folder's
  notes and the agent's state. A click on it opens the notes, + Note, Folder › and Move ›;
  holding Super shows the buttons in every bar (docs/r3-window-header.md).
- **Setup** (type "setup" in the panel) has the AI provider and every setting; Del on a value
  goes back to luneo's default. Themes and backgrounds have pickers of their own ("theme").
- At the first login luneo runs its system check and says in a toast what is missing;
  `luneo doctor` shows it any time, Setup → System check installs it.
- Shift+Enter always means a new line (chat, AI follow-ups).

## Build
Needs Rust (2024 edition), `shaderc` (glslc), `clang` (pipewire-rs bindings), `opus`, and the
PipeWire, libudev, libdbus and libxkbcommon development files (part of the regular Arch packages).

```sh
cargo build --release --workspace
target/release/luneod &          # or: contrib/systemd/luneod.service
target/release/luneo volume +    # see `luneo --help`
target/release/luneo undo
```

User install without root: `scripts/install-user.sh` (binaries to `~/.local/bin`, an enabled
user unit). It also installs the luneo session (luneo-wm, `luneo-session`, their user
units; `--no-wm` skips it) and prints the `sudo` lines for its system files (login manager entry, portal backend);
`scripts/install-user.sh --uninstall-wm` removes that part again, `--dry-run` shows what would change, `--help` lists
the options.

## CLI
```
luneo volume [+|-|+N|-N|N|mute|unmute|toggle]   luneo brightness [+|-|+N|-N|N|max|min]
luneo theme <name>                              luneo set osd.timeout_ms 900
luneo panel [toggle|show|hide] [MODE] [QUERY…]  luneo item "Title" body=… kind=needs urgency=urgent
luneo panel themes|backgrounds                  pickers with preview
luneo panel clipboard|emoji                     clipboard history, emoji picker
luneo panel menu                                system menu (power, toggles, audio, displays)
luneo panel keys                                key bind lookup (F1 in the panel: the view's keys first)
luneo ask [--dry-run] [--new] "mach leiser"
luneo media play-pause|next|prev                media player that started playing last
luneo capture [screenshot|edit|text|ask|color] [select|monitor|window] [SECONDS] [OUTPUT]
luneo edit [FILE|clipboard]                     annotate an image (default: the last screenshot)
luneo record [toggle|stop|pause|select|monitor [OUTPUT]|window]   screen recording
luneo items [clear]                             luneo item rm <id> | item rm source=<s>
luneo run <action> key=value … [--dry-run] [--yes]
luneo undo | journal | actions | introspect | subscribe [prefix …]
luneo mcp                                       MCP server on stdio (for agents)
luneo agent stop                                kill switch: end all agent screen/input access
luneo minimize [ADDR] | restore [ADDR]          minimize (restore from the panel's search) / bring back
luneo launch [--focus REGEX] [--here] -- CMD    launch-or-focus; --here: focused terminal's directory
luneo close-all [--yes]                         close every window (menu: second Enter)
luneo kbd [cycle|+|-|N]                         keyboard backlight (leds *kbd_backlight*)
luneo output next|<sink>                        next audio output (OSD)
```

The panel's search also finds every described key bind (`luneo panel keys` lists them
all, with the search prefixes and the capture overlay keys; F1 puts the current view's keys
on top): Enter runs a bind (replayed
through the virtual keyboard). Minimized windows are found as windows and restored on Enter.

Config: `~/.config/luneo/luneo.toml` (reloaded on save; settings and `luneo set` keep comments).

AI provider (any OpenAI-compatible endpoint or the Anthropic API; keys live in the Secret
Service, set them with the panel setting "AI key: <name>" or `secret-tool`):
```toml
[ai]
provider = "local"

[ai.providers.local]
type = "openai"                       # or "anthropic"
url = "http://localhost:8080/v1"
model = "qwen3"
key = false                           # true: look up service=luneo provider=local
temperature = 0

# Claude Code CLI signed in with your own Claude subscription: luneo runs `claude -p` with its
# own prompt and only the luneo MCP server; reading tools run freely, shell and file changes
# are asked in the panel.
[ai.providers.claude]
type = "claude-code"
model = "opus"
effort = "low"
# command = "/path/to/claude"         # default: claude from PATH or ~/.local/bin
```

MCP server for agents: about 20 grouped tools (`audio`, `window`, `screen`, `mouse` …), each with
an `op` field (`group:op` names one, e.g. `window:focus`), covering all actions except `ai.*`, plus
`desktop_state` and `test_monitor`. `luneo mcp --profile core` offers the smaller set the panel AI
uses (no input, test or panel tools). Reading is free; the first changing call per connection asks in the panel for one grant (declined after
60 s), after that only logout, reboot and shutdown ask again. Reversible changes go to the undo
journal:
```
claude mcp add -s user luneo -- luneo mcp
```

luneo-wm (luneo's own compositor) reads its own sections of luneo.toml: `[[output]]` (mode,
position, scale, VRR per monitor), `[input]` (keyboard layout, key repeat, touchpad and pointer),
`[look]` (gaps, rounded corners, dimming, fade) and `[[window_rule]]` (app_id/title regexes →
workspace, output, fullscreen, floating, size, `blur = true` behind a see-through window); Setup → luneo-wm has the pages Look, Window rules and
Input for them. luneod filled them once from an older luneo's `[hypr]` section (backup
`luneo.toml.pre-w8`; before going back to a luneod older than W8, which rejects the new
sections: `cp luneo.toml.pre-w8 luneo.toml && rm luneo.toml.pre-w8`); reference and migration table: docs/w8-luneo-wm.md "Config".
```toml
[[output]]
name = "eDP-1"
scale = 1.5

[input]
kb_layout = "de"

[look]
gap = 5
gap_out = 5
rounding = 15
single = "16:10"          # a window alone on an ultrawide stays centred in this shape ("off": fills it)
single_min_aspect = 2.0   # from which screen shape (width / height) that applies
single_margin = 8
header = "hidden"         # window headers: hidden over the window's top until its grip is clicked or Super+H, or "always" above it
fullscreen = "pseudo"     # an app going fullscreen keeps its window's place ("real": covers the screen; games always do)
shadow = 18               # soft shadow under each window, in pixels (0: none); shadow_strength = 0.35
fade_zoom = 0.94          # windows grow from 94 % as they fade in, shrink as they close (1: no zoom)
slide_ms = 180            # windows the layout moves slide there (0: they jump)
blur = 3                  # the desktop background blurred behind see-through panel, OSD and toasts (Glass), 0: off

[render]
backend = "auto"          # "gles" (the GPU), "pixman" (the CPU); auto: the GPU unless only a software rasteriser is there (next login)
```

Binds: luneo's defaults are in `assets/binds.toml` (Super+Space opens the panel); change them
in Setup → Keys or under `[[bind]]` in luneo.toml (an entry on the same keys replaces luneo's,
`unbind = true` removes it). Binds from before 0.2 under `[[hypr.bind]]` are moved to `[[bind]]`
once (backup `luneo.toml.pre-w9`).

Backgrounds and themes: luneod draws the desktop background itself (one background layer
surface per output, decoded at the output's size, crossfade on a change, no commits otherwise).
Ember ships four generated backgrounds (`assets/themes/ember/backgrounds`, city by default);
Lunar and Glass, and any image that fails to load, get a procedural backdrop from the theme
colours. Pickers: `luneo panel themes` / `luneo panel backgrounds` (Super+Ctrl+T,
Super+Ctrl+Space in the runtime binds) with a large preview; ↑↓ previews live, Enter applies,
Esc reverts. The background picked per theme is kept in `~/.local/state/luneo/backgrounds.json`.
```toml
[background]
enabled = true            # false: leave the background to another program
path = ""                 # an image for every theme (overrides the picker)
fade_ms = 400
```
Own themes live in `~/.config/luneo/themes/<name>/` (a directory named like a built-in theme
only adds backgrounds to it):
```toml
# ~/.config/luneo/themes/dusk/theme.toml
base = "lunar"            # ember, lunar or glass
background = "hills.jpg"  # default from backgrounds/, or "procedural"
accent = "#ff8800"        # any [theme.overrides] token
```

Notifications: luneod serves `org.freedesktop.Notifications` when no other daemon holds the
name (it waits in the bus queue and takes over once the name is released). Toasts last ~4 s,
critical ones stay, low ones go to the panel only; everything lands in the panel column.
```toml
[notify]
dnd = false               # also: luneo run notify.dnd (undoable)
fullscreen_quiet = true   # no toasts while the focused window is fullscreen
sound = true              # bundled default sounds (Kenney, CC0); apps' own sounds still play

[[notify.rule]]           # first match wins; globs on app name and summary
app = "Spotify"
mute = true               # panel only; also: hide, urgency = "low|normal|critical", sound = false
```
Images: app icons come from the GTK icon theme (`[theme] icon_theme = "…"` overrides it);
notification images (`image-data`, `image-path`, local files only) show as a round avatar when
small or square, else as a preview under the text.
Conformance check: `scripts/notify-matrix.sh` (see the script header for a private test bus).

Clipboard: luneod keeps a history of copies through `ext-data-control` (no wl-clipboard):
text, or PNG/JPEG when there is no text, up to 200 entries and 50 MB of images in
`~/.local/state/luneo/clipboard/`. Copies marked sensitive (`x-kde-passwordManagerHint`, as
password managers do) are skipped. `luneo panel clipboard` (Super+Ctrl+V) lists it with a
preview: Enter pastes (clipboard and primary selection, then Shift+Insert through a virtual
keyboard, so terminals paste it too), Ctrl+C only copies, Del deletes an entry.
`[clipboard] history = false` turns it off; `luneo run clipboard.clear --yes` empties it.
Emoji: `luneo panel emoji` (Super+Ctrl+E) searches English and German CLDR keywords
(`assets/emoji`, built by `scripts/gen-emoji.py`; Unicode License v3) and inserts the emoji the
same way, marked sensitive. Colour emoji render everywhere (Noto Color Emoji).

System menu: `luneo panel menu` (Super+Esc, power key) lists lock, suspend, hibernate (when
logind can), log out, restart and shut down (the last three need a second Enter), the toggles
do not disturb, stay awake and nightlight (`[display] nightlight`, a colour matrix in luneo-wm,
`nightlight_k` default 4000), the audio output (available sinks only; streams move along) and
the scale of built-in panels (mirroring is not available in luneo-wm yet). The
entries are found in the normal search too; agents use the `system.*`, `display.*` and
`audio.output` actions.

Media keys: `luneo media play-pause|next|prev` (XF86AudioPlay/Next/Prev) go over MPRIS to the
player that started playing last; the OSD shows title, artist and cover (local `file://` art),
the info panel a media row with buttons.

Lock screen: `luneo lock` (also the panel and `loginctl lock-session`) starts `luneo-lock`
(ext-session-lock-v1): password via PAM and fingerprint via fprintd at the same time, one
surface per output, CPU fallback without Vulkan. It needs the PAM service file
`/etc/pam.d/luneo`: the package installs it; a build from source installs it once with
```sh
sudo install -m644 pam/luneo /etc/pam.d/luneo   # luneo-lock refuses to lock without it
```
If luneo-lock dies, the session stays locked (luneo-wm lets a new lock client take over) and
luneod starts a new one.
The idle chain replaces hypridle (stop it, it holds `org.freedesktop.ScreenSaver`):
```toml
[idle]
lock_before_sleep = true   # logind delay inhibitor: the lock is up before the system sleeps
[idle.ac]                  # seconds without input, 0 = never (Setup → Idle)
saver_after_s = 300
lock_after_s = 600         # at or before the screensaver: it runs on the lock screen
screen_off_after_s = 900
suspend_after_s = 36000
hibernate_after_s = 0      # > 0: suspend-then-hibernate, hibernates this long after suspend
[idle.battery]
saver_after_s = 120
lock_after_s = 300
screen_off_after_s = 420
suspend_after_s = 900
hibernate_after_s = 7200   # asked once: until set here or answered, a plain suspend
[screensaver]              # "Synapse"
activity = 65              # 0..100
chaos = 65
density = 50
fps = 30                   # 15 on battery (fps_battery)
clock = true
```
Hibernate after suspend writes `HibernateDelaySec` through a root helper
(`sudo scripts/install-sleep-helper.sh`, comes with the package). luneo doesn't use it unasked:
after the first battery suspend it asks once ("Hibernate after 2 h" / "Just suspend") and stores
the answer as `[idle.battery] hibernate_after_s`.
Video in fullscreen (Wayland idle inhibitors), `org.freedesktop.ScreenSaver.Inhibit` and
`luneo awake` hold lock and suspend; logind `idle` inhibitors (downloads, builds) hold only the
suspend.

System updates (Setup → System updates): `checkupdates` (packages `pacman-contrib` and `fakeroot`,
the page offers them) looks for updates without root, every 6 h, a minute after a resume, never on the
power-saver profile. A new set of updates puts one quiet entry into the panel's feed (no
toast). "Update the system" opens a terminal with `pkexec pacman -Syu`: pacman's questions stay
yours, nothing runs with `--noconfirm`. With `yay` or `paru` installed the page also lists AUR
updates (a query, no build); updating them opens the helper's own `-Sua` in a terminal after a
one-time confirmation: AUR packages are user-submitted and unreviewed, read each PKGBUILD.
```toml
[updates]
interval_hours = 6   # 0: only when the page opens
notify = true        # the feed entry
aur = true           # list AUR updates when yay or paru is installed
```

Polkit agent: luneod registers as the session's authentication agent (`[polkit] enabled = true`,
the default; it fails harmlessly while another agent such as Omarchy's shell plugin holds the
session, or while luneod was started by hand from another login session such as ssh or a TTY;
`luneo doctor` names the cause). Each request opens `luneo-lock --polkit`, a centred dialog on
the focused monitor that relays the PAM conversation of polkit's own helper (fingerprint first,
then the password, as `/etc/pam.d/polkit-1` orders them); requests are queued one at a time.

App theming: every applied theme change (picker Enter, `luneo theme`, config edits, undo)
renders the theme's palette into app files under `~/.local/state/luneo/theme/` and reloads what
changed: foot (new windows via the include, running ones through OSC
colour sequences on their terminals), btop (SIGUSR2), Neovim (generated `luneo` colour scheme,
reloaded in every running instance), alacritty/kitty/ghostty, GTK (`gsettings`: dark/light,
Adwaita, nearest libadwaita accent). The theme picker's live preview stays inside luneo.
`scripts/switch-apptheme.sh [--dry-run]` points the app configs at these files once (backups
`*.luneo-bak-*`). Templates (`{{ red }}`, `{{ red_strip }}`, `{{ red_rgb }}`, `{{ theme }}`,
`{{ mode }}`) ship in `assets/templates`; a file with the same relative path in
`~/.config/luneo/templates` replaces one. A user theme sets colours in `[palette]` of its
theme.toml; more files with their own reload command:
```toml
[[template]]                # hand edits only: config.set refuses `template`
src = "waybar.css"          # in ~/.config/luneo/templates (or an absolute path)
dest = "~/.config/waybar/colors.css"
reload = "pkill -SIGUSR2 waybar"
```
`[theme] apps = false` turns all of it off. The browser colour (Chrome-family managed policy)
runs a root helper, so it is off until you turn it on: `luneo set theme.browser true` (the
package ships the helper; from source `sudo scripts/install-browser-helper.sh`, `--remove` undoes
it).

Capture: `luneo capture` (Print) opens a live selection overlay on every monitor: click a window,
drag a region, Enter takes the monitor under the pointer, 3 or 5 the same after a countdown, Esc
cancels. S / E / T / A / C switch the mode: screenshot (PNG in `XDG_PICTURES_DIR/Screenshots` as
`screenshot-YYYY-MM-DD_HH-MM-SS-<app>.png`, copied to the clipboard, toast with preview and the
actions open / folder / text / ask AI / delete), text (local `tesseract`, `[capture]
ocr_languages = "eng+deu"`, the text goes to the clipboard), ask AI (the panel's `<` input with
the image attached; providers with `vision = false` – default for `type = "openai"` – get the
recognised text instead) and colour (magnifier with pixel grid, Tab: hex / rgb() / hsl(), click
copies). `luneo capture screenshot monitor` (Shift+Print) skips the overlay; the system menu has
"Screenshot in 3 s / 5 s", "Recognise text" and "Colour picker". Capture uses
ext-image-copy-capture-v1 (windows by their ext-foreign-toplevel handle, so a covered window
comes out whole).
Annotating: mode E in the overlay, the screenshot toast's "Edit", `luneo edit [FILE]`, the system
menu's "Edit last screenshot" or Tab on an image in the clipboard history open `luneo-edit`, a
floating window of its own process. Tools (toolbar or keys): V select, A arrow, R rectangle,
P pen, T text, N numbered markers, B pixelate (coarse blocks, no blur), H highlighter, C crop;
1–6 colours, three sizes. Objects stay editable (select, move, Delete, change colour/size),
Ctrl+Z / Ctrl+Shift+Z undo and redo, wheel or +/− zoom at the pointer, 0 fits, Space+drag pans.
Enter copies the result, saves it as `<name>-annotated.png` next to the original and closes;
Ctrl+C copies, Ctrl+S saves, Esc discards (asks once when something changed). The window draws
on the GPU, the PNG is drawn by the same code on the CPU (tiny-skia).
Recording: R in the overlay (or `luneo record`, Alt+Print) records a window, region or monitor
with `luneo-rec`, a separate process: H.264 via Vulkan Video (no CPU/VA-API fallback), Opus audio,
fragmented MP4 (a crash leaves a playable file), variable frame rate up to `[capture] video_fps`
(60), `video_quality` low/medium/high/near-lossless, `video_cursor`. D / M in the overlay toggle
desktop audio and microphone, W the webcam (all kept for next time). The webcam picture is
composited by luneo-rec into the video (also for window recordings) as a rounded 16:9 box with
an accent border. The overlay and a paused recording show the live camera picture where it goes
(drag to move, wheel to resize, remembered); luneod itself never opens the camera (`luneo-rec
--preview` or the paused recorder send small frames). `[capture] webcam`
= `auto` (an external camera, else the built-in one), `off`, a device path or part of its name.
A pill outside the recorded area shows the time with pause and stop (and a camera button when a
webcam exists) (on another monitor for monitor recordings it shows only "REC": every
update there could cost the recorded monitor a frame); Alt+Print again stops, Shift+Alt+Print
pauses. Files go to `XDG_VIDEOS_DIR/Screencasts` (`video_dir`), the toast offers open / folder /
copy path / GIF / Small MP4 / delete. GIF (15 fps, at most 960 px wide) and Small MP4 (H.264 CRF 28,
at most 1080p, AAC 96k) are made by ffmpeg next to the recording (`name.gif`, `name-small.mp4`; never
overwritten, `-2`, `-3` …), one at a time, with a progress notification that can be cancelled (the
partial file is removed); the result toast has open / folder / copy file (a `text/uri-list`, pasteable
into chat apps). Needs `ffmpeg` (and `ffprobe`). A window recording follows the window; later resizes are fitted with borders.

Agents see the screen through MCP: `screen:capture` (monitor, all, a window by address – also on
hidden workspaces – or a region), `screen:zoom` (a part of an earlier image at full resolution)
and `screen:ocr`. Images go out as JPEG with the long edge ≤ 1568 px; the full-resolution copy
stays in `$XDG_RUNTIME_DIR/luneo-agent/` (last 8). Over time: `screen:wait` (returns when a
window/region/monitor changes, ≤ 120 s), `screen:contact_sheet` (up to 4x4 timestamped frames
over ≤ 120 s in one image; with `background: true` it keeps taking them while the agent acts and
`sheet: N` collects the picture) and `screen:record` (start/stop a recording file, ≤ 5 min, prefix
`luneo-agent-`, stopped by the kill switch; never with the webcam). `screen:annotate` draws arrows,
boxes, text, numbered markers, pixelation, highlights and a crop onto a screenshot (image id) or
file without a window and returns the result; `open: true` opens it in the editor with the
objects still editable.

Agents also act like a person at the desk: `mouse:click`, `mouse:move`, `mouse:drag`,
`mouse:scroll` (coordinates in pixels of the newest screenshot, window-relative or global),
`keyboard:press` and `keyboard:type` (to the focused window through a virtual keyboard, any character, or
to a window by address, which gets the focus first) and `keyboard:wait`;
each can return a screenshot afterwards. An external agent's first changing call per MCP
connection asks in the panel ("… wants to control the desktop"); that one grant covers
everything (also closing windows, notification actions and reading the clipboard) and ends with
the connection or after 30 minutes unused. While a grant exists, a pill on every monitor names
the agent and shows each action for ~2 s on the monitor it touches (click: stop), agent clicks
show a short ring, and real mouse/keyboard input pauses the agent until 3 s after the user's last
input. Super+Ctrl+Esc (`luneo agent stop`) ends every grant (those connections can't ask again)
and a running panel AI request. No access at all while the screen is locked, a polkit dialog
or a luneo confirmation is open. The panel's own AI runs without confirmations once the
request is submitted (except logout, reboot, shutdown); it gets the screen tools but not the
input tools (the panel holds the keyboard).

For testing their own programs, agents get more (details in `docs/m9-agent-tools.md`): `app:exec`
(command, args, env, cwd; waits for the program's window, logs to
`$XDG_RUNTIME_DIR/luneo-agent/`), `window:wait`, `window:set` (position, size, floating,
fullscreen; undoable), `screen:wait` until a change, stillness or a text (OCR), held keys and
buttons (`keyboard:down`/`keyboard:up`, `mouse:down`/`mouse:up`, `hold_ms`; released when the user takes
over, the connection ends or after 30 s), lossless PNG files and `screen:compare` with a diff
image, `clipboard:set` and `clipboard:read` (never password-manager entries). `test_monitor`
creates a virtual monitor of the agent's own (up to 4, `LUNEO-TEST-n`) that the user watches in a
small preview window: programs started there with `exec workspace=…` can be typed into by window
address while the user keeps working; after a mouse action there the pointer and focus go back
to the user. It goes when the user ends the grant, or 60 s after the connection closed (a new
connection of the same agent takes it over); windows the agent didn't start come to the user's
workspace. `desktop_state` also shows luneo's own panel and toasts and the panel
AI's state; `panel:ask` and `panel:show` (`query`, `submit`; a `>` command only with the grant) drive the panel visibly,
`panel:ai_wait` returns its answer.

Agents read window contents through AT-SPI instead of pixels where apps support it:
`ui:tree` returns the visible accessibility tree as indented lines with refs
(`- button "Send" [focused] ref=e12`, fields with their value, text of paragraphs; a ref loads a
subtree), `ui:find` searches it by role, name or text, and `ui:act` uses an element
without the mouse: its action (press, toggle …), focus, scroll into view, set or insert text,
set a value, select. Text, value, selection and checked-state changes go into the undo journal
(not for password fields). Refs also work in the mouse tools (`ref` instead of x, y: the element's
centre). Acted-on elements get a short frame. Windows without a tree (foot, games) get OCR text
lines with window-relative boxes. luneod switches `toolkit-accessibility` on once (gsettings) so
Chromium and Electron start with their bridge, which stays dormant until an agent reads; the
AT-SPI client runs in its own thread, started on the first call.

Uninstall: `luneo uninstall` (also from a TTY; `--dry-run` shows the plan, `--yes` skips the
question) stops and disables luneod and undoes what luneo changed in your home (theme includes,
GTK, the Claude Code hook; a `hyprland.lua` an older luneo replaced comes back too, and users who
came from Omarchy get its notification, polkit and lock plugins, idle timers and hypridle back).
Binaries, luneo.toml and backups stay; `systemctl --user enable --now luneod` brings luneod back (from a source checkout also `scripts/install-user.sh`).

## License
GPL-3.0-only, see `LICENSE`.
