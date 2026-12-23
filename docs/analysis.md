# Scope analysis (2026-12-02)

> History: researched while luneo ran on Hyprland. Since W9 (2026-12) luneo is its own Wayland
> session (luneo-wm); the Hyprland-specific points below no longer apply to luneo.

Input: Omarchy 4.5.0 as installed on the X13 (Hyprland 0.56 with Lua config, Quickshell-based
`omarchy-shell`), the author's customizations in `~/projects/x13-customizations` (10 shell plugins,
system tweaks, SPEC/PROGRESS history incl. rejected ideas).

## 1. Baseline numbers

| Process | PSS (measured 2026-12-02) |
|---|---|
| `quickshell` (Omarchy shell incl. kc plugins) | ~331 MB |
| `Hyprland` | ~44 MB |
| `hypridle` | ~1 MB |

From x13-customizations: every Quickshell `PanelWindow` costs ~6–8 MB (own Qt window, scene graph,
render thread); idle shell ~15 wakeups/s, 0.27 % of a core; active 70–110 wakeups/s.
Any commit on an idle internal panel (eDP-1) makes DP-2 clients drop 1–2 vblanks (PSR exit, verify):
**every repaint has a cost beyond CPU**.

Target to beat: the whole desktop layer (bar, OSD, notifications, launcher, panels, lock) well below
50 MB total, near-zero wakeups when idle, zero commits when nothing changes.

## 2. The author's customizations, classified

### Shell / UI (→ framework candidates)
| Customization | What it teaches | Verdict |
|---|---|---|
| `kc.sysload` (CPU/GPU/RAM/temp/battery meters, /proc+sysfs only, pause when idle, warn colour, glitch on change, auto-hide when narrow) | Sensors without subprocesses, idle-aware sampling, graceful degradation on small screens | **Core** (system status) |
| `kc.clock` (seconds only while active, decrypt on minute change, lazy calendar) | Idle-aware update frequency; lazy loading of panels | **Core principle** |
| `kc.workspaces` (plain numbers, shown one bold/bigger) | Workspace indicator should be typographic, quiet | **Core** |
| `kc.spacer` (bar evenly distributed) | Bar needs a real flex layout; Omarchy can't | **Core** (layout engine) |
| `kc.tray` (right side collapsed behind logo, hover drawer, clock fades when overlapped) | Status on demand, not permanently; less is shown by default | **Core UX idea** |
| `kc.sep`, `kc.barline` | Small style tokens (separators, hairlines) | Style system |
| `kc.wininfo` (pill per window: process / foreground process + cwd, focus via frame colour, hides near pointer) | Windows need *identity* (what/which project), not only a title | **Core** (window management) |
| `kc.glitch` (fullscreen shader transitions on workspace switch, CPU alarm) | Effects must be event-triggered, short, optional, themeable | Optional effects module |
| `kc.vpn` (state file + inotify, notification on change) | Event-driven indicators, no polling | Pattern for all indicators |
| Screensaver branding (R2C2) | Personal branding hook | Theme asset |
| Idle: screensaver 15 / lock 20 / suspend (hypridle) | Idle chain must be one configurable thing incl. suspend (Omarchy shell can't suspend) | **Core** (idle/lock) |
| `kc-grid4` Lua layout (reverted) | Hyprland Lua layouts are viable; the author prefers predictable defaults | WM: layouts optional, default stays simple |
| `kc.hub`, `kc.wallzoom`, neon cyan, scanlines, vhs/mosh, separators… (rejected) | the author rejects visual noise and continuous effects; accepts short meaningful ones | Design rules |

### Machine/network specific (→ out of framework scope, stays in x13-customizations)
Fingerprint PAM, charge limit udev rule, NAS/USB fstab automounts, static IP, wired/Wi-Fi switch,
Tailscale dispatcher, opencode→Spark config, foot font, Rust via pacman.
Possible generic *settings* derived from them: battery charge limit (laptops), fingerprint enrol,
VPN status indicator.

### Pain points from Omarchy internals (→ requirements)
- Panels exist only while their bar widget exists; no standalone panel API.
- No unlock event, no resize event, restricted third-party plugin API, plugins hack the QML tree.
- One global font size (`body`) for bar, menus, panels.
- Hot-reload unreliable, `console.log` lost, plugin rescans needed.
- Memory per window/overlay is high.

⇒ The framework needs: one design-token system with separate scales, panels decoupled from the bar,
a public event bus (incl. lock/unlock, idle, window geometry), a stable plugin/extension API,
proper logging, cheap surfaces.

## 3. Omarchy standard features, classified

| Area | Omarchy feature | Proposal |
|---|---|---|
| Bar | bar + widgets (workspaces, clock, weather, world clock, update, tray, indicators, audio, BT, network, power, monitor, tailscale, agents, media, battery) | **Core**, rethought (see §4) |
| Panels | audio, bluetooth, network/Wi-Fi (+QR), power profiles, monitor, calendar, weather, world clock, speedtest | **Core**: one quick-settings surface instead of many panels |
| OSD | volume, brightness, mic, kbd backlight | **Core** |
| Notifications | service, toasts, DND, history | **Core** |
| Launcher / menu | app library + deep Omarchy menu tree (Apps, Learn, Trigger, Style, Setup, Install, Remove, Update, System) | **Core**, replaced by a search-first command palette |
| Window mgmt | tiling/scrolling/floating per workspace, gaps/opacity/corners toggles, minimize-to-dock, pop, single-window aspect, fullscreen desktop, monitor focus | **Core** (Hyprland does the work; framework adds overview, identity, layouts, rules UI) |
| Lock / idle / polkit | lock screen (fingerprint), screensaver, idle, nightlight, polkit agent | **Core** (lock + polkit are security-critical: v1 may keep existing tools, verify) |
| Capture | screenshot (omasnap), screen recording (+webcam), OCR, QR, colour picker | **v2 component** (screen recorder named by the author) |
| Utilities | clipboard history, emoji picker, reminders | v2 (palette providers) |
| Theming | themes, wallpapers, fonts, theme-set for ~20 apps | Framework theme tokens: **core**; pushing themes into 20 third-party apps: later/optional |
| AI | agents usage panel, dictation (superwhisper/voxtype), install AI apps | Rethink (§5) |
| Distro | package install/remove menus, webapps, dev envs, updates, migrations, snapshots, hardware quirks, plymouth/limine/sddm | **Out of scope** (distro job, not desktop layer) |
| Dock | minimize to dock | Drop or replace with overview (decide) |

## 4. UX rethink – candidate principles

1. **Calm by default:** show what deviates from normal (high load, low battery, recording, VPN,
   agent waiting), not a permanent wall of icons. The author's collapsed tray is the first step.
2. **One entry point:** a command palette (`Super+Space`) for apps, windows, settings, actions,
   files, calculations and AI. No deep menu trees; context-sensitive top results.
3. **Settings are actions:** every setting is searchable from the palette and has a live preview;
   the settings app is just a structured view of the same registry; config file and GUI are two-way.
4. **Windows have identity:** process, project/cwd, agent state shown on demand (kc.wininfo idea),
   used by the overview, switcher and workspace naming.
5. **Feedback where the attention is:** OSD/toasts near focus/cursor or at a fixed calm spot,
   short, no stacking.
6. **Motion with meaning only:** event-triggered, ≤ 250 ms, off switch, never idle animation.
7. **One style:** tokens (colour, type scale per surface, spacing, radius, motion) shared by every
   component; theming = swapping tokens.

## 5. AI – candidate integration points

| Idea | Value | Risk / cost |
|---|---|---|
| Desktop as MCP server (windows, workspaces, notifications, screenshots, settings as typed tools) | Claude Code/opencode can see and drive the desktop safely; fits the author's daily use | Security model needed (permissions per tool) |
| Natural language in the palette → mapped to typed actions with preview/confirm | "put all browsers on 2", "dim at 22:00" without knowing settings | Needs LLM endpoint; latency |
| Agent awareness: detect running agent sessions (Claude etc.) and surface "waiting for input / done" | Directly useful for the author (many Claude sessions) | Detection heuristics per agent |
| Screen context: region → ask / OCR / translate / explain error | Fast help on what's visible | Privacy; vision model needed |
| Notification triage / digest while in focus mode | Fewer interruptions | Needs local model to be acceptable |
| Settings help: "why is my battery draining?" with live system data | Diagnosis | Hallucination; must show sources |
| Dictation (existing superwhisper/voxtype) | Integrate as palette input, not rebuild | — |

Ground rules proposed: AI strictly optional (zero cost/zero processes when off), provider-agnostic
(OpenAI-compatible endpoint: Spark, Ollama, cloud), local-first default, every AI action shown as a
concrete action before it runs, no permanent screen recording ("recall").

## 6. Name

`hyprfocus` is taken (VortexCoyote/hyprfocus, a known Hyprland focus-animation plugin). The `hypr`
prefix also reads as an official hyprwm project. Decided 2026-12-02: **luneo** (free on crates.io,
AUR, Arch repos; no GitHub project of note; only unrelated small mobile apps).
