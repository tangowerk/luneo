# luneo

**A complete Wayland desktop for Arch Linux, written in Rust**: its own compositor, one small
daemon for everything around it, and AI agents that can see and use the desktop, always visibly
and with a kill switch.

![The panel (Super+Space): search, clock, switches, status chips, gauges, notifications and agents](docs/screenshots/panel.png)

## Highlights

- **Own compositor, luneo-wm.** Every app has a fixed place in one list; each monitor shows one
  app, or two side by side; window rules; VRR, tearing and Xwayland tuned for Steam and
  Proton games.
- **One panel for everything** (Super+Space): apps, windows, actions, settings, key binds,
  clipboard history, emoji, calculator and web search, plus notifications, quick settings
  (audio, network, Bluetooth) and media in one place.
- **AI agents on the desktop.** luneo accompanies your coding-agent sessions: who works, who
  waits (in the panel, as dots in the frame, in an Agents window), one key to jump in. `luneo mcp` lets any MCP agent see the screen, read app contents
  through accessibility and use mouse and keyboard, after one grant you can revoke at any time.
- **Network displays.** An iPad, a TV or a phone becomes a real extra monitor through the
  [Moonlight](https://moonlight-stream.org) app, with sound, touch and gamepads. It can also
  stream a single Steam game.
- **Capture built in.** Screenshots, OCR, an annotation editor, and screen recording with the
  GPU's video encoder and a webcam picture.
- **Everything else a desktop needs**: lock screen with fingerprint, polkit agent, idle chain,
  notification server, its own file dialog for every app, themes that reach GTK, terminals and
  Neovim, system updates.
- **Optional features**, each switched on and off in Setup → Features: Games (RetroArch), Music, Podcasts, Chats (WhatsApp),
  Printers, an AI you can ask and command, dictation, a TV set as a screen.
- **Light and undoable.** The whole layer stays well below 50 MB of memory and does no work
  while idle. Super+Ctrl+Z takes back what luneo changed; what can't be taken back (closing apps, deleting,
  logging out) asks first.

| Themes | Setup |
|---|---|
| ![Theme picker](docs/screenshots/themes.png) | ![Setup → Panel](docs/screenshots/setup.png) |

**Status: early (0.8).** luneo runs daily on one AMD laptop with external monitors; other
hardware is untested (NVIDIA: [see the guide](docs/guide.md#nvidia)). Please report what breaks
in an issue, with the output of `luneo doctor`.

## Install

Requirements: Arch Linux (or a distribution based on it), a login manager that lists Wayland
sessions, and a Vulkan driver (the package pulls one in: vulkan-radeon, vulkan-intel, nvidia-utils …).

```sh
v=$(curl -fsSL https://api.github.com/repos/tangowerk/luneo/releases/latest | sed -n 's/.*"tag_name": *"v\([^"]*\)".*/\1/p')
curl -fLO "https://github.com/tangowerk/luneo/releases/download/v$v/luneo-$v-1-x86_64.pkg.tar.zst"
curl -fLO "https://github.com/tangowerk/luneo/releases/download/v$v/sha256sums.txt"
sha256sum -c --ignore-missing sha256sums.txt && sudo pacman -U "luneo-$v-1-x86_64.pkg.tar.zst"
luneo doctor        # what is still missing
```

Log out and pick the **luneo** session. If something goes wrong, **Ctrl+Alt+Return** opens a
terminal (the first one installed, or `$LUNEO_WM_TERMINAL`) and **Super+Shift+Escape** ends the
session. When luneod doesn't come up, that terminal opens by itself after 20 seconds with
`luneo doctor`'s report. To build the package from source, use
`packaging/arch/luneo` (latest release) or `packaging/arch/luneo-git` (`main`) with `makepkg -si`.
Before removing it, run `luneo uninstall`.

## First steps

| Keys | What happens |
|---|---|
| Super+Space | Panel: type to search, Enter runs, → shows actions |
| Super+I | The AI: ask, or say what to change |
| F1 (in the panel) | The keys of the current view, then every bind |
| Super (alone) | Panel, beside the app list |
| Super+1…9 / Super+Shift+1…9 | The app in place n / beside the focused app (dual view) |
| Super+D / Super+Tab | Dual view on/off / the app used before |
| Super+W | Close the focused app |
| Print / Alt+Print | Screenshot / screen recording |
| Super+Ctrl+Z | Undo luneo's last change |
| Super+Ctrl+Esc | Stop every agent at once |

Type "setup" in the panel for every setting, including the AI provider. Everything is stored in
`~/.config/luneo/luneo.toml`.

## Documentation

| | |
|---|---|
| [User guide](docs/guide.md) | Daily use, command line, configuration, capture, lock and idle, network displays |
| [Agents and MCP](docs/agents.md) | What agents can do and how access is granted and revoked |
| [System requirements](docs/system-requirements.md) | Everything luneo needs outside your home directory, and why |
| [Release notes](docs/release-notes/) | Changes per version |
| [Docs index](docs/README.md) | Design notes and measurements per milestone |

## Architecture

| Crate | Binary | Role |
|---|---|---|
| `crates/wm` | `luneo-wm` | The compositor (Smithay; DRM/KMS, nested for tests) |
| `crates/luneod` | `luneod` | The daemon: panel, notifications, idle, capture, agents, Setup |
| `crates/luneo` | `luneo` | Command line and MCP server (`luneo mcp`) |
| `crates/render` | | Vulkan renderer: SDF shapes, glyph atlas, GPU text; all `unsafe` Vulkan code |
| `crates/lock` | `luneo-lock` | Lock screen and polkit dialog (the password never enters luneod) |
| `crates/rec` | `luneo-rec` | Screen recorder and video encoder (Vulkan Video, Opus, MP4) |
| `apps/stream/host` | `luneo-stream` | Moonlight host for network displays |
| `apps/chats/window` | `luneo-chats` | The Chats window (WhatsApp) |
| `apps/*` | | Features, switched on and off in Setup → Features ([docs/apps.md](docs/apps.md)) |
| `apps/beam` | `beam-update` | A TV set as a screen over the network: protocol, updates and the bare metal receiver for a Raspberry Pi 4 ([README](apps/beam/README.md)) |
| `apps/edit` | `luneo-edit` | Screenshot annotation editor |
| `apps/games` | `luneo-games` | The Games window: retro games on the TV set (RetroArch), each in the mode of its console |
| `apps/ai/window` | `luneo-ai` | The AI window: the conversation, earlier ones, the model that answers |
| `apps/ai/service` | `luneo-mind` | Talks to the AI providers (OpenAI-type APIs, Anthropic, Claude Code), keeps the conversations |
| `apps/agents/window` | `luneo-agents` | The Agents window: the coding agents' sessions, a jump to each, new ones; what an agent shows the user (`--view`) |
| `apps/agents/service` | `luneo-lookout` | Reads what the coding agents' sessions do (Claude Code, opencode, agy, Codex, Pi) |
| `apps/music/window` | `luneo-music` | The Music window: what plays (any player), queue, YouTube search, visualizer |
| `apps/music/service` | `luneo-tunes` | Music service: YouTube search and playback with yt-dlp and mpv; runs only while needed |
| `apps/notes/window` | `luneo-notes` | The Notes window and the quick note (Super+N) |
| `apps/notes/service` | `luneo-remind` | Reminders for tasks in the notes |
| `apps/notes/store` | | The notes folder: Markdown files, trash, search |
| `apps/podcasts/window` | `luneo-podcasts` | The Podcasts window |
| `apps/podcasts/service` | `luneo-pod` | Podcast service: feeds, downloads, playback with mpv; runs only while needed |
| `crates/kit` | | App kit: window, input, clipboard, drags, images and text fields of luneo's own apps |
| `apps/chats/service` | `luneo-wa` | The WhatsApp link behind it; off until the user turns Chats on |
| `crates/wmconf`, `crates/proto` | | Shared config sections and IPC types |

Helpers with their own crash domain run as separate processes. luneod talks to luneo-wm over a
private Wayland protocol (`protocols/luneo-wm-v1.xml`) and to clients over JSON lines on a Unix
socket.

## Development

`scripts/work.sh new NAME` opens a feature's own checkout with its own test desktop, `scripts/work.sh land`
brings it into main: rebase, build, all tests, install. Several run side by side.

Needs Rust (2024 edition), `shaderc`, `clang`, `opus` and the PipeWire, libudev, libdbus and
libxkbcommon headers.

```sh
cargo build --release --workspace
cargo test --release -p luneod
scripts/install-user.sh          # to ~/.local/bin with a user unit; --help for options
scripts/wm-guest.sh start        # luneo-wm nested in a window, for tests
```

## License

GPL-3.0-only, see [LICENSE](LICENSE).

The Wopr theme's font is [VT323](https://fonts.google.com/specimen/VT323) by Peter Hull (SIL Open Font License 1.1,
`crates/render/fonts/VT323-OFL.txt`); its coastlines come from [Natural Earth](https://www.naturalearthdata.com) (public domain).
