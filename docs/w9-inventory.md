# W9 inventory: what Hyprland code goes, what stays

C-16 (2026-12-14), against main 8ec0edd. Decision (SPEC): after the W8 switch the Hyprland path is
frozen after 0.1.3; W9 removes all Hyprland code. This file is the map for that removal: module by
module, what replaces each part on luneo-wm, what users must have migrated first, the risk, and a
cut order in small commits that are each green on their own. No code was changed for it.

Line numbers are from 8ec0edd and drift; search by function name. "≈" counts are estimates of the
Hyprland-only lines inside a shared file. Parity rows link to `briefs/w8-parity.md` (master's
checkout) as **P1** (section 1, must-have), **P2** (section 2) and **P3** (section 3); rows that are
not in the matrix are marked **new**.

## 0. Summary

- Size: ~1 200 `hypr` mentions in Rust; ~10 300 lines in files that go completely
  (hypr.rs 534, hyprconf.rs 1 078 minus what moves, wsmap.rs 728, islemap.rs 1 993, setup_lists.rs
  1 003, setup_anim.rs 575, capture/testmon.rs 513 after a replacement, assets/hypr Lua 489,
  guest.sh 233, guest-isles.sh 82 …) plus ≈2 500 lines of `else`/fallback branches in ~45 shared
  files.
- **Three seams must be cut free before anything is deleted** (W9-0 below), or luneo-wm breaks:
  1. **luneo-wm's key binds come from Hyprland config.** `wmc/binds.rs` (lines 176, 206, 225)
     calls `hyprconf::bind_lists`, which merges `[[hypr.bind]]` from `assets/hypr/defaults.toml`
     with the user's `[[hypr.bind]]`. Setup → Keys, the lookup, the cheatsheet and
     `config::set_binds` all read and write `[[hypr.bind]]`. Deleting hyprconf or the
     `[hypr]` table leaves luneo-wm with no binds at all.
  2. **luneo-wm's window type is `hypr::Client`** (plus `hypr::WsRef`, `hypr::Monitor`):
     `wmc::clients`, `wmlayout`, `isleworld`, `islelinks`, `islecanvas`, `system::wm_monitors`,
     capture/control, a11y … build and pass it on both compositors.
  3. **`Config` has `deny_unknown_fields`.** Removing the `hypr` field or any dead `[desktop]` /
     `[focus]` key from the structs makes luneod reject every existing luneo.toml that still has
     one ("config invalid, using defaults"): the user loses *all* settings, not only the dead
     ones. Dead keys must stay accepted (ignored, reported) for at least one release.
- **Test bed:** `scripts/wm-guest.sh` hosts luneo-wm on a headless output **of the author's Hyprland**
  (`hyprctl output create headless`, `hl.window_rule`, `hl.dsp.exec_cmd`), and the MCP test monitor
  (`capture/testmon.rs`) is Hyprland-only. Once the author lives on luneo-wm, neither works. luneo-wm needs
  a host-side replacement (section 5) before the Hyprland guest scripts go.
- Real parity gaps that still exist today (section 4) are mostly small; the ones that need a
  decision before the cut: autostart/env (`[[hypr.exec]]`, `[hypr.env]` do nothing on luneo-wm),
  the island map/flight *actions* (`island.map`, `island.go` return UNAVAILABLE), focus effects,
  test monitor, keys to an unfocused window, mirroring.

## 1. Module inventory

Columns: **lines** = wc -l of the file (Hyprland-only part in brackets); **on luneo-wm** = what
replaces it; **users first** = what must be migrated before the cut; **risk**.

### 1.1 Hyprland connection and generated config (luneod)

| Module | Lines | What is Hyprland-specific | On luneo-wm | Users first | Risk |
|---|---|---|---|---|---|
| `hypr.rs` | 534 (all) | socket2 event bus, `j/monitors`/`j/workspaces`/`j/activewindow` requery, `Hypr::request/dispatch/dispatch_bg/clients`, `lua_str`, structs `Model`, `Monitor`, `Workspace`, `Window`, `Client`, `WsRef`, `SpecialRef` | `wmc.rs` (luneo_wm_v1 events, `core.wm`) | – | **High until** `Client`/`WsRef`/`Monitor` move out (seam 2). Users of `Client` (≈30 sites): wmc.rs 370–399, isleworld.rs 151–177, capture/wmlayout.rs 10/48/93, capture/control.rs 1043/1104/1285/1308/2707, capture/launch.rs 20/636/752, capture/mod.rs 277, a11y/mod.rs 159, winpill.rs 25, minimize.rs 63, overview.rs 269, islecanvas.rs 225–815, islemap.rs 479, islelinks.rs 17, actions.rs 2725. `Monitor`: system.rs 14/208 (built on luneo-wm too), corners.rs 57, setup_desktop.rs 334, winpill.rs 606, overview.rs 269/294, islecanvas.rs 716/815, desktop.rs 73, wsmap.rs 30 |
| `hyprconf.rs` | 1 078 (≈900) | Lua rendering, loader `~/.config/hypr/hyprland.lua` + `luneo.lua`, `sync`, `verify`, `machine_import`, `blur_overrides`, `reload_shaders`, `record`/`RECORD_SUBMAP` (Setup Keys record mode), `bind_dispatch`/`dsp_lua`/`bind_lua`, grid/isle/ws Lua, `preview`, `State` | luneo-wm reads `[[output]]`, `[input]`, `[look]`, `[[window_rule]]` itself (crates/wmconf) | binds (seam 1) | **High**: shared pieces live here — `bind_lists`, `merged`, `defaults`, `list`, `norm_keys`, `luneo_bin`, `stamp`, `Motion`/`MOTION_*`, `blur_on`, `LOADER_MARKER` (restore.rs). Callers: wmc/binds.rs, config.rs 1578/1582, setup_keys, setup_lists, setup, setup_keyboard, islands, monitors 757, agents 1297/1351, apptheme 597, setup_system 76, wmmigrate 293/424/669, card |
| `assets/hypr/defaults.toml` | 1 279 | `[hypr.*]` defaults; **also luneo's default bind set** (`[[hypr.bind]]`, ~90 binds) and `[[hypr.exec]]` | binds: still needed (seam 1); `[hypr.input]` defaults: wmmigrate needs `touchpad.scroll_factor = 0.4`; launch.rs 204 test reads the `terminal-tag` rule | – | Medium: split binds out first |
| `assets/hypr/{isle,grid,workspaces}.lua`, `assets/templates/hyprland.lua` | 299+159+31+8 | Hyprland layouts (B-131 islands, grid) and the loader template | crates/wm isles.rs (comments cite isle.lua/grid.lua; tests `grid_shapes_as_grid_lua`) | – | Low; reword the wm comments/test name |
| `protocols/…/hyprland-ctm-control-v1.xml` (crates/luneod/protocols) | – | protocol name only | **stays**: luneo-wm serves it (crates/wm/src/ctm.rs), luneod's nightlight uses it | – | None (renaming is optional, not W9) |

### 1.2 Daemon core

| Module | Lines (Hypr) | Hyprland-specific | On luneo-wm | Risk |
|---|---|---|---|---|
| `main.rs` | 22 (≈10) | `HYPRLAND_INSTANCE_SIGNATURE` gate | `LUNEO_WM` check only | Low; first commit of the cut |
| `lib.rs` | 124 (3) | `pub mod hypr`, `pub mod hyprconf` | – | – |
| `daemon.rs` | 484 (≈20) | `core.hypr` field 34, `hyprconf::State` 58, `apply_config` 155–166 (`[desktop] workspaces` → reload/wsmap), `hyprconf::sync` 181/422, introspect `hyprland`/`hyprconf` 341/356, `hypr::start` 415 | `wmc::start`, `wmconf` | Low. **Keep** `wmmigrate::run` (392) |
| `app.rs` | 2 081 (≈10) | `user_output_names` 538–551 filters by Hyprland monitors; `wmc::on` guards 1854–1871 become unconditional | – | Low; `bind_ctm` 797 stays |
| `wmc.rs` | 744 (≈6) | fallbacks in `any_clients` 399–404, `focused_address` 411, `active_output` 474 | itself | Low; `clients()` returns `hypr::Client` (seam 2) |
| `wmc/binds.rs` | 517 (0) | none at runtime; reads binds through hyprconf (seam 1); `dsp` names are Hyprland dispatcher names (`dsp_cmd`, `unmapped_dsp`) | itself | **High** (seam 1) |
| `config.rs` | 2 168 (≈200) | `hypr: toml::Table` 61; `STARTS_PROGRAMS` "hypr" 77; `MONITOR_RULE_FIELDS` 89–93; `set_list` 1493–1558 (`[[hypr.<list>]]`); `set_binds` 1560–1625 (writes `[[hypr.bind]]`, **shared**); `[desktop] workspace_mode/monitor_workspaces/workspaces` 150–159, `WsAssign` 463; tests 1808–2097 | – | **High** (seam 3) |
| `lookup.rs` / `keymap.rs` | 429 / 164 (0) | lookup parses Hyprland's `j/binds` JSON shape (fed by `wmc::binds_json` on luneo-wm); keymap uses Hyprland key spelling, also luneo-wm's | stay; lookup's shape can be simplified later | Low |

### 1.3 Windows, desktop, panel

| Module | Lines (Hypr) | Hyprland-specific | On luneo-wm | Gap |
|---|---|---|---|---|
| `actions.rs` | 4 259 (≈290) | `else` branches of `workspace_focus` 2621, `window_close` 2648, `window_close_all` 2724, `window_focus` 2792, `window_move` 2828, `window_swap` 2854, `window_set` 2951–3043, `keyboard_layout` 2405 (`hypr.input`); whole actions `hypr.preview` (431, 3484), `hypr.entries` (767, 2180–2217), `monitor.rules` (760, 2111–2139), `write_hypr` 2166 | wm branches exist; `wm.outputs` replaces `monitor.rules`; `keys.bind` (788, 2311) stays but writes the new bind section | `island.go` undo: inverse from `hypr.active_workspace()` → None on luneo-wm (**new**); `app.launch workspace=` ignored on luneo-wm 3212 (**new**); `island.map`/`island.go` → UNAVAILABLE (see islemap) |
| `desktop.rs` | 508 (≈280) | `lid` 31–66, `monitor_rule` 68–107, `enable`, `reloaded`, `layout_changed`, `window_moved` (hypr.rs callers); `zoom`/`zoom_view`/`pan_step` 111–215; `universal` 230–250; `pop`/`pop_place`/`pop_box`/`fit_16_9` 309–368 | lid: lid.rs; `universal` wm path 220–229 | zoom: **P2** "desktop.pop (M) / zoom (protocol, L)" — a-12 running (v9 `set_zoom`); pop-out: **P2** same row, open; `capture/agent.rs` 539 gets no zoom view |
| `minimize.rs` | 406 (≈65) | `refresh` 88–105, `minimize` 281–323, `restore` 337–348, `ws_label` | `*_wm` (b-08, v7) | – (`WS` const still read by launch.rs 163, overview.rs 178: drop with them) |
| `launch.rs` | 247 (≈30) | `focused_dir` 116–122, `focus_existing` 154–178 | wm paths (b-05/d-06) | `has_terminal_tag` 67 reads `[hypr] window_rule` + defaults.toml: **shared**, needs a neutral home (it drives the terminal class pattern on luneo-wm too) |
| `ui.rs` | 1 024 (≈20) | `hypr_changed` 470–481, `activate` 526–538, `exec_app` 561–565 (`hl.dsp.exec_cmd`) | wm paths / sh fallback | – |
| `palette.rs` | 4 789 (≈45) | `windows` 517–557 | `wm_windows` | "Close all windows" counts Hyprland windows only → "0 open" on luneo-wm, 678 (**new**, S); mirror row hidden 710 (mirroring, **P1** monitor row rest) |
| `card.rs` | 1 829 (≈25) | `load_lookup` 311–319 (`j/binds`), `replay_bind` 434–443 | wm paths 300–309, 427–432 (d-07) | `rows` 1071 window labels from Hyprland clients → "Window 0x…" on luneo-wm (**new**, S) |
| `overview.rs` | 1 214 (≈110) | `opened` 167, `refresh` 247–354 | `refresh_wm` | – |
| `winpill.rs` | 1 304 (≈900) | `enabled` 199 needs `hypr.connected`; `sync` 337–600, `pin` (`hl.dsp.window.pin`), `corner_radius` (getoption), `hypr_overrides` | — | **P2** "window pills (winpill.rs:198, M)": d-08 running. If d-08 doesn't land, decide port vs drop (`[desktop] window_pill`, `[focus] border`) |
| `focusfx.rs` | 217 (≈150) | grey/dark shader (`shader_path`/`patch`/`sync_shader`/`hypr_overrides` 43–133); `focused` 145–184 flash, triggered only from hypr.rs 401 | — | **P3** "Focus effects (focusfx.rs:145)": `[focus] gray/dark/flash*` do nothing on luneo-wm; port (flash: luneod surface on `window_focus` event; grey/dark: luneo-wm `[look]` shader, like `dim_modal`) or drop |
| `dictate.rs` | 2 016 (≈15) | `key_down`/`mods_held` 1015–1027 (`hl.is_key_down`) | bind holds: `bind_released` (b-07) | hold-to-talk without a bind and "wait until modifiers are released" before typing (575, 1302) see nothing on luneo-wm (**new**, S–M: a v-next `query_keys` or reuse capture) |
| `notify/mod.rs` | 1 086 (≈16) | `focus_sender` 883, `fullscreen` 927 | wm paths | – |
| `corners.rs`, `idle.rs`, `viz.rs` | 231/497/566 (≈10) | screens/fullscreen, `hl.dsp.dpms`, refresh rate | wm paths, outpower.rs, wl_output | – |
| `agents.rs` | 1 363 (≈10) | Hyprland window map 321–328 | wm extend 330 | uses `hyprconf::luneo_bin` |
| `apptheme.rs` | 924 (≈10) | `hook` 668–675 evals `hyprland.lua` | no-op | `stamp` moves |
| `ai/mod.rs`, `ai/claude.rs`, `ai/mcp.rs`, `ai/surface.rs` | 1 542/691/938/635 (≈90) | Hyprland snapshot `snapshot_with` 422–475; prompts "(Hyprland)", hyprctl 109/127; `hypr.preview`/`hypr.entries` in READS/sensitive + tests 888–926; surface 143–148 | `wm_lines` | prompts must stop telling the model about Hyprland |
| `system.rs` | 305 (≈60) | hyprsunset fallback 129–162 (+64, 78, 116–126), `monitors()` Hyprland branch 187 | CTM via luneo-wm (nightlight works) | mirroring: `set_mirror` errors on luneo-wm (**P1** monitor row, "Not on luneo-wm": mirroring) |
| `ctm.rs`, `lid.rs`, `outpower.rs`, `activation.rs`, `lock.rs`, `chatctl.rs`, `polkit.rs`, `saver.rs`, `items.rs`, `background.rs`, `apps.rs`, `crash.rs`, `updates.rs` | – | comments, test strings, package names | – | none; reword comments (updates.rs: "hyprland"/"aquamarine" package names stay as data) |

### 1.4 Islands and workspaces

| Module | Lines (Hypr) | Hyprland-specific | On luneo-wm | Notes |
|---|---|---|---|---|
| `wsmap.rs` | 728 (all) | per-monitor workspace id blocks, `hl.workspace_rule`s, reconcile/settle, state `workspace-blocks.json` | islands (crates/wm isles.rs) | pure helpers `key`, `STRIDE`, `COUNT`, `slot_id`, `label` are called from winpill 611/1149, overview 327–1014, card 1127, ai/mod 440: dead on luneo-wm, delete with the callers' Hyprland branches |
| `islemap.rs` | 1 993 (all) | luneod's overlay map and flights from Hyprland screenshots, `LUNEO_ISLE.drop`, `island-places.json` | luneo-wm's own map (map.rs, Super+^), camera.rs flights, isles.rs | **Gap (new):** actions `island.map`, `island.go` (actions.rs 2591–2614) → UNAVAILABLE on luneo-wm; callers ui.rs 53/179/505/533/863, app.rs 1732, daemon.rs 362, focusfx.rs 148, islecanvas.rs 713/961/1089. Decide: map to luneo-wm (needs `toggle_map`/`go_island` requests, or reuse binds) or drop the actions + MCP |
| `islecanvas.rs` | 1 131 (≈450) | `paint_all` 704–811 (layer `luneo-canvas`), horizon chips 812–967, `paint_shifted`, `Sky` 1042–1082, `focused_key` Hyprland part 206 | **shared stays**: `Scene`, `scene()`, `draw_column`, `halo*`, notes storage (`island-notes.json`), `isle_key`/`isle_name` (used by isleworld) | uses `hypr::Client` throughout (seam 2) |
| `islands.rs` | 288 (≈150) | `hypr_overrides` 56–118, `send_size` 171–197, `window_opened`/`route`/`move_to` 198–272 | `on`, `project`, `name`, `cell` stay (wmc.rs 264/347); routing is in wmc.rs | `desktop.islands` is effectively always on under luneo-wm (card.rs 758): make `on()` true |
| `isleworld.rs`, `islelinks.rs` | 744 / 193 (1) | `any_clients` fallback 181 | luneo-wm-only already | keep; depend on `hypr::Client` |

### 1.5 Setup

| Module | Lines (Hypr) | Hyprland-specific | luneo-wm twin | Gap |
|---|---|---|---|---|
| `setup.rs` | 2 994 (≈800) | the Hyprland option engine: `HYPR_ONLY` 188 (11 pages), `na_here`, `CURATED` 200–330, `humanize`/`kind_of` 422–494, `load` 524 (`j/descriptions`), user/default values + colours 1119–1170, `set` non-monitor 1219–1262, colour/gaps parsing 1263–1324, colour editor 1784–1904, `mon_opts` 619–686, messages 2375/2378, test 2951 | windows/layouts → Look; rules → Window rules; input/cursor → Input; animations → Look fade | **keep** `step`, `open_editor`, `paint_row`, `paint_editor` (Monitors page uses them), `mon_opts_wm`. Pages without twin: focus (P3 focus effects), gestures (**new**, luneo-wm has no gestures: P-gap list "gestures/touch/tablet"), workspaces (n.a.: islands), autostart + env (**new**, see 4) |
| `setup_lists.rs` | 1 003 (all) | rules/workspaces/autostart/env pages on `[[hypr.window_rule/layer_rule/workspace_rule/exec]]`, `[hypr.env]` | Window rules page (c-10) | autostart/env twin missing |
| `setup_anim.rs` | 575 (all) | `[hypr.motion]`, `hypr.animations.workspace_wraparound` | Look → fade/fade_ms | animation styles/tempo n.a. (luneo-wm's flights are built in) |
| `setup_desktop.rs` | 1 152 (≈200) | HyprAnim row (layer rule "luneo") 46–104…; Focus rows 196; workspace rows (WsMode/WsSlots/Grid, `assign` 340–369, 824–862); help texts 965–1134 (`blur_on` 1002) | wm rows exist (183–195) | Focus rows: see focusfx |
| `setup_keys.rs` | 1 082 (≈40) | "Hyprland dispatcher" kind + `hl.dsp.` prefix (31, 969, 1005, 1024), record submap via `hyprconf::record` (527–535) | record mode on luneo-wm: **b-09 running** (v8 capture) | rows come from `[[hypr.bind]]` (seam 1) |
| `setup_keyboard.rs`, `setup_wm.rs`, `setup_wminput.rs`, `setup_wmrules.rs`, `setup_system.rs`, `setup_apps.rs`, `setup_idle.rs` | 561/459/403/926/514/546/661 (≈30 together) | `current()` `[hypr.input]` branch, `hyprconf.error` check; "Hyprland keeps…" session line; `windows()` Hyprland fallback; `stamp()`; texts ("hypridle", "Hyprland") | themselves | – |
| `monitors.rs` | 793 (≈170) | `rules`, `list` Hyprland body 111–196 (`j/monitors all`), `live_rule`, `else` of `update/adopt/set_positions/forget/keep_place/changed` | `list_wm`, `wm_entry`, `wm_call` (b-06) | rotation, bit depth, mirroring, colour management/HDR, reserved area: **P1** monitor row, "Not on luneo-wm" list in w8-luneo-wm.md |
| `wmmigrate.rs` + `wmmigrate/tests.rs` | 776 + 603 | reads `[hypr]` | – | **stays** (see 3); needs `Motion::from`/`factor`, the `[hypr.input]` defaults snippet and `stamp` from hyprconf |

### 1.6 Capture, MCP, a11y

| Module | Lines (Hypr) | Hyprland-specific | On luneo-wm | Gap |
|---|---|---|---|---|
| `capture/testmon.rs` | 513 (≈330) | headless outputs (`output create headless`), `j/monitors`, `j/cursorpos`, `hl.monitor`, park special workspace, window move/close Lua | — | **P3** "test monitor (testmon.rs:70, protocol virtual output, L)": MCP `test_monitor` says "no Hyprland connection". Bookkeeping (`is_test`, `PREFIX`, grace/adopt/prune, `state`) can stay. Blocks the test bed (section 5) |
| `capture/control.rs` | 2 842 (≈150) | `window_output` 410, `try_cursor_pos` 728 (`j/cursorpos`), `give_back`/`restore_spot` 737–797 (test-monitor pointer/focus restore), guards in `visible_window`/`window_at`/`topmost_at`, Shift-tap workaround 1594–1603, `user_keymap` 1757 (`j/devices`), `focus_for_keys` 1812–1837, `to_window` 2016–2053 (`send_shortcut`), `act_text` 2214 | wm paths (d-05, b-08) | keys to an unfocused window: "not available on luneo-wm" 2010 (**new**, needs a request); activity pill lacks class/monitor on luneo-wm 2214 (**new**, S); keymap layout index fixed at 0 (**new**, S); tool text 265 "moves a window in Hyprland" |
| `capture/launch.rs` | 780 (≈35) | `describe` 205, `exec_hypr` 611–619, `place_on` 638–653, refusal text 403–405 | `ui::exec` + `place_on` island | `wait_exit` + `workspace` refused with a Hyprland reason (unclear if needed on luneo-wm) |
| `capture/video.rs` | 1 330 (≈13) | `away_workspace` 815–828 | — | **P2/P3** "recording away workspace (video.rs:812)": None on luneo-wm |
| `capture/mod.rs`, `wmlayout.rs`, `agent.rs` | 1 523/217/961 (≈55) | `outputs`/`windows` Hyprland parts, wmlayout fallbacks (113, 131, 169, 178), `window_source` guard | wmlayout | once gone, `wmlayout::on()` is always true: collapse |
| `capture/preview.rs`, `capture/edit.rs` | 272 / 247 (≈35) | `hl.window_rule` for `luneo-preview` (float, pin, no initial focus, size, move) and `luneo-edit` (float, 80 %, centred) | — | **P3** "capture editor/preview rules (edit.rs:73, preview.rs:58)": no rule on luneo-wm. Fix as built-in `[[window_rule]]` defaults in wmconf (luneo-wm has float/size; centring/pin/no-focus missing) |
| `capture/out.rs` | 646 (≈6) | `user_lang_code` 517–522 (`getoption input:kb_layout`) | — | OCR/dictation language falls back to the locale (**new**, S: read `[input] kb_layout`) |
| `a11y/mod.rs`, `a11y/worker.rs` | 538/667 (≈5) | `window` guard 159–162, comments | wmlayout | – |

### 1.7 CLI, proto, wmconf, wm

| Module | Lines (Hypr) | Hyprland-specific | W9 |
|---|---|---|---|
| `crates/luneo/src/restore.rs` (`luneo uninstall`) | 471 (≈70) | restores `hyprland.lua.luneo-bak-*` or moves the loader aside, `hypr/luneo/theme.lua` link, `hypr/shaders/surface.frag` + `hyprctl reloadshaders`, `hyprctl reload`, texts | **keep for one release** (only acts when the files exist); it is also how a W9 user gets their own hyprland.lua back. Then drop |
| `crates/luneo/src/main.rs`, `mcp.rs` | 712/282 (≈30) | help "Hyprland loader"; MCP instructions "(Hyprland)"; resource `luneo://hyprland` 76–82; `guest_socket` prefers `luneo-guest` (Hyprland guest) 207–229; `GUEST_NOTE` | reword; drop the resource (or replace with a wmconf view); guest lookup only `luneo-wm-guest` |
| `crates/proto/src/doctor.rs` | 572 (≈90) | row `hyprland` "Session" (`Session` enum 97–129, `hyprland_instance`, `session_check`); row `hyprland-version`; `luneod` row text "starts luneo with the Hyprland session"; `luneod-running` condition; rows `wmconf`/`wmconf-rollback`, `wm-binds`; RIVALS `hypridle`, `hyprpolkitagent` | see 3.3 |
| `crates/proto/src/doctor/session.rs` | 293 (≈5) | luneo session rows optional "for a Hyprland-only user" (110–111) | make them required |
| `crates/wmconf/src/lib.rs` | 532 (0) | comments ("like Hyprland", "luneo's Hyprland default", path to defaults.toml) | reword when defaults.toml moves |
| `crates/wm/src/*` | 27 comment lines in 18 files | "as on Hyprland" | reword at leisure; `isles.rs` comments/test name cite isle.lua/grid.lua |

### 1.8 Scripts, packaging, assets, docs

| File | Lines | Hyprland use | W9 |
|---|---|---|---|
| `scripts/guest.sh` | 233 | nested Hyprland guest | delete (after section 5) |
| `scripts/guest-isles.sh` | 82 | `hyprctl clients/dispatch` in the Hyprland guest | delete; `wm-isles.sh` is the twin |
| `scripts/wm-guest.sh` | 262 | **host** is the author's Hyprland: headless output, `hl.window_rule`, `hl.dsp.exec_cmd`, `HYPRLAND_INSTANCE_SIGNATURE` save/restore | rewrite for a luneo-wm host (section 5) — **blocker** |
| `scripts/guest-setup-pages.sh` | 20 | `wm|hypr` kinds | drop `hypr` |
| `scripts/work.sh` | 153 | opens worker terminals with `hyprctl dispatch hl.dsp.exec_cmd`, detects Hyprland guests | `luneo app run`/`luneo-wm msg exec` (or luneod `app.run`); guest column only wm |
| `scripts/switch-apptheme.sh` | 72 | links `hypr/luneo/theme.lua` | drop the Hyprland line |
| `scripts/install-user.sh` | 259 | header/texts ("generates the Hyprland config", "back to Hyprland") | texts; enable `luneo-wm` units as the session (no longer "probe") |
| `contrib/session/luneo-session` | 51 | unsets `HYPRLAND_INSTANCE_SIGNATURE`, comment | keep (harmless), reword |
| `packaging/aur/luneo{,-git}/PKGBUILD`, `luneo.install` | 98/124/22 | `pkgdesc` "for Hyprland", `depends` hyprland, optdepends hyprsunset, install text (loader, "leave Hyprland") | depends xwayland-satellite etc. instead of hyprland; post_upgrade text: "luneo is its own session now; log in to 'luneo'; your hyprland.lua: `luneo uninstall` restores it / or keep Hyprland without luneo" |
| `README.md`, `docs/system-requirements.md`, `docs/related.md`, `docs/analysis.md` | 475/74/73/113 | describe the Hyprland setup | rewrite for luneo-wm |
| milestone docs (`docs/m*.md`, `b*.md`, `w*.md`; 50 files mention Hyprland) | – | history | keep as history; `docs/m12a-hypr.md`, `m12e-lists-animations.md`, `workspaces-per-monitor.md`, `b127-islands-spike.md` get one line "Hyprland path removed in W9" |

## 2. Seams to cut first (W9-0, while Hyprland still works)

These change nothing for the user on either compositor and make the deletion mechanical.

1. **Neutral window types**: move `Client`, `WsRef`, `SpecialRef`, `Monitor` from hypr.rs to a
   new `wintypes.rs` (serde renames stay, Hyprland's JSON still deserialises); `hypr.rs`
   re-exports them. Pure move, all call sites compile unchanged, then switch imports file by file.
2. **Binds out of hyprconf**: new `binds.rs` with `bind_lists`, `list`, `norm_keys`,
   `luneo_bin`; the 127 default binds move from `assets/hypr/defaults.toml` to
   `assets/binds.toml` (hyprconf includes both for the Lua). Also `stamp` → `config.rs` or
   `util`, `Motion`/`MOTION_*` + the `[hypr.input]` defaults snippet → `wmmigrate/legacy.rs`,
   `has_terminal_tag`'s rule → a constant shared with wmconf.
3. **Neutral bind section**: top-level `[[bind]]` (same fields: `keys`, `desc`, `luneo`, `exec`,
   `dsp`, `args`, `locked`, `repeating`, `release`, `mouse`, `unbind` …). luneod reads
   `[[bind]]` first, then `[[hypr.bind]]`; `config::set_binds`, Setup → Keys and `keys.bind`
   write `[[bind]]`. A second one-shot in wmmigrate (gate: `luneo.toml.pre-w9`, same rules as
   pre-w8: backup first, symlink-safe, re-checked by both parsers) moves the user's
   `[[hypr.bind]]` entries to `[[bind]]`. `dsp` keeps its names (they are luneo's vocabulary
   now; `unmapped_dsp` stays for the ones luneo-wm can't run). Hyprland keeps working because
   hyprconf reads the merged list.
4. **Autostart and environment** (gap, see 4): `[[autostart]]` (`cmd`, `enabled`) run by luneod
   once per session start on luneo-wm, `[env]` applied by `luneo-session` (or luneod before the
   first launch) via `systemctl --user set-environment`. Migrate `[[hypr.exec]]` (minus luneo's
   own default `dbus-update-activation-environment`, which luneo-session already covers) and
   `[hypr.env]` in the same pre-w9 one-shot. Both are `STARTS_PROGRAMS` keys (c-13: agents ask).
5. **Legacy acceptance** (seam 3): `Config.hypr` stays as an opaque `toml::Table` that nothing
   but wmmigrate and doctor reads; dead keys in `[desktop]` and `[focus]` move to a
   `#[serde(skip_serializing)]` legacy struct (accepted, ignored, listed by doctor). Test: a
   luneo.toml with every dead key still parses and keeps all other settings.

## 3. Migration, dead keys, doctor

### 3.1 What users need before the cut

- **pre-w8 migration** (`[hypr]` → `[[output]]`, `[input]`, `[look]`, `[[window_rule]]`) must keep
  running for users who skip a version: wmmigrate and its tests stay unchanged through W9.
- **pre-w9 migration** (new, W9-0.3/0.4): `[[hypr.bind]]` → `[[bind]]`, `[[hypr.exec]]` →
  `[[autostart]]`, `[hypr.env]` → `[env]`. Report in introspect `.wmconf` and doctor like pre-w8.
- The author's file (structure only, read 2026-12-14): `[hypr]` holds monitors, input, general,
  decoration, motion, animations and 4 window rules — all already taken over by pre-w8; no own
  binds, exec or env. So for the author the cut is safe once W9-0 is in; the pre-w9 one-shot will find
  nothing to move.

### 3.2 Config keys that become dead

| Key | After W9 | doctor / migration says |
|---|---|---|
| `[hypr]` (everything) | ignored, kept in the file | info: "`[hypr]` is no longer used (Hyprland support ended with 0.1.3). N settings were taken over on <date> (backups luneo.toml.pre-w8/.pre-w9); not taken over: <list>. You can delete the `[hypr]` section." Never deleted automatically |
| `[[hypr.bind]]`, `[[hypr.exec]]`, `[hypr.env]` | moved by pre-w9 | "taken over as `[[bind]]`/`[[autostart]]`/`[env]`"; binds with an unmapped `dsp` stay listed in the `wm-binds` row |
| `[[hypr.workspace_rule]]`, `[[hypr.layer_rule]]`, `[hypr.general/decoration…]` keys without a counterpart (borders, shadow, blur, col.*), `[hypr.motion]` beyond fade, `[hypr.animation*]`, `[hypr.cursor]`, `[hypr.misc]` beyond vrr, gestures | dead | listed under "not taken over" (already done by pre-w8 for most) |
| `[desktop] workspace_mode`, `monitor_workspaces`, `[[desktop.workspaces]]` | dead (islands) | "workspaces per monitor don't exist in the luneo session; each output shows its own island" |
| `[desktop] island_flights` | dead (luneo-wm always flies) | "flights are built into luneo-wm" |
| `[desktop] islands` | always on | "islands are always on in the luneo session" (only if set to false) |
| `[desktop] lid_alone` | dead on luneo-wm (lid.rs leaves the lid without external monitor to logind) | "set `HandleLidSwitch=` in logind.conf instead" |
| `[desktop] zoom_step` | stays if a-12 lands zoom, else dead | – |
| `[desktop] window_pill`, `[focus] border` | stay if d-08 lands, else dead | – |
| `[focus] gray`, `dark`, `flash`, `flash_pct`, `flash_ms` | dead unless focus effects are ported (decision) | "focus effects aren't available in the luneo session" |
| `[theme] blur` | stays for luneo's own surfaces (osd, panel); its Hyprland blur override goes | – |
| `[display] nightlight` | stays (CTM through luneo-wm); hyprsunset fallback goes | – |
| State files `workspace-blocks.json`, `island-places.json` (XDG_STATE_HOME/luneo) | dead | luneod deletes them once, or doctor lists them; `island-notes.json` stays |
| `~/.config/hypr/hyprland.lua` (loader), `luneo.lua`, `luneo/theme.lua`, `shaders/surface.frag` | no longer written | doctor: "luneo no longer manages Hyprland's config; `luneo uninstall --hypr-only` (or the existing restore) puts your hyprland.lua back" — proposal: split the Hyprland part of `luneo uninstall` into its own subcommand for one release |

### 3.3 doctor rows

| Row | Today | After W9 |
|---|---|---|
| `hyprland` "Session" | Hyprland / HyprlandElsewhere / LuneoWm | "luneo session" check only; when `HYPRLAND_INSTANCE_SIGNATURE` is set: warning "you are in Hyprland; luneo runs in its own session now: log out and pick 'luneo'"; package hint luneo-wm, not hyprland; `XDG_CURRENT_DESKTOP` matching without "hyprland" |
| `hyprland-version` | Hyprland ≥ 0.55 | removed |
| `luneod` | "starts luneo with the Hyprland session" | "starts with the luneo session" |
| `luneod-running` | `hypr || LuneoWm` | luneo session only |
| `wmconf`, `wmconf-rollback` | pre-w8 report, rollback hint | keep for one release (+ pre-w9 lines), then fold into a plain "Config" row |
| `wm-binds` | Hyprland binds luneo-wm can't run | keep, text "binds luneo-wm can't run: …" |
| `wm-twice`, `wm-session-entry`, `wm-portal`, `wm-units` | optional ("a Hyprland-only user isn't told") | required (Missing, not Optional) |
| RIVALS `hypridle`, `hyprpolkitagent` | rival processes | keep (they can still be started by hand) |

## 4. Parity gaps still open (W9 must close or drop each)

| Gap | Where | Matrix row | Proposal |
|---|---|---|---|
| luneo-wm virtual output (MCP `test_monitor`, test bed host) | capture/testmon.rs, scripts | P3 "test monitor" | **must** (section 5) |
| Autostart / environment | setup_lists.rs, `[[hypr.exec]]`, `[hypr.env]` | new | **must** (W9-0.4) |
| Island map / flight actions (`island.map`, `island.go`, MCP) | actions.rs 2591, islemap.rs | P3 "islemap n.a." (actions not covered) | map to luneo-wm (request or bind) or drop with doc note |
| Keys to an unfocused window (MCP `keys` with `window`) | control.rs 2010 | new | luneo_wm_v1 request, or document "focus first" |
| Zoom, pop-out | desktop.rs | P2 desktop.pop/zoom | zoom: a-12; pop: decide |
| Window pills | winpill.rs | P2 window pills | d-08 |
| Setup → Keys record mode | setup_keys.rs, hyprconf `record` | P2 binds/record | b-09 |
| Focus effects (grey/dark, flash) | focusfx.rs, Setup Focus rows | P3 focus effects | flash: port (S); grey/dark: luneo-wm `[look]` (M) or drop |
| Mirroring, rotation, bit depth, HDR, reserved area | monitors.rs, system.rs, palette 710 | P1 monitor row / w8 "Not on luneo-wm" | rotation = transform (gap list); mirroring later; others drop |
| Gestures (workspace swipe) | Setup gestures page | gap list "gestures/touch/tablet" | later; hide page |
| Capture editor/preview placement | capture/edit.rs, preview.rs | P3 editor/preview rules | built-in default window rules (needs centre/pin/no-focus in `[[window_rule]]`) |
| Recording away workspace | capture/video.rs 815 | P3 recording away workspace | island instead of workspace, or drop |
| Dictation: hold without a bind, wait for released modifiers | dictate.rs 1015–1027 | new | key state query (small request) |
| Palette "Close all windows" count, card window labels, activity pill names, OCR language, keymap layout index | palette 678, card 1071, control 2214/1754, out.rs 517 | new | S each, read core.wm / `[input]` (can be one commit) |
| `island.go` undo, `app.launch workspace=` | actions.rs 2606, 3212 | new | S |

## 5. Test bed after Hyprland

Today every UI test (both guests, MCP `test_monitor`, worker terminals) needs the author's Hyprland as
host. After W9 the author's session is luneo-wm, so before deleting guest.sh:

- **luneo-wm as host for wm-guest.sh**: a virtual output the author doesn't see (the Hyprland headless
  output's role), a rule that places a window by app_id on it (exists: `[[window_rule]] output`,
  but it must not touch the author's luneo.toml — a runtime-only rule or a luneod request), and exec on
  it. Smallest path: luneo_wm_v1 `create_virtual_output(name, w, h)` / `remove` (luneod-only,
  test switch for `msg`), the same object the MCP `test_monitor` needs. Alternative: a headless
  backend for luneo-wm (`luneo-wm --headless WxH`, offscreen render, no host window at all;
  screenshots via ext-image-copy-capture) — simpler for guests, doesn't help test_monitor.
- **Done (A-13, luneo_wm_v1 v10):** `create_virtual_output(name, w, h, scale, app_id)` /
  `remove_virtual_output(name)` / `claim_process(name, pid)` (luneod's only; `LUNEO_WM_VOUT_ANY=1`
  in a debug test guest; ends with its client). New windows of claimed processes (and their
  children; app_id filter optional) live on the output, outside the world; captures of it show
  them. `scripts/wm-guest.sh` uses it when `LUNEO_WM` is set (unit `luneo-wm-guest[-N]-out` runs
  `luneo-wm msg virtual-output … --exec run.sh`: the output claims its luneo-wm child). Still open: on the author's release
  luneo-wm only luneod may create one, so the script needs a luneod path (`luneo` CLI/IPC → v10)
  and `shot` needs luneod's capture; the MCP `test_monitor` needs the same plus input (below).
  (Both done since B-11, see the note below.)
- **Until then the author can't host guests while on luneo-wm**: the probe session (w8-probe.md) and
  worker guests need Hyprland running. Keep Hyprland installed (but unused by luneo) until the
  host replacement exists; delete guest.sh/guest-isles.sh only then.
  (Overtaken 2026-12-14: The author moved to luneo-wm and Hyprland was uninstalled; guest.sh no longer
  runs. wm-guest.sh on the author's release luneo-wm works through `luneo test-output` (B-11): checked
  2026-12-14, panel in the guest, `shot` via the host's luneod.)
- worktree.sh: start worker terminals through `luneo app run …` instead of `hyprctl dispatch`.

## 6. Cut order (each commit green: `cargo test --release`, release checks)

Each step is its own small commit (or two); none changes behaviour on luneo-wm unless it says so.

**W9-0 seams (Hyprland still works; can start now, any lane):**
1. `wintypes.rs`: move `Client`/`WsRef`/`SpecialRef`/`Monitor`, re-export from hypr.rs.
2. Switch imports file by file to `wintypes` (one commit, mechanical).
3. `binds.rs` + `assets/binds.toml`: bind list out of hyprconf/defaults.toml; `stamp`, terminal tag
   rule, `luneo_bin` out of hyprconf.
4. `wmmigrate/legacy.rs`: `Motion` parser + `[hypr.input]` defaults snippet (wmmigrate tests
   unchanged).
5. `[[bind]]` section read first, written by Setup/`keys.bind`/`set_binds` (Hyprland reads the
   merged list).
6. pre-w9 one-shot: `[[hypr.bind]]` → `[[bind]]` (tests like wmmigrate/tests.rs).
7. `[[autostart]]` + `[env]` on luneo-wm (luneod/luneo-session), pre-w9 moves `[[hypr.exec]]`,
   `[hypr.env]`; Setup Autostart/Environment pages write the new sections.
8. Legacy acceptance: dead `[desktop]`/`[focus]` keys in a legacy struct; test "every dead key
   parses".
9. luneo-wm virtual output (protocol commit first, A↔B interface rule), luneod testmon on
   luneo-wm, wm-guest.sh with a luneo-wm host (section 5).

**W9-1 the cut (after 0.1.3 is tagged and the author lives on luneo-wm):**
10. `main.rs`: luneod on Hyprland exits with a clear message; doctor session row (3.3). From here
    `core.hypr` is always None, so every later deletion is dead code — no behaviour change.
11. Generated Hyprland config: hyprconf writer/loader/sync/Lua, `assets/hypr/*.lua`,
    `assets/templates/hyprland.lua`, `daemon` sync/introspect, apptheme hook, switch-apptheme line.
12. Setup Hyprland engine: setup_anim.rs, setup_lists.rs Hyprland pages (after 7 they write
    `[[autostart]]`/`[env]`: keep those two pages, drop rules/workspaces tabs), setup.rs option
    engine + `HYPR_ONLY`, setup_desktop HyprAnim/workspace/Focus rows, setup_keys submap/dsp label.
13. Actions + AI: `hypr.preview`, `hypr.entries`, `monitor.rules`, `write_hypr`; ai/mcp READS and
    sensitive, ai/surface, prompts, MCP resource `luneo://hyprland`, MCP instructions.
14. Islands: wsmap.rs, islemap.rs (after the decision on `island.map`/`island.go`), islecanvas
    Hyprland painting/chips/sky, islands.rs `hypr_overrides`/`send_size`/routing; callers in ui,
    app, daemon, focusfx, overview, card, ai/mod, winpill.
15. Window/desktop branches: actions `else` branches, desktop.rs (lid/monitor_rule/…; zoom/pop per
    decision), minimize, launch, ui, palette, card, overview, notify, corners, idle, viz, agents,
    dictate (one commit per 2–4 files).
16. Capture/MCP branches: control, launch, mod, wmlayout (collapse `on()`), agent, preview/edit,
    video, out, a11y; testmon Hyprland half (after 9).
17. Monitors/system: monitors.rs Hyprland half, hyprsunset fallback, setup_keyboard, setup_wmrules.
18. Remove `core.hypr`, hypr.rs, `lua_str`, the rest of hyprconf; `wmc::on()` → always true, then
    remove the checks (one commit per area, they are many but trivial).
19. Config: `set_list`, `MONITOR_RULE_FIELDS`, `STARTS_PROGRAMS` "hypr" (keep it while `[hypr]`
    exists in files? it starts nothing any more: drop), `WsAssign`; config tests.
20. CLI/doctor: doctor rows (3.3), `luneo` help text, restore.rs kept (one release), guest lookup.
21. Scripts: guest.sh, guest-isles.sh, guest-setup-pages `hypr`, worktree.sh, wm-guest.sh host
    leftovers, install-user.sh texts.
22. Packaging: PKGBUILDs (depends, pkgdesc, optdepends), luneo.install texts; README,
    system-requirements, related, analysis; one-line notes in the Hyprland milestone docs.
23. Comments: crates/wm (27), wmconf, luneod leftovers (`grep -ri hypr` should only find
    wmmigrate, doctor's migration rows, restore.rs, the ctm protocol, RIVALS, updates package names).

**W9-2 one release later:** drop restore.rs's Hyprland part, doctor `wmconf*` rows fold into
"Config", (optionally) pre-w8 migration when no supported version predates it.
Done 2026-12-17 (B-141 step 1): restore.rs without Hyprland, doctor rows → one "Config" row
(migrations shown only at the start that ran them); pre-w8/pre-w9 migrations stay (the author: upgrades
from 0.1.x); `config::RETIRED` stays (its keys are from the 2026-12-16 islands change, not W9-1).

## 7. Biggest risks

1. **Config rejection** (seam 3): one forgotten dead field in a `deny_unknown_fields` struct and
   every user's luneo.toml falls back to defaults — monitors, keyboard, AI providers, WhatsApp
   settings all "gone" at once. Mitigation: W9-0.8 before any struct field is removed, plus a test
   with a real pre-W9 file (the author's structure) that must parse with all non-legacy values intact.
2. **Binds vanish on luneo-wm** (seam 1): luneo-wm's binds, the lookup, the cheatsheet and Setup
   → Keys all come from `[[hypr.bind]]` via hyprconf. Deleting hyprconf or defaults.toml before
   W9-0.3/0.5 leaves the author without Super+Return, volume keys or the lock key binding (and without
   the shortcut-inhibit guarantee, which requires a `lock` bind flagged always).
3. **Test bed loss**: wm-guest.sh and MCP `test_monitor` need the author's Hyprland as host. Once the author is
   on luneo-wm, workers can't run guests and "test it yourself in the guest" stops working.
   Mitigation: W9-0.9 (virtual output) before guest.sh goes; keep Hyprland installed meanwhile.
4. **Silent feature loss for users**: autostart/env do nothing on luneo-wm today; focus effects,
   island map actions, unfocused-window keys and a few labels degrade silently. Mitigation: each
   gap in section 4 gets a decision (port or drop with a doctor/Setup note) before W9-1.
5. **Users who update across versions**: someone on ≤0.1.3 with only `[hypr]` must still get
   pre-w8 and pre-w9 in one start, in that order, with backups; and a rollback to 0.1.3 must
   work from `luneo.toml.pre-w8` (pre-W8 luneod rejects the new sections). Mitigation: keep
   wmmigrate + tests untouched through W9, add a chained test (pre-w8 then pre-w9 from one
   file), document the rollback in the release notes.
