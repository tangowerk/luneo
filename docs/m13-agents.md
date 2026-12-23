# M13 – agents and MCP

Built 2026-12-05 in one autonomous session (the author away). Decisions in SPEC (2026-12-05, M13).

## M13a – tool surface

### Grouped tools
`luneo mcp` no longer offers one tool per action (106 tools). The tools are grouped by area,
each takes `op` plus that op's parameters (`crates/luneod/src/ai/surface.rs`):

| tool | ops |
|---|---|
| `desktop_state` | (one tool; `settings: true` lists all settings) |
| `audio` | volume, mute, output, input, move |
| `display` | brightness, kbd_backlight, nightlight, scale, mirror, monitor |
| `window` | focus, move, set, close, close_all, minimize, restore, workspace, wait |
| `app` | find, launch, run, exec |
| `desktop` | lid, zoom, key |
| `system` | lock, suspend, hibernate, logout, reboot, shutdown, stay_awake, eject |
| `notify` | list, send, dismiss, invoke, reply, dnd, mute |
| `media` | control, search, play, stop |
| `network` | wifi, scan, connect, disconnect, forget, autoconnect, reset_adapter |
| `bluetooth` | power, discover, connect, disconnect, pair, trust, forget |
| `config` | set, unset, preview, entries, bind, claude_limits |
| `panel` | show, hide, toggle, snapshot, ask, ai_wait, osd, osd_hide, item_add, item_remove, item_clear |
| `screen` | capture, zoom, ocr, save, compare, wait, contact_sheet, record, annotate |
| `mouse` | click, move, drag, scroll, down, up |
| `keyboard` | press, type, down, up, wait |
| `ui` | tree, find, act (AT-SPI) |
| `clipboard` | set, read, clear |
| `test_monitor` | (one tool) |

`group:op` names one op in descriptions and replies (`screen:capture`, `ui:tree`). The old names
are gone (hard rename, the author). Internally each op still is the old per-action tool: `surface::resolve`
maps a grouped call back to it before anything else in `mcp::call`, so grants, undo groups,
confirmations and the pill work as before.

The grouped schema is generated from the ops' own schemas, so new actions only need a line in
`GROUPS`:
- the description lists each op with its parameters (`*` = required); sentences and parameters
  every op repeats (the mouse coordinate rules, `ref, image, window …`) are named once;
- parameters with the same name merge (same schema: once; different: one description per op,
  string enums united, else `anyOf`);
- schemas are leaned: nullable types become plain (an optional parameter may be left out),
  `oneOf` string constants become `enum`, rustdoc line breaks spaces, "The user can undo it."
  dropped (irreversible ops still say so).

### Profiles
`luneo mcp --profile full|core` (default full). `core` is the panel AI's set: desktop_state,
audio, display, window (no wait), app (no exec), desktop, system, notify, media, network,
bluetooth, config (set, unset, preview), screen (capture, zoom, ocr). The palette's own Claude
Code always gets `core`, whatever its proxy says (luneod decides by the session id).

### Grant fix
Actions of class ReadOnly ran for external agents without the grant. That class only means "no
undo journal" and also covers lock, suspend, eject, desktop keys, OSD, panel items … Now only
`notify.list`, `music.search`, `hypr.preview`, `network.scan` and `bluetooth.discover` are free;
everything else changing needs the grant.

### Lean outputs
`desktop_state` lists audio as lines (devices with node name, description, percent, default `*`;
streams) instead of JSON, and settings only where they differ from luneo's defaults
(`settings: true` for all). 4.3 KB → 2.4 KB on the author's desktop.

### Numbers
| | before | after |
|---|---|---|
| tools (full) | 106, 55.7 KB | 19, 39.9 KB |
| tools (core, panel AI) | 106, 55.7 KB | 13, 18.6 KB |
| desktop_state | 4.3 KB | 2.4 KB |
| panel AI context per request | ~66k tokens | 49.7k (core profile alone) |

An external Claude Code (`claude -p`, luneo MCP only, read-only question about sound, network
and installed image editors) used the grouped tools without trouble.

## M13b – panel AI speed

### Warm Claude Code process
The author: permanently warm (SPEC 2026-12-05). luneod keeps one `claude -p` (stream-json in and out)
started and idle while the provider is claude-code (`ai::claude::Spare`, started at luneod start,
after every finished turn if missing, replaced when provider/model/effort/command change). It
reserves the session id of the next conversation (its `LUNEO_SESSION`), so a new conversation
takes it over and only writes the user message. The process then stays the conversation's: a
follow-up goes to it on stdin (no `--resume`, no restart). It ends with the conversation (panel
closed, a new conversation, Esc while busy) or 10 minutes after its last answer; a later
follow-up then resumes the session cold (`--resume`). Dry runs (`luneo ask --dry-run`) always
start their own process (different prompt and tool set). A spare that dies is restarted after
5 s, at most three times in a row when it dies young.

Memory: one Claude Code process is ~130–150 MB PSS (node, ~110 MB anon). Idle there is one (the
spare); during a conversation two.

### Smaller context
- `--tools Bash,Read,Edit,Write,Glob,Grep,WebSearch,WebFetch`: Claude Code's other built-in
  tools (agents, todo, notebook, plan mode, skills …) no longer go into every request.
- the luneo MCP server with `--profile core` (M13a).
- desktop state per request: settings only where changed, audio as lines (M13a).

### Time to first output
Each turn records the time to the first text or tool call and to the end; the AI view's footer
shows them after the provider ("claude · opus · first 1.0 s · 2.8 s"); `ai.done` carries
`first_ms`/`ms`, introspect `.ai.turns[].timing`, and `.ai.warm` / `.ai.process` the pids.

### Dry-run wording
The dry-run prompt asked to "answer as if the actions were done": the AI view then said "Ich habe
… gesetzt" although nothing changed. Now it asks for the conditional ("Würde …").

### Numbers (the author's desktop, Opus, `luneo ask`)
| | before (M5c design) | after |
|---|---|---|
| context per request | ~66k tokens | ~17k tokens |
| "wie spät ist es" | 1.5 s | 0.9–1.2 s warm (0.9–1.6 s at load ~19) |
| first output | not logged | 0.65–0.9 s warm, 1.1–1.3 s cold |
| volume, dry run (always a fresh process) | 2.2 s | 2.6–2.9 s at load ~19 (not comparable) |

luneod itself after M13: Pss_Anon 8.4 MB, idle 0.10 wakeups/s (unchanged); each Claude Code
child ~140 MB PSS.

## M13c – diagnosis tools for coding agents

New MCP group `debug` (`crates/luneod/src/diag.rs`), free without the grant (the author: they only read):
- `process`: by `pid` or `name` (comm or exe basename, ≤ 20): PSS / Pss_Anon / Pss_File / RSS /
  swap from smaps_rollup, threads, fds, CPU time, state, age, command line; `sample` (≤ 30 s)
  adds CPU % and wakeups/s (context switches of all threads, like scripts/measure-*.sh);
  `children` lists the child processes.
- `journal`: `journalctl --user` (or `system: true`) by `unit`, `pid`, `since`, `grep` (-i -g),
  `priority`, `lines` (≤ 500). Values starting with `-` (other than "-10min") are refused, nothing
  goes through a shell.
- `coredumps`: `coredumpctl list` since (default a day), or `info` of one pid with only the
  crashing thread's stack.
- `health`: load, PSI (cpu / memory / io avg10/60/300), memory and swap, hottest sensor per
  hwmon device, battery (percent, status, watts, health), disk space of /, home, /tmp, failed
  user and system units, uptime.
- `output`: the stdout/stderr log of a program started with `app:exec` by its pid (or the log
  file, only inside `$XDG_RUNTIME_DIR/luneo-agent/`), tail and grep, plus whether it still runs or
  its exit code.

All run on a helper thread (`capture::out::background`), replies ≤ 30 KB. The panel AI's core
profile gets process, health and coredumps ("warum ist mein Laptop so heiß?").

### MCP resources (B-033)
`luneo mcp` now also offers resources (capability `resources`): `luneo://desktop` (desktop_state),
`luneo://notifications`, `luneo://health`, `luneo://journal` (luneod's last 200 lines),
`luneo://config` (luneo.toml), `luneo://hyprland` (the generated Lua). A client can attach them
as context (Claude Code: `@luneo:…`). They are read through the same tools, so the same rules
apply.

The AT-SPI tree (`ui:tree`) and app launch with output capture (`app:exec` + `debug:output`, on
the test monitor with `workspace`) existed already.

## M13d – panel AI comfort

### Explain and translate a screen region (B-032)
The capture overlay has two more variants of Ask AI: X explain, L translate (they share the Ask
AI chip so the mode bar still fits the laptop screen; the hint names the other two). After the
selection the picture is attached and a fixed question is sent at once: translate the text into
the user's language (German → English if it is German already),
or explain in that language what the picture shows. Also in the panel search ("Explain screen
region", "Translate screen region") and `luneo capture explain|translate [select|monitor|window]`.

The language: `[ai] language` ("German", "de" …), default `auto` = the keyboard layout's language
unless it is English, else the locale. First built from the locale only: The author's system locale is
en_US with a German keyboard, so translate answered "already English" (fixed 2026-12-06).

### AI view: picking lines, folded tool output (B-035)
- Claude Code's own tools (Bash, Read …) now keep their result: a line "+ N lines of output"
  under the step opens it (click, or pick it and Enter), "− output" folds it again (≤ 200 lines /
  16 KB per result).
- Any lines can be picked: click (again: unpick), Shift+click extends, Shift+↑↓ picks from the
  newest line by keyboard; Ctrl+C copies the picked lines (without a pick still the last
  answer), Esc drops the pick.

### Cursor-free screenshots (B-036)
`screen:capture` takes `cursor: false`. The panel AI's picture from `panel:ask` is taken without
the pointer. The agent pill stays in agent screenshots on purpose: everything an agent does stays
visible (SPEC 2026-12-04), and the AI knows the pill.

### Outputs Hyprland doesn't list (B-037)
The `BLTEST` output wasn't reproducible after the reinstall; luneo now ignores any wl_output
Hyprland doesn't list as a monitor (background, pills, corners …: `App::user_output_names`) and
re-syncs the background after monitor add/remove.

### Test monitor in human captures (B-039)
The selection overlay (and its window picking), the recording pill and `screen:capture
target=all` skip agents' test monitors (`capture::user_outputs`); an agent still captures its
test monitor by name (`output`).

### Found on the way
- The panel's right column overlapped the quick settings when the agents block had many sessions
  (5 sessions + media row: notifications drawn over the tiles). The agents block now shows only
  as many sessions as leave the notifications ≥ 96 px, with "5 · 3 more" in its title.
- Actions of class ReadOnly ran without the grant (see M13a, grant fix).
