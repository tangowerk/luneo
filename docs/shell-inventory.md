# Omarchy shell (quickshell) inventory

State on 2026-12-02 (Omarchy 4.5, the author's machine). quickshell runs as
`quickshell -n -p /usr/share/omarchy/shell`, launched and respawned by `omarchy-launch-shell`
(default `autostart.lua`). Every Omarchy script reaches it through `omarchy-shell` (socket or
`qs ipc`): without a shell it exits 1, or 0 silently with `-q`.

## What it does today

| Feature | Plugin | Trigger | Without quickshell | luneo plan |
|---|---|---|---|---|
| Wallpaper | `omarchy.background` (layer `omarchy-background`, reads `~/.local/state/omarchy/current/background`, transitions) | always on | no wallpaper at all (no swaybg/hyprpaper fallback); `omarchy-theme-bg-set`/`omarchy-theme-set` fail silently (`\|\| true`) | M8: own background layer + transitions |
| Image picker | `omarchy.image-picker` | `omarchy-menu-images` from theme, wallpaper and plymouth switchers | pickers exit 1 | M8: palette mode with image previews |
| Theme apply | `shell applyTheme`, `background themeTransition` | `omarchy-theme-set` | theme colours of shell gone, wallpaper not switched | M8: luneo reacts to theme switch |
| Menu | `omarchy.menu` (root, system, capture, toggle, hardware, theme, background, share, reminder) | SUPER+ESC, XF86PowerOff, SUPER+CTRL+C/O/H/S/T/W/R, SUPER+CTRL+SPACE, ALT+PRINT | every `omarchy-menu` call exits 1 | M8: menu entries as palette actions |
| Media keys | `services/` media IPC (`{ipc=media.*}`) | XF86AudioPlay/Pause/Next/Prev | media keys dead | M8: MPRIS in luneod |
| Clipboard | `omarchy.clipboard` + shell-spawned `wl-paste --watch capture.sh` (text, image/png) | SUPER+CTRL+V | history capture and picker gone | M8: own watcher + palette mode |
| Emojis | `omarchy.emojis` | SUPER+CTRL+E | picker gone | M8: palette mode |
| Polkit agent | `omarchy.polkit` | always on | GUI auth prompts fail (no other agent) | M7b: `luneo-polkit` |
| Lock | `omarchy.lock` (still enabled) | `omarchy-system-lock` (menu, `omarchy-system-sleep-lock`, `omarchy-restart-shell`) | no lock via Omarchy paths | M7b: redirect script → `luneo lock`, plugin off |
| Idle | `services/` idle (0 = off) | — | nothing (luneod runs idle since M7a) | done |
| Notifications | `omarchy.notifications` (disabled) | — | nothing (luneod since M6a) | done |
| OSD | `kc.osd` (`omarchy.osd` disabled) | volume/brightness keys, `omarchy-osd -q` | silent | done (luneod OSD) |
| Control panel / bar | `kc.control` (bar replacement: tap = panel, hold = peek) | SUPER+SPACE, SUPER+SHIFT+SPACE (Hyprland globals) | binds do nothing | luneo info panel + palette cover it |
| Panel widgets | kc.workspaces, kc.sysload, kc.clock (calendar), omarchy.elsewhen, omarchy.weather, omarchy.system-update, omarchy.indicators, omarchy.keyboard-layout, omarchy.bluetooth/network/audio/monitor/power | clicks; SUPER+CTRL+A/B/D/N/P, SUPER+CTRL+ALT+D/E | gone; `-q indicators/battery/nightlight refresh` no-ops | partly in the info panel; rest later (quick settings) |
| Tray | `kc.tray` (StatusNotifier host) | panel | no tray | later |
| VPN | `kc.vpn` (Tailscale shield + notify) | panel | gone | built-in need covers VPN state |
| Agents | `omarchy.agents` (AI usage/limits) | panel | gone | later / dropped |
| Stream Deck | `duckydeck.widget` + `duckydeck.editor` | panel, IPC | gone | later |
| Dictation panel | `superwhisper.panel` | panel | gone (dictation itself unaffected) | later |
| Effects | `kc.glitch` (shader on workspace switch) | always on | gone | later (effects module idea) |
| Window info | `kc.wininfo` (process/dir of focused window) | always on | gone | later (window identity) |
| Dock | `omarchy.dock` (floating workspaces, pinned apps) | SUPER+ALT+SPACE unbound by the author | gone | dropped |
| Reminders | `omarchy.reminders` (setup flow) | SUPER+CTRL+R, SUPER+CTRL+ALT+R | setup gone; set reminders still fire via notifications | later |
| `kc.barline`, dev-gallery | not loaded | — | — | — |

Still fine without quickshell: notifications, volume/brightness changes, screenshots/recording
(except ALT+PRINT's menu fallback), lock/idle through luneo.

Key files: `/usr/share/omarchy/default/hypr/bindings/{utilities,media,clipboard}.lua`,
`/usr/share/omarchy/default/hypr/helpers.lua` (`{menu=…}`, `{panel=…}`, `{ipc=…}` binds),
`/usr/share/omarchy/bin/{omarchy-shell,omarchy-launch-shell,omarchy-system-lock,omarchy-theme-set,omarchy-theme-bg-set,omarchy-menu,omarchy-menu-images}`.
