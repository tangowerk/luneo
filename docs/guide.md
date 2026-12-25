# luneo user guide

The details behind the [README](../README.md): daily use, the command line and every config
section. Agents and the MCP server have their own page: [agents.md](agents.md). What the words mean: [glossary.md](glossary.md). All settings
live in `~/.config/luneo/luneo.toml` (reloaded on save) and most of them in Setup as well.

- [Daily use](#daily-use)
- [Command line](#command-line)
- [Features](#features)
- [AI](#ai)
- [luneo-wm: monitors, input, look, window rules](#luneo-wm-monitors-input-look-window-rules)
- [Key binds](#key-binds)
- [Themes](#themes)
- [Notifications](#notifications)
- [Clipboard and emoji](#clipboard-and-emoji)
- [System menu and media keys](#system-menu-and-media-keys)
- [Lock screen and idle](#lock-screen-and-idle)
- [Power, games, programs at login](#power-games-programs-at-login)
- [System updates](#system-updates)
- [Polkit agent](#polkit-agent)
- [App theming](#app-theming)
- [Capture, annotation, recording](#capture-annotation-recording)
- [Network displays (Moonlight)](#network-displays-moonlight)
- [NVIDIA](#nvidia)
- [Install details and uninstall](#install-details-and-uninstall)

## Daily use
- **Super+Space** opens the panel. Type to search; Enter runs, Ctrl+Enter runs the
  alternative (a `>` command in the background, copy instead of paste), → at the end of what you
  typed shows the actions of the selected hit, Tab takes the text to the AI's window.
- **F1** in the panel lists the keys of the view you are in, then every bind.
- **Apps**: every main window is an app with a fixed place in one list, shown on the left of
  every monitor. Each monitor shows one app, or two side by side (dual view, Super+D).
  Super+1…9 brings the app in place n to this monitor, Super+Shift+1…9 beside the focused one,
  Super+Tab the app used before, Alt+Tab goes through the apps by use, Super+wheel through the
  list. Super+←/→ moves between the halves of a dual view (else to the next monitor's app),
  Super+Shift+←/→ swaps them, Super+−/+ moves the divider, Super+T floats an app, Super+W
  closes it, Super+P keeps its picture in a corner while you use another (picture-in-picture;
  corner and width: Setup → Picture-in-picture & zoom). A terminal's app is its project folder. The Notes symbol
  under the clock shows the notes of the directory the terminal is in, or of the app, first, then the inbox; a click opens one in the Notes window, Super+N writes a quick one
  ([b199-stage.md](b199-stage.md)).
- **Super alone** opens the panel, and so does the top left screen corner (hot corners: Setup → Panel). The frame
  stays visible: clock, status chips (System menu, audio, network, Bluetooth, battery, notes, copy, paste), agent dots,
  gauges, the app list, programs that run without a window, music and the notifications.
- **Audio**, **Network** and **Bluetooth** are apps of luneo: click their status chip, or type their name in the panel.
- **Files**: every app's open and save dialog is luneo's own ([file-chooser.md](file-chooser.md)).
- **Setup** (type "setup" in the panel) has the AI provider and every setting; Del on a value
  goes back to luneo's default. Themes have an app of their own ("theme").
- At the first login luneo runs its system check and says in the welcome notification what it found;
  `luneo doctor` shows it any time, Setup → System check installs it.
- After an update of luneo itself `luneo restart-wm` starts the new version without logging out (every app closes).
- Ctrl+Alt+Delete closes every app; luneo asks first.
- Shift+Enter always means a new line (chat, AI follow-ups).

## Browser: tabs as apps
luneo shows every Chrome or Chromium tab as an app of its own, with back, forward, reload and
the address in the frame. luneo's package installs the browser extension this needs by a browser
policy, so Chrome says "Managed by your organization". The policy covers this extension only, and
outside a luneo session the extension does nothing. Setup → Default apps → **Browser tabs as apps**
turns it off: Chrome then keeps its windows with a tab strip.

An extension loaded by hand for luneo 0.7.1 or older removes itself.

Then:
- Links a page opens in a new tab, and Ctrl+T, join the website app as **tabs**: one place in the
  list, one tab shown, the others as rows under the frame's browser controls (fewer rows when the
  list runs out of room, the rest under "N more"). Ctrl+Tab and Ctrl+W work on tabs.
- Drag a row to reorder it, onto another website app to move it there, or onto the upper or lower
  edge of any entry (or into the app area) to make it an app of its own at that place. Drag a
  website app onto another to merge them. Right-click a row: Open as own app, Close.
- Ctrl+L, Ctrl+T and a click on the address open a small address popup over the frame (Enter
  here, Ctrl+Enter as a new app). Ctrl+N opens a new, empty browser app.
- Bookmarks, history and downloads are in the panel's search. Setup → Default apps: keep Chrome
  running without a window (Keep Chrome warm) and open links from other apps through luneo.
- The extension goes with the luneo package (its policy); `luneo uninstall` deletes its files in your home.

## Command line
```
luneo volume [+|-|+N|-N|N|mute|unmute|toggle]   luneo brightness [+|-|+N|-N|N|max|min]
luneo theme <name>                              luneo set osd.timeout_ms 900
luneo panel [toggle|show|hide] [MODE] [QUERY…]  luneo item "Title" body=… kind=needs urgency=urgent   a notification
luneo panel setup|themes|audio|network|bluetooth|keys   luneo's apps, also the features' (games, music, chats …)
luneo panel clipboard|emoji                     clipboard history, emoji picker (popups)
luneo panel menu                                System menu (power, switches, audio, monitors)
luneo mic [+|-|N|mute|unmute|toggle]            the microphone
luneo dictate [start|ai|stop|cancel|last|undo]  speech to text; ai: a spoken command for the AI
luneo ask [--dry-run] [--new] "mach leiser"
luneo media play-pause|next|prev                media player that started playing last
luneo capture [screenshot|edit|text|ask|color] [select|monitor|window] [SECONDS] [OUTPUT]
luneo edit [FILE|clipboard]                     annotate an image (default: the last screenshot)
luneo record [toggle|stop|pause|select|monitor [OUTPUT]|window]   screen recording
luneo items [clear]                             luneo item rm <id> | item rm source=<s>
luneo run <action> key=value … [--dry-run] [--yes]
luneo undo | journal | actions | introspect | subscribe [prefix …]
luneo mcp                                       MCP server on stdio (for agents)
luneo view FILE|-                               from a coding agent: ask the user in a small window (agents.md)
luneo agent stop                                kill switch: end all agent screen/input access
luneo app list | show N|ADDR [MONITOR] [--beside] | dual [on|off] | ratio R | swap
luneo app place [ADDR] N | monitor [ADDR] MONITOR | note TEXT   the stage: apps, views, notes
luneo launch [--focus REGEX] [--here] -- CMD    launch-or-focus; --here: focused terminal's directory
luneo url URL…                                  open links as browser apps
luneo close-all [--yes]                         close every app
luneo restart-wm [--yes]                        start luneo-wm and luneod anew without logging out (every app closes)
luneo wait [--timeout S] 'PATH OP VALUE'        for scripts: wait until `luneo introspect` says so
luneo kbd [cycle|+|-|N]                         keyboard backlight (leds *kbd_backlight*)
luneo output next|<sink>                        next audio output (OSD)
```

The panel's search also finds every described key bind (`luneo panel keys` lists them
all, with the search prefixes and the capture overlay keys; F1 puts the current view's keys
on top): Enter runs a bind (replayed
through the virtual keyboard). Minimized windows are found as windows and restored on Enter.

Config: `~/.config/luneo/luneo.toml` (reloaded on save; settings and `luneo set` keep comments).

## Features
Setup → Features lists the parts of luneo not everybody needs; Enter turns one on or off at once. What is off has no window,
action, key bind or process. A fresh install starts with that page.

| Feature | |
|---|---|
| Games | Retro games through RetroArch, and Steam's ([games.md](games.md)) |
| Music | Any player, a queue, YouTube search ([b100-music.md](b100-music.md)) |
| Notes | Notes of your apps, terminal directories and everything else, as Markdown files; formatting by button, pictures, tasks with reminders; Super+N ([notes.md](notes.md)) |
| Podcasts | Feeds, downloads, playback ([podcasts.md](podcasts.md)) |
| Chats | WhatsApp ([b116-whatsapp.md](b116-whatsapp.md)) |
| Printers | Printers and their queues |
| Edit | Annotate screenshots |
| AI | Ask and command luneo (below) |
| Dictation | Speak instead of typing ([b061-dictation.md](b061-dictation.md)) |
| Agent sessions, Desktop access | Coding agents: who works, who waits; the MCP server ([agents.md](agents.md)) |
| Recording, Network displays | Screen recording; Moonlight devices as monitors |
| Beam | A TV set as a screen over the network |

## AI
**Super+I** opens the AI's window: ask, or say what to change ("make it quieter", "open the terminal on the left monitor").
What it changes shows as a list with one **Undo**; luneo's own actions that can't be undone ask first, in a popup
(Claude Code's shell and file tools don't, see below). The chips over
the field send something along: a picture of the last app (on after Super+I over an app), the clipboard, the marked text
(Alt+1/2/3). Ctrl+N starts a new conversation, Ctrl+H lists the earlier ones, Ctrl+M picks the model, Ctrl+F finds,
Ctrl+C copies the answer or the marked lines, Esc stops an answer. Setup → AI has the providers; Setup → Features turns the
AI off altogether.

### Providers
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
# own prompt and only the luneo MCP server. It may use the shell and change files without asking
# again: what you typed is the permission. The steps show in the AI's window as they run; Esc stops it.
[ai.providers.claude]
type = "claude-code"
model = "opus"
effort = "low"
# command = "/path/to/claude"         # default: claude from PATH or ~/.local/bin
```

## luneo-wm: monitors, input, look, window rules
luneo-wm (luneo's own compositor) reads its own sections of luneo.toml: `[[output]]` (mode,
position, scale, VRR per monitor), `[input]` (keyboard layout, key repeat, touchpad and pointer),
`[look]` (gaps, rounded corners, dimming, fade) and `[[window_rule]]` (app_id/title regexes →
output, fullscreen, floating, size, `blur = true` behind a see-through window, `terminal = true` for a terminal luneo
doesn't know); Setup → luneo-wm has the pages Look, Window rules and Input for them. An older file's `[hypr]` section is
read by nothing any more (`luneo doctor` names it: remove it); reference: [w8-luneo-wm.md](w8-luneo-wm.md) "Config".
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
fullscreen = "pseudo"     # an app going fullscreen keeps its window's place ("real": covers the screen; games always do)
shadow = 18               # soft shadow under each window, in pixels (0: none); shadow_strength = 0.35
fade_zoom = 0.94          # windows grow from 94 % as they fade in, shrink as they close (1: no zoom)
slide_ms = 0              # windows the layout moves jump there (e.g. 180: they slide)
blur = 3                  # the desktop background blurred behind see-through panel, OSD and toasts (Glass), 0: off

[render]
backend = "auto"          # "gles" (the GPU), "pixman" (the CPU); auto: the GPU unless only a software rasteriser is there (next login)
```

## Key binds
Binds: luneo's defaults are in `assets/binds.toml` (Super+Space opens the panel); change them
in Setup → Keys or under `[[bind]]` in luneo.toml (an entry on the same keys replaces luneo's,
`unbind = true` removes it).

## Themes
There is no wallpaper (B-199): luneod draws one calm luneo surface per output from the theme
colours (background layer, crossfade on a theme switch, no commits otherwise). Empty app
areas show it. `luneo panel themes` (Super+Ctrl+T) opens the Themes app: ↑↓
previews live, Enter applies, Esc reverts. Open windows of luneo's apps follow at once.

Built in: Ember, Lunar, Glass, Daylight (light) and Wopr (a terminal of the eighties: phosphor on black, square boxes,
a chart of the world where no app is, and a screensaver of its own that plays games against itself).
```toml
[background]
fade_ms = 400             # crossfade on a theme switch (0: at once)
```
Own themes live in `~/.config/luneo/themes/<name>/`:
```toml
# ~/.config/luneo/themes/dusk/theme.toml
base = "lunar"            # ember, lunar, glass or wopr
accent = "#ff8800"        # any [theme.overrides] token
```

## Notifications
Notifications: luneod serves `org.freedesktop.Notifications` when no other daemon holds the
name (it waits in the bus queue and takes over once the name is released). Toasts last ~4 s,
critical ones stay, low ones show no toast; everything lands in the frame's notifications. Screenshots and recordings
are kept there too. After an absence with several new ones a digest comes first ("While you were away").
```toml
[notify]
dnd = false               # also: luneo run notify.dnd (undoable)
fullscreen_quiet = true   # no toasts while the focused window is fullscreen
sound = true              # bundled default sounds (Kenney, CC0); apps' own sounds still play
triage = true             # sort into needs you, later and quiet; quiet ones show no toast
digest_after = 5          # new notifications after an absence that make a digest (0: never)

[[notify.rule]]           # first match wins; globs on app name and summary
app = "Spotify"
mute = true               # no toast; also: triage = "need|later|quiet", hide, urgency = "low|normal|critical", sound = false
```
Images: app icons come from the GTK icon theme (`[theme] icon_theme = "…"` overrides it);
notification images (`image-data`, `image-path`, local files only) show as a round avatar when
small or square, else as a preview under the text.
Conformance check: `scripts/notify-matrix.sh` (see the script header for a private test bus).

## Clipboard and emoji
Clipboard: luneod keeps a history of copies through `ext-data-control` (no wl-clipboard):
text, or PNG/JPEG when there is no text, up to 200 entries and 50 MB of images in
`~/.local/state/luneo/clipboard/`. Copies marked sensitive (`x-kde-passwordManagerHint`, as
password managers do) are skipped. `luneo panel clipboard` (Super+Ctrl+V) lists it with a
preview: Enter pastes (clipboard and primary selection, then Shift+Insert through a virtual
keyboard, so terminals paste it too), Ctrl+C only copies, Del deletes an entry.
`[clipboard] history = false` turns it off; `luneo run clipboard.clear --yes` empties it.

**Copy** and **Paste** among the symbols under the frame's clock press the copy or paste key in the window
you were working in (Ctrl+Shift+C/V in terminals, Ctrl+C/V elsewhere; a terminal luneo doesn't know: a window rule with `terminal = true`).
Emoji: `luneo panel emoji` (Super+Ctrl+E) searches English and German CLDR keywords
(`assets/emoji`, built by `scripts/gen-emoji.py`; Unicode License v3) and inserts the emoji the
same way, marked sensitive. Colour emoji render everywhere (Noto Color Emoji).

## System menu and media keys
System menu: `luneo panel menu` (Super+Esc, power key) lists lock, suspend, hibernate (when
logind can), log out, restart and shut down (the last three ask in a popup), the switches
do not disturb, stay awake and nightlight (`[display] nightlight`, a colour matrix in luneo-wm,
`nightlight_k` default 4000), the audio output (available sinks only; streams move along) and
the scale of built-in panels and mirroring (Super+Shift+M: on and off). The
entries are found in the normal search too; agents use the `system.*`, `display.*` and
`audio.output` actions.

Media keys: `luneo media play-pause|next|prev` (XF86AudioPlay/Next/Prev) go over MPRIS to the
player that started playing last; the OSD shows title, artist and cover (local `file://` art),
the frame a music row with buttons.

## Lock screen and idle
Lock screen: `luneo lock` (also the panel and `loginctl lock-session`) starts `luneo-lock`
(ext-session-lock-v1): password via PAM and fingerprint via fprintd at the same time, one
surface per output, CPU fallback without Vulkan. It needs the PAM service file
`/etc/pam.d/luneo`: the package installs it; a build from source installs it once with
```sh
sudo install -m644 pam/luneo /etc/pam.d/luneo   # luneo-lock refuses to lock without it
```
If luneo-lock dies, the session stays locked (luneo-wm lets a new lock client take over) and
luneod starts a new one.
What happens without input (another idle daemon must not run beside it, it would hold
`org.freedesktop.ScreenSaver`):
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
[screensaver]              # "Synapse"; the Wopr theme has its own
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

## Power, games, programs at login
```toml
[power]                       # power-profiles-daemon; "": leave it alone (Setup → Power & lid)
profile_ac = "balanced"
profile_battery = "power-saver"

[games]                       # while a game has the focus; quiet only while it fills a monitor (Setup → Game mode)
mode = true
quiet = true                  # no toasts, no sounds of luneo
power_profile = "performance"
gamemode = false              # also ask Feral's gamemoded (package gamemode)
tearing = true                # a game that asks for tearing gets its frames at once

[[autostart]]                 # once per login (Setup → Autostart)
cmd = "nextcloud --background"

[env]                         # for every program luneo starts (Setup → Environment)
EDITOR = "nvim"
GTK_USE_PORTAL = false        # turns one of luneo's defaults off

[panel]                       # when luneo warns (0: never)
battery_low = 15
battery_critical = 5
psi_cpu_pct = 80              # programs waiting for the CPU, share of 10 s
psi_memory_pct = 10
```
Setup → Privacy deletes what luneo keeps: the search's memory, clipboard history, notifications,
conversations with the AI, ended agent sessions, and Chrome's history. Each asks first.

## System updates
System updates (Setup → System updates): `checkupdates` (packages `pacman-contrib` and `fakeroot`,
the page offers them) looks for updates without root, every 6 h, a minute after a resume, never on the
power-saver profile. A new set of updates puts one quiet entry into the notifications (no
toast). "Update the system" opens a terminal with `pkexec pacman -Syu`: pacman's questions stay
yours, nothing runs with `--noconfirm`. AUR packages are not listed: update them with your AUR
helper.
```toml
[updates]
interval_hours = 6   # 0: only when the page opens
notify = true        # the entry in the notifications
```

## Polkit agent
Polkit agent: luneod registers as the session's authentication agent (`[polkit] enabled = true`,
the default; it fails harmlessly while another polkit agent holds the
session, or while luneod was started by hand from another login session such as ssh or a TTY;
`luneo doctor` names the cause). Each request opens `luneo-lock --polkit`, a centred dialog on
the focused monitor that relays the PAM conversation of polkit's own helper (fingerprint first,
then the password, as `/etc/pam.d/polkit-1` orders them); requests are queued one at a time.

## App theming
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
`[theme] apps = false` turns all of it off.

The browser follows too once you turn it on: Setup → Default apps → **Browser in theme colours**
(`luneo set theme.browser true`). Websites get the accent on check boxes, sliders, focus rings, text
selection and scroll bars, at once in every open tab; a site that styles these itself keeps its look.
Chrome's new tab page takes the theme's background colour through a root helper, so nothing of this
runs unasked (the package ships the helper; from source `sudo scripts/install-browser-helper.sh`,
`--remove` undoes it). luneo's extension may access every website for this; it only adds that style
sheet and reads nothing from the pages.

## Capture, annotation, recording
Capture: `luneo capture` (Print) opens a live selection overlay on every monitor: click a window,
drag a region, Enter takes the monitor under the pointer, 3 or 5 the same after a countdown, Esc
cancels. S / E / T / A / C switch the mode: screenshot (PNG in `XDG_PICTURES_DIR/Screenshots` as
`screenshot-YYYY-MM-DD_HH-MM-SS-<app>.png`, copied to the clipboard, toast with preview and the
actions open / folder / text / ask AI / delete), text (local `tesseract`, `[capture]
ocr_languages = "eng+deu"`, the text goes to the clipboard), ask AI (the AI's window with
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
with `luneo-rec`, a separate process: H.264 via Vulkan Video (VA-API or x264 through ffmpeg on GPUs
without it), Opus audio,
fragmented MP4 (a crash leaves a playable file), variable frame rate up to `[capture] video_fps`
(60), `video_quality` low/medium/high/near-lossless, `video_cursor`. D / M in the overlay toggle
desktop audio and microphone, W the webcam (audio is kept for next time, the webcam is off again). The webcam picture is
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

## Network displays (Moonlight)
An iPad, a TV, a phone or another PC becomes a monitor of this desktop: luneo is a host for the
[Moonlight](https://moonlight-stream.org) app (`luneo-stream`, the GameStream protocol).

- Turn on Network displays in Setup → Features (off by default, it opens ports). Moonlight finds this computer by
  itself when `avahi` runs, otherwise add the address shown there. Pairing asks for the device's PIN in a
  popup; paired devices are listed there too (Forget asks first).
- Moonlight lists **Extend** (a new monitor in the device's resolution and refresh rate, at
  a remembered position), **Mirror** (the monitor you work on) and your
  **games**: installed Steam games with their box art and desktop entries of category Game. A game
  gets a monitor of its own in fullscreen; the stream ends with the game, "Quit app" on the
  device closes it.
- The device's sound plays on the device while it is connected. Keyboard, mouse, touch, pen, the
  on-screen keyboard and gamepads (a virtual Xbox 360 pad per controller, with rumble) work from
  the device. Gamepads need write access to `/dev/uinput` (package `steam-devices`).
- Video is H.264 or HEVC from the GPU (Vulkan Video). The host answers only the local network and
  Tailscale; open TCP 47984, 47989, 48010 and UDP 47998–48000 if a firewall runs. Disconnecting is
  like unplugging a monitor: the apps move to your other monitors.

## NVIDIA
The proprietary NVIDIA driver is untested so far, reports are welcome (an issue with the output
of `luneo doctor` and `journalctl --user -u luneo-wm -b`). It needs kernel modesetting
(`nvidia_drm.modeset=1`, the default since driver 560) and a driver with explicit sync (555 or
newer; older ones flicker). The package installs an application profile
(`/etc/nvidia/nvidia-application-profiles-rc.d/50-luneo-wm.json`) without which the driver keeps
about 1 GiB of video memory for the compositor; `luneo doctor` checks both. luneo-wm uses one GPU:
on a laptop with two, monitors wired to the second GPU stay dark.

## Install details and uninstall
**From source**: `packaging/arch/luneo` builds the latest release tag, `packaging/arch/luneo-git`
the current `main`:

```sh
git clone https://github.com/tangowerk/luneo.git
cd luneo/packaging/arch/luneo       # or luneo-git
makepkg -si                         # build dependencies come from the official repos
```

Update a `-git` build with `git pull` in the clone and `makepkg -si` again. The package ships
the lock screen's PAM file, the root helpers with their polkit actions and luneo's data;
optional features list their packages as optdepends. Before removing the package run
`luneo uninstall` as your user (it undoes luneo's changes in your home), then
`sudo pacman -R luneo` (or `luneo-git`). Don't use `-Rs` unless you want luneo's dependencies
gone too.

Uninstall: `luneo uninstall` (also from a TTY; `--dry-run` shows the plan, `--yes` skips the
question) stops and disables luneod and undoes what luneo changed in your home (theme includes,
GTK, the Claude Code hook, the browser extension's files and host files, the clipboard history).
luneo.toml, backups and your data (`~/.local/state/luneo`: AI conversations, chats, podcasts, notes, paired devices) stay;
`luneo uninstall --delete-data` deletes the data too. Not undone: packages that came along (`seatd`, the font) and, if you set
up printing, the `hosts` line in `/etc/nsswitch.conf` (the old file is `/etc/nsswitch.conf.pre-luneo`).
Later `systemctl --user enable --now luneod` brings luneod back (from a source checkout also `scripts/install-user.sh`).
