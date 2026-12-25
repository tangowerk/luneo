# luneo documentation

Start with the [README](../README.md) and the [user guide](guide.md). The other pages are design
notes written when a part was built: what was decided, how it works and what was measured. Their
prefix names the milestone (`m*`, `w*` for luneo-wm, `r*` for the workspace rework) or the backlog
item (`b*`). Older notes describe the state of their day; the guide describes today's.

## Using luneo

- [luneo user guide](guide.md)
- [Glossary: what things are called](glossary.md)
- [Agents and the MCP server](agents.md)
- [System requirements outside the user's home (2026-12-05)](system-requirements.md)
- [System services formerly from Omarchy (2026-12-05)](system-services.md)

## Compositor (luneo-wm)

- [W1: luneo-wm skeleton (nested)](w1-luneo-wm.md)
- [W5: luneo-wm on DRM/KMS, several outputs, the luneo session](w5-luneo-wm.md)
- [W6: XWayland, lock, idle, nightlight, displays off](w6-luneo-wm.md)
- [W7: capture on luneo-wm, luneo's own portal, screen sharing](w7-luneo-wm.md)
- [W8: configuration and the daily switch to luneo-wm](w8-luneo-wm.md)
- [W10a: native Xwayland (luneo-wm as X window manager)](w10a-xwayland.md)
- [W10c: tearing for fullscreen games](w10c-tearing.md)
- [Workspaces per monitor (2026-12-08)](workspaces-per-monitor.md)
- [R3: window headers (2026-12-16, B-176)](r3-window-header.md) (gone with B-199)
- [R4: the map (2026-12-16, B-177)](r4-map.md) (gone with B-199)
- [B-199 step 1a: the frame (status line, app list)](b199-frame.md)
- [B-199 steps 1b and 1c: the stage (apps instead of workspaces)](b199-stage.md)
- [B-134: wl_shm output as fallback without dmabuf (2026-12-13)](b134-shm-fallback.md)
- [B-141 step 2: luneo-wm on the CPU (Pixman)](b141-pixman.md)

## Rendering

- [M2 rendering spike (2026-12-02)](m2-spike.md)
- [M2b Vulkan prototype (2026-12-02)](m2b-vulkan.md)
- [M3a: renderer crate + OSD (2026-12-02)](m3a-osd.md)
- [M6b: images in the renderer (2026-12-02)](m6b-images.md)
- [luneo design tokens (M1)](design-tokens.md)

## Daemon, panel and system

- [M3b: daemon skeleton (2026-12-02)](m3b-daemon.md)
- [M4: info panel, toasts, marker (2026-12-02)](m4-panel.md)
- [M5a: command palette (2026-12-02)](m5a-palette.md)
- [M11a – the panel (code: panel.rs)](m11a-card.md)
- [M11b – workspaces + windows overview (2026-12-05)](m11b-overview.md)
- [M11c – Network and audio quick settings](m11c-network-audio.md)
- [M11c – Bluetooth](m11c-bluetooth.md)
- [M12b – Setup mode in the panel](m12b-setup.md)
- [M12c – Monitors in setup](m12c-monitors.md)
- [M12d – Key binds in setup](m12d-keys.md)
- [M12e – Rules, workspaces, animations, autostart, env in setup](m12e-lists-animations.md)
- [M12f – Desktop behaviour (from the author's old Hyprland Lua)](m12f-desktop.md)
- [M7a: lock screen and idle chain](m7a-lock.md)
- [M7b: polkit agent and the way back to Omarchy](m7b-polkit.md)
- [M8a – background, theme model, pickers](m8a-background.md)
- [M8b – clipboard history, emoji, media keys](m8b-clipboard-media.md)
- [M8d – App theming](m8d-apptheme.md)
- [M15 – Screensaver and idle settings (B-059)](m15-idle.md)
- [B-096 – gauges in the panel's status line (2026-12-05)](b096-gauges.md)
- [B-098 – hot corners (2026-12-05)](b098-corners.md)
- [B-099 – focus effects (2026-12-05)](b099-focus.md)
- [B-100 – Music](b100-music.md)
- [Window pill (B-114, 2026-12-08)](b114-window-pill.md)
- [Notification triage and digest (B-060, 2026-12-08)](b060-notify-triage.md)
- [File chooser (B-173, 2026-12-16)](file-chooser.md)
- [B-116 WhatsApp – spike (2026-12-11)](b116-whatsapp.md)

## AI and agents

- [M5b: AI natural-language input (2026-12-02)](m5b-ai.md)
- [M5c: Claude via subscription and the MCP server (2026-12-02)](m5c-claude.md)
- [M8f – Agent control](m8f-agent-control.md)
- [M9 – MCP polish, agent test tools, virtual test monitor](m9-agent-tools.md)
- [M11d – agent awareness (2026-12-05)](m11d-agents.md)
- [M13 – agents and MCP](m13-agents.md)
- [The palette AI's eyes and hands (B-040, B-041, B-073; 2026-12-08)](b040-palette-hands.md)
- [B-120: AI providers in Setup](b120-ai-providers.md)
- [Dictation (B-061, M16)](b061-dictation.md)

## Capture and recording

- [M8e – Capture core](m8e-capture.md)
- [M8g – Screen recording and agent video](m8g-video.md)
- [M8i – Annotation editor and webcam in recordings](m8i-annotate-webcam.md)

## Project

- [Releasing (2026-12-08)](releasing.md)
- [Related projects](related.md)
- [Scope analysis (2026-12-02)](analysis.md)
- [luneo Review 2026-12-11](review-2026-12-11.md)
- [Retest: fresh install as a new user on CachyOS (B-132 close-out)](test-2026-12-13-fresh-install-retest.md)

## History (Hyprland era and the island layout, superseded)

- [M10: cutover gaps](m10-cutover-gaps.md)
- [M12a – Hyprland config from luneo.toml](m12a-hypr.md)
- [Omarchy shell (quickshell) inventory](shell-inventory.md)
- [W2: islands, camera, flights, map in luneo-wm](w2-luneo-wm.md)
- [W3: world surfaces and the island canvas in luneo-wm](w3-luneo-wm.md)
- [W4: floating, fullscreen, grid windows in luneo-wm](w4-luneo-wm.md)
- [W8 probe: first luneo session on real hardware](w8-probe.md)
- [W9 inventory: what Hyprland code goes, what stays](w9-inventory.md)
- [B-127: islands spike (2026-12-12)](b127-islands-spike.md)

Release notes: [release-notes/](release-notes/).
