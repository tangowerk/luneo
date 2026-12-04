# M9 – MCP polish, agent test tools, virtual test monitor

Decisions: SPEC 2026-12-03 (M9 grilling) and 2026-12-04 (M9c, provisional). Built in one session (M9a–c) while
KC was away; Claude tested everything live against a debug luneod with `LUNEO_AGENT_AUTOGRANT=1` and the real grant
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
- Placed directly beside DP-2, KC's pointer left the right edge into it and DP-2's right hot corners turned off.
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
- Keys and text with `window` on a test-monitor window are not paused while the user types (they don't touch the
  user's focus); everything else keeps the 3 s human pause.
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
  the right cells while KC's pointer (960,2040) and focus stayed unchanged after every step; keys to the test
  window went through during a simulated user input while mouse_move was refused; disconnect removed the monitor
  and closed its windows; a leftover was removed at start. `claude -p` task: python in foot on the test monitor,
  typed `6*7` by address, read 42, focus never touched (its OCR found nothing → `--psm 11` fallback added).
- Release build: the combined grant (`… see and control the desktop and read the clipboard`) shows in the palette,
  Esc declines, the agent gets `not allowed: the user declined`.
- 74 unit tests.

Measured (release, installed unit, after start): luneod 22.6–23.8 MB PSS (two runs), 0.0–0.4 idle wakeups/s, 0 % CPU.

## Deviations from the grilling (for KC)

- `palette_show submit` with a `>` shell command needs the agent grant (KC wanted `>` doable by agents; without
  the grant any MCP client could run shell commands). Other queries (power entries, confirmations) still return an
  error pointing to `key_press Return`.
- `exec` output goes to a log file under `$XDG_RUNTIME_DIR/luneo-agent/` (path in the reply; the tail comes back
  when the program ends without a window), not the journal: agents can read it, the journal stays clean.
- Screenshots include the cursor (no `cursor: false` option yet).
- `window_set` undo entries coalesce per window (`window.set:<addr>`): several sets in a row undo in one step.
- `capture_ask` images include the agent pill (it is on every user output while a grant exists).
- M9c had no grilling (KC away): the defaults above are Claude's; see SPEC open questions.
