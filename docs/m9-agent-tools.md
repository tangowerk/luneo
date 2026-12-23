# M9 – MCP polish, agent test tools, virtual test monitor

Decisions: SPEC 2026-12-03 (M9 grilling) and 2026-12-04 (M9c, provisional). Built in one session (M9a–c) while
The author was away; Claude tested everything live against a debug luneod with `LUNEO_AGENT_AUTOGRANT=1` and the real grant
flow with the release build (up to declining).

Code: `capture/launch.rs` (exec, window_wait, app_launch window), `capture/clip.rs` (clipboard tools),
`capture/testmon.rs` (test monitor), `capture/control.rs` (held input, pointer give-back), `capture/agent.rs`
(PNG files, compare, OCR targets), `capture/watch.rs` (capture_ask, screen_wait until, record pause), `ai/mod.rs`
+ `ai/mcp.rs` (desktop_state, notifications, ai_wait, gates), `actions.rs` (window.set, palette.show query/submit,
config.set unquote), `palette.rs` (Ctrl+A, set_query, submit_ai).

## Tools (new or changed)

| Tool | Grant | What |
|---|---|---|
| `desktop_state` | – | windows with monitor, pid, at, size, floating/tiled, fullscreen; luneo UI (palette open/mode/query, panel, toasts, recording); palette AI (provider, idle/working/waiting, last request, steps, answer) |
| `notifications` | – | all notifications in full (app, title, body, actions, items); also a palette AI tool |
| `ai_wait` | – | waits (≤ 300 s, default 60) until the palette AI settled or waits for a confirmation; returns its summary |
| `palette_show` | – / yes for `>` | `query` prefill; `submit: true` sends a `<` AI request (mode all, no grant) or runs a `>` shell command like Enter (terminal) / Shift+Enter (`background: true`), the latter only with the agent grant |
| `capture_ask` | yes | grabs `output` / `window` / `region`, opens the palette on that output, sends `< prompt` with the image; `wait` returns the answer |
| `screen_record` | yes | `action: start | pause | resume | stop`, `file` (absolute .mp4, must not exist) |
| `screen_wait` | yes | `until: change | stable | text`; stable = < 400 differing px (2×2 sampled) for `quiet_ms` (700); text = tesseract regex, ~2 Hz |
| `screen_capture` | yes | `save` / `file` write the lossless full-resolution PNG (default `~/Pictures/Screenshots/agent-<stamp>-<id>.png`) |
| `screen_save`, `screen_compare` | yes | PNG of an image id; compare image/file against a reference (fuzz default 8 %), writes `…-diff.png` next to it (reference greyed, differences red) |
| `screen_ocr` | yes | image id (part), or `window`, or `output` (default focused). Falls back to `--psm 11` when tesseract's default finds nothing |
| `key_down`, `key_up`, `mouse_down`, `mouse_up`, `key_press hold_ms` | yes | held input; auto-release on grant end, kill switch, disconnect, user input and 30 s without a call |
| `exec` | yes | cmd, args, env, cwd, `workspace`, wait_window (default) ≤ `timeout` s; log in `$XDG_RUNTIME_DIR/luneo-agent/exec-N-<cmd>.log`; reports exit code + log tail if it ends without a window |
| `window_wait` | – | class (exact), title (regex), pid (process tree), new_only |
| `app_launch` | – | also returns pid and waits for the app's window (pid tree OR class) |
| `window_set` | – (reversible) | x, y, width, height, floating, fullscreen off/maximized/fullscreen; undo restores floating, fullscreen and the old geometry of floating windows; palette AI too |
| `clipboard_set` | yes | text ≤ 100 kB |
| `clipboard_read` | own grant | current text only; refuses empty, sensitive (password manager mime) and non-text |
| `test_monitor` | yes | `create` (width, height px, scale), `remove`, `status` |

Screenshots after an action (`screenshot: true`) default to where the action happened: the target window, the
output of the coordinates, the palette's output, the active window's monitor, else the last image's output.
`wait` uses the last image's output.

## Virtual test monitor (M9c)

Spike findings (2026-12-04):
- Hyprland's command socket takes `output create headless NAME` / `output remove NAME` at runtime; the output
  starts as 1920x1080 at scale 2 and is configured with `hl.monitor({ output, mode, position, scale })` (`eval`).
- Placed directly beside DP-2, the author's pointer left the right edge into it and DP-2's right hot corners turned off.
  With a gap (x = right edge of the layout + 2000) the user's pointer can't reach it, while the virtual pointer
  still can (motion to a point "on no monitor" is refused).
- Capture, `send_shortcut` to its windows, and the virtual pointer work there. One seat: a click moves the
  pointer and keyboard focus there.
- Adding an output centres the pointer on the focused monitor; removing one with windows does too (sometimes a
  moment later). Removing an output moves its workspaces (and windows) to another monitor.
- Idle cost of an empty headless output: not measurable.

Build:
- `test_monitor create`: one output `LUNEO-TEST`, mode `WxH@60`, gap placement; waits until mode and position
  applied (Hyprland applies them asynchronously), then puts the pointer back. Reply names the workspace.
- `exec workspace=N`: Hyprland starts the program via `hl.dsp.exec_cmd(cmd, { workspace = "N silent" })`, so its
  exec rule places the windows of that process tree there without switching. Hyprland's child isn't luneod's: a
  small script (`exec-N-<cmd>.sh`) writes its pid (`.pid`) and the exit code (`.exit`), handles cwd, env and the
  log; window wait matches the pid tree.
- Input on the test monitor is not paused by the user's work (2026-12-10, `control::on_test`): keys and text with a
  `window` there, pointer actions aimed there (coordinates mapped to global first) and releases of what is held
  there. They borrow the one pointer and the focus for a few ms, so they wait for a gap in the user's input
  (`when_quiet`: 200 ms without input, up to 30 s) instead of the 3 s pause; in the guest a click ran ~80 ms after
  the last of keys typed every 0.4 s. Input on the user's screens keeps the 3 s human pause. The pill then says
  "works on its test monitor" (accent, never "paused while you work"; introspect `.capture.control.on_test_monitor`,
  set by the agents' last action with a place).
- Pointer tools: before the action luneod notes the user's pointer position, focused window and monitor; 40 ms
  after it (the virtual pointer's events go out with the next flush) it focuses the window again and moves the
  pointer back. While a button is held there, the pointer stays until `mouse_up` or the auto-release.
- luneod draws nothing there: no background, no agent pill, no hot corners, no click ring (`App::user_output_names`).
- Removal: on `remove`, when the last grant ends (disconnect, kill switch, 30 min) and at luneod's start (crash
  leftover). Windows started there by `exec` are closed, other windows go to `special:luneo-test`. The pointer is
  put back (twice: right away and after 250 ms if it still sits where Hyprland warped it).

## Tests (live, 2026-12-04)

- M9a: desktop_state, notifications, notify_list data, config_set quotes, palette prefill + Ctrl+A (screenshot),
  submit + ai_wait (claude provider, 1.4 s), capture_ask on eDP-1 (palette opens there), record pause/resume with
  `file` (4.0 s recorded from 2 + 2 s), wait screenshot follows the last image.
- M9b: window_set with undo, exec (env/cwd/exit code/log, window by pid), window_wait, app_launch window,
  screen_wait text + stable (returned after the load ended, 3.8 s), key + mouse hold and auto-release on disconnect,
  umlauts, Ctrl+C, screen_save/compare, clipboard set/read and the sensitive refusal; a real `claude -p` task.
- M9c: create/exec/type/OCR/remove; foot probe with SGR mouse reports received click, held drag, drag and wheel at
  the right cells while the author's pointer (960,2040) and focus stayed unchanged after every step; keys to the test
  window went through during a simulated user input while mouse_move was refused; disconnect removed the monitor
  and closed its windows; a leftover was removed at start. `claude -p` task: python in foot on the test monitor,
  typed `6*7` by address, read 42, focus never touched (its OCR found nothing → `--psm 11` fallback added).
- Release build: the combined grant (`… see and control the desktop and read the clipboard`) shows in the palette,
  Esc declines, the agent gets `not allowed: the user declined`.
- 74 unit tests.

Measured (release, installed unit, after start): luneod 22.6–23.8 MB PSS (two runs), 0.0–0.4 idle wakeups/s, 0 % CPU.

## Deviations from the grilling (for the author)

- `palette_show submit` with a `>` shell command needs the agent grant (the author wanted `>` doable by agents; without
  the grant any MCP client could run shell commands). Other queries (power entries, confirmations) still return an
  error pointing to `key_press Return`.
- `exec` output goes to a log file under `$XDG_RUNTIME_DIR/luneo-agent/` (path in the reply; the tail comes back
  when the program ends without a window), not the journal: agents can read it, the journal stays clean.
- Screenshots include the cursor (no `cursor: false` option yet).
- `window_set` undo entries coalesce per window (`window.set:<addr>`): several sets in a row undo in one step.
- `capture_ask` images include the agent pill (it is on every user output while a grant exists).
- M9c had no grilling (the author away): the defaults above are Claude's; see SPEC open questions.

## M9d – agent principle (2026-12-04)

Decisions: SPEC 2026-12-04 (agent principle). Code: `ai/mcp.rs` (gate), `ai/mod.rs` + `ai/claude.rs` (palette AI),
`capture/control.rs` (pill, kill switch), `capture/testmon.rs` (per-agent monitors), `capture/preview.rs` +
`capture/wl.rs` (`stream`) + `app.rs` (xdg toplevel role `Preview`).

- Grant: every MCP tool that changes something needs the connection's one grant ("… wants to control the
  desktop"); free: `desktop_state`, `notifications`, `find_apps`, `ai_wait`, `window_wait` and read-only actions
  (`notify_list`). Under the grant irreversible actions run without asking (window_close, notify_invoke/reply,
  clipboard_clear) and `clipboard_read` needs no second grant. `system.logout|reboot|shutdown` still ask
  (`mcp::POWER`).
- Palette AI: submitting is the permission. API providers and claude-code (luneo MCP tools and Claude Code's own
  tools via `can_use_tool`) run without confirmations except POWER. Headless `luneo ask` still denies Claude
  Code's own tools (nobody sees them).
- Kill switch (`agent.stop`, Super+Ctrl+Esc, pill click): also cancels a running palette AI request
  ("stopped with the kill switch", Claude Code's process group gets SIGTERM) and removes every test monitor.
- Pill: each granted call shows "<agent> · <what>" (e.g. "types in foot", "starts cargo", "reads the clipboard")
  for 2 s on the monitor it touches (window's monitor, `output`, last image; test monitor actions show on the
  focused monitor); other pills keep their static text and are not redrawn (text-keyed redraw).
- Test monitors: one per connection, at most 4 (`LUNEO-TEST-1…4`, each 2000 px right of the previous right edge).
  Connection closed → 60 s grace; the next granted call of a connection with the same agent name adopts it.
  Kill switch / grant expiry → removed at once. Removal closes windows started by `exec` (pids also kept in
  `$XDG_RUNTIME_DIR/luneo-exec-pids`, so a restart's leftover cleanup closes them too) and floats other windows
  onto the user's focused workspace. On `configreloaded` (requery) luneod re-applies each monitor's rule.
- Preview: xdg toplevel (`app_id` luneo-preview, title "LUNEO-TEST-n · agent"), runtime window rule per title
  (float, pin – follows the open workspace, the author –, no_initial_focus, 480 px wide at the monitor's aspect, bottom right, stacked upwards). Picture from a
  persistent ext-image-copy-capture session: the compositor delivers the next frame only after the test monitor
  changed, at most every 200 ms; the full-size frame is kept and scaled on the CPU in one step to the window's
  physical size (area-weighted when shrinking, linear when enlarging; `agent::resample`, also used by `fit`) and
  uploaded as a pinned texture. Closing the window hides it and stops the stream; the pill then shows a "show test monitor" button
  (click there reopens, anywhere else stops).

Tests (live, debug build with autogrant; the author at the desk): read tools without grant; pill action text
("m9-test · audio volume"); test monitor + exec foot + typing seen live in the preview (0 frames over 5 s while
still); same agent adopted LUNEO-TEST-1 within the grace time, a second agent got LUNEO-TEST-2 (x 8720), previews
stacked; grace removal after 60 s closed exec windows and floated a foreign one to the user's workspace;
`hyprctl reload` → rule re-applied (x 5440 kept); preview closed → pill button; kill switch removed monitors in
grace too and cancelled a running `luneo ask` after 3 s; `luneo ask` closed a test window (irreversible) without a confirmation.
Release luneod 21.4 MB PSS after start.

Found: a toplevel has no output before it maps, so no preferred scale arrives and it never drew (seeded with the
focused output's scale); a new headless output reaches luneod's registry after Hyprland answers (stream start
retries ≤ 3 s); Hyprland sizes a floating toplevel without a buffer at its min size (size comes from the rule).

Accepted by the author on screen (2026-12-04, release build): real grant prompt, preview with live typing, closing it →
pill button → reopened, pill click stops. The author found the resized preview capped and blurry: frames were first shrunk
to 1280 px and box-filtered again with overlapping boxes → kept at full size and resampled once (fills any window
size, sharper).

## Recording feedback (2026-12-08)
From a demo-recording project (agents recording luneo with `screen:record`):
- luneo's overlays keep out of a running recording: the agent pill skips a monitor whose pill
  spot is recorded (it stays where every monitor is recorded: the user must see who has
  control), toasts move to another monitor or wait in the panel (`video::records`).
- The pill shows no absolute paths (`control::screen_text`: path words become file names;
  `app:run` reads "starts <program>").
- An agent's `app:exec` without workspace while another agent records the focused monitor opens
  on another monitor's workspace (or an empty one) and says so (`video::away_workspace`).
- Do not disturb holds item toasts too (agents "is done"/"needs you", system notices); urgent
  ones still show.
- Keys, typing and held keys for a test-monitor window go through its focus (send_shortcut lost
  characters, couldn't hold); the user's focus and pointer come back after the call, after
  key_up for held keys (`give_back`, `focus_for_keys`). `key_down`/`hold_ms` take `window`.
- Test-monitor windows get `no_dim` (runtime rule on `m[LUNEO-TEST-n]`): the focus effect greyed
  them, they never have the focus.
- `screen:record`: `action: "mark"` (`label`) sets cut marks (listed at stop, written to
  `<name>.marks.json`), `cursor: false` per recording.
- `app:exec` `wait_exit: true` waits for the end (≤ 600 s) and returns exit code + output tail.
- `sequence` steps take `"as": "name"` (first window address of the result) and use `$name` in
  later string parameters.
- Open: the test monitor's frame rate (reported 35–60 Hz on the real session, steady 60 in the
  guest): measure on the author's session.
