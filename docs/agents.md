# Agents and the MCP server

luneo lets AI agents see and drive the desktop, always visibly and with a kill switch. The panel
runs Claude Code sessions (state, questions with Allow/Deny, reply, diff), the panel search takes
AI requests after `<`, and `luneo mcp` serves the desktop to any MCP client. Setting up an AI
provider: [guide.md](guide.md#ai-providers).

## The MCP server
MCP server for agents: about 20 grouped tools (`audio`, `window`, `screen`, `mouse` …), each with
an `op` field (`group:op` names one, e.g. `window:focus`), covering all actions except `ai.*`, plus
`desktop_state` and `test_monitor`. `luneo mcp --profile core` offers the smaller set the panel AI
uses (no input, test or panel tools). Without a grant an agent reads the desktop's structure
(`desktop_state`: monitors, workspaces, app names, window places; no titles); the first call that
needs more asks in the panel for one grant per connection (declined after 60 s), after that only
logout, reboot and shutdown ask again. Reversible changes go to the undo journal:
```
claude mcp add -s user luneo -- luneo mcp
claude mcp add -s user luneo-test -- luneo mcp --scope testmonitor
```

### Limited access (B-187)
A grant covers one scope:
- `read`: look only (screenshots, OCR, waits, accessibility, window titles, clipboard,
  notifications); no input, no changes.
- `testmonitor`: only the agent's own invisible test monitor: `test_monitor`, `screen` with
  `output=<its name>`, `app:exec` with `workspace=<its name>`, mouse and keys there (keys with
  `output`). Nothing of the user's screens, settings, devices, clipboard or notifications.
- `app:<app id>`: the windows of one app (new windows and dialogs of its process tree too):
  screenshots of them (`window=`), clicks inside them, keys while one of them has the focus or is
  named, `window:focus`, `ui` on them. Monitor captures and everything else are refused.
- `window:<address>`: one window and its floating dialogs, like `app`.
- `desktop`: everything (as before B-187).

`luneo mcp --scope <scope>` in the registration is what the dialog proposes; without it the dialog
proposes the narrowest scope the first call needs (a look: `read`, `test_monitor`: `testmonitor`,
anything else: `desktop`). Tab in the dialog picks a narrower one (desktop › testmonitor › read),
never a wider one. `access:request` (`scope`, `app`, `window`) asks for another scope later; a
connection that has a grant gets yes or no (Esc keeps what it has); without `scope` it tells the
current access, which also heads `desktop_state`. A refused call says why and points to
`access:request`. desktop_state and the change line only show the windows the scope covers.
`[agents] max_test_monitors` (default 4) limits test monitors at once.

Ctrl+R in the dialog remembers a `read`, `testmonitor`, `app` or `window` grant (never `desktop`)
for the program behind the connection, as the kernel names its executable (a version directory
such as `…/versions/2.1.3` counts as `…/versions/*`, so updates keep it), in that program's working
directory: its next connections there get it without asking, unless they ask for more. Setup →
Agents lists them with their last use; Del revokes one (running connections keep it until they end;
the kill switch ends them). One unused for 30 days is forgotten. Stored in
`$XDG_STATE_HOME/luneo/agent-grants.json`.

Visibility: the pill on the user's monitors names only agents whose grant sees or acts there
(`read`, `app`, `window`, `desktop`). An agent with only `testmonitor` gets no pill; the panel's
agents column shows each session's grant ("luneo: test monitor", "luneo: reads screen" …, matched by
the agent's process), and Super+Ctrl+Esc ends its grant too.

Protocol details (MCP 2025-11-25, older versions negotiated):
- Every action is offered or named in `NOT_OFFERED` (crates/luneod/src/ai/surface.rs) with its
  reason; a test fails on a new action left out. The tool list has a byte budget test (full and
  core profile): it is in every agent's context, or loaded per tool by clients with tool search.
- Tools carry annotations (`readOnlyHint`, `destructiveHint`, `openWorldHint`). Read-only as a
  whole: `desktop_state`, `screen` (capture, zoom, ocr, wait, contact_sheet), `ui` (tree, find) and
  `debug`; files and recordings are in `screen_file`, element actions in `ui_edit` (B-186; the old
  `screen:record`, `ui:act` … still work).
- Calls of one client run side by side on one luneod connection (the grant belongs to it).
  `notifications/cancelled` drops a question still waiting for the user and stops waits and
  sequences (`mcp.cancel`); calls that sent a `progressToken` get `notifications/progress` every 5 s.
- The tool list is cached in `~/.cache/luneo/mcp-tools-<profile>[-guest].json`: a client that
  starts while luneod is down (a restart, no guest yet) still gets its tools, and
  `notifications/tools/list_changed` follows when luneod's list differs.
- Each reply starts with `[since your last call: …]` when windows opened, closed, moved,
  minimized or the focus changed since the client's previous reply (after `desktop_state`: from
  there), so an agent often needs no screenshot to see what its click did.

## Seeing the screen
Agents see the screen through MCP: `screen:capture` (monitor, all, a window by address – also on
hidden workspaces – or a region), `screen:zoom` (a part of an earlier image at full resolution)
and `screen:ocr`. Images go out as JPEG with the long edge `[agents] image_px` (default 1568,
Setup → Assistants → Agents; `max_px` per capture), the check picture of input calls with
`screenshot: true` with `action_image_px` (default 1024: ~870 instead of ~2050 tokens at 16:10);
`screen:zoom` always uses `image_px`. The full-resolution copy
stays in `$XDG_RUNTIME_DIR/luneo-agent/` (last 8). Over time: `screen:wait` (returns when a
window/region/monitor changes, ≤ 120 s), `screen:contact_sheet` (up to 4x4 timestamped frames
over ≤ 120 s in one image; with `background: true` it keeps taking them while the agent acts and
`sheet: N` collects the picture) and `screen_file:record` (start/stop a recording file, ≤ 5 min, prefix
`luneo-agent-`, stopped by the kill switch; never with the webcam). `screen_file:annotate` draws arrows,
boxes, text, numbered markers, pixelation, highlights and a crop onto a screenshot (image id) or
file without a window and returns the result; `open: true` opens it in the editor with the
objects still editable.

## Acting like a person at the desk
Agents also act like a person at the desk: `mouse:click`, `mouse:move`, `mouse:drag`,
`mouse:scroll` (coordinates in pixels of the newest screenshot, window-relative or global),
`keyboard:press` and `keyboard:type` (to the focused window through a virtual keyboard, any character, or
to a window by address, which gets the focus first) and `keyboard:wait`;
each can return a screenshot afterwards. An external agent's first call that needs a grant asks
in the panel ("… wants to control the desktop", or the scope it asked for, see Limited access);
a `desktop` grant covers everything (also closing windows, notification actions and reading the
clipboard). A grant ends with the connection or after 30 minutes unused. While a grant on the user's monitors exists (not
`testmonitor`, see Limited access), a pill on every monitor names
the agent and shows each action for ~2 s on the monitor it touches (click: stop), agent clicks
show a short ring, and real mouse/keyboard input pauses the agent until 3 s after the user's last
input. Super+Ctrl+Esc (`luneo agent stop`) ends every grant (those connections can't ask again)
and a running panel AI request. No access at all while the screen is locked, a polkit dialog
or a luneo confirmation is open. The panel's own AI runs without confirmations once the
request is submitted (except logout, reboot, shutdown); it gets the screen tools but not the
input tools (the panel holds the keyboard).

## Testing programs
For testing their own programs, agents get more (details in [m9-agent-tools.md](m9-agent-tools.md)): `app:exec`
(command, args, env, cwd; waits for the program's window, logs to
`$XDG_RUNTIME_DIR/luneo-agent/`), `window:wait`, `window:set` (position, size, floating,
fullscreen; undoable), `screen:wait` until a change, stillness or a text (OCR), held keys and
buttons (`keyboard:down`/`keyboard:up`, `mouse:down`/`mouse:up`, `hold_ms`; released when the user takes
over, the connection ends or after 30 s), lossless PNG files and `screen_file:compare` with a diff
image, `clipboard:set` and `clipboard:read` (never password-manager entries). `test_monitor`
creates a virtual monitor of the agent's own (up to 4, `LUNEO-TEST-n`) that the user watches in a
small preview window: programs started there with `exec workspace=…` can be typed into by window
address while the user keeps working; after a mouse action there the pointer and focus go back
to the user. It goes when the user ends the grant, or 60 s after the connection closed (a new
connection of the same agent takes it over); windows the agent didn't start come to the user's
workspace. `desktop_state` also shows luneo's own panel and toasts and the panel
AI's state; `panel:ask` and `panel:show` (`query`, `submit`; a `>` command only with the grant) drive the panel visibly,
`panel:ai_wait` returns its answer.

## Agent lanes (B-196)
Type `agent <task>` (or `agent: <task>`) in the palette to hand a task to Claude Code in a lane
of its own. Where it works:

- `agent <project>: <task>`: that project (a direct subfolder of `[agents] project_root`, default
  `~/projects`); Enter starts at once.
- `agent aufgabe: <task>` (or `task:`): a task folder `<tasks_root>/<date>-<words>` (`[agents]
  tasks_root`, default `~/tasks`), no project; Enter starts at once.
- `agent new project <name>: <task>` (or `neues Projekt <name>`): the folder is made and `git init` runs.
- Anything else is a guess (a project named somewhere in the task, the longest name first; else the
  project of the focused window, only below the project root; else a task folder): Enter first asks
  where, with the guess selected, and a second Enter starts it. Tab lists the places in every case.

Claude Code runs headless (`claude -p`) in that folder with the user's own Claude Code setup and
luneo's MCP server with scope `testmonitor`: starting the lane was the permission for that, so
no grant dialog appears; `access:request` still asks for more. One lane works in a folder at a
time: a second task for the same folder waits in the queue and starts once the first is done.
At most `[agents] max_test_monitors` (4) lanes are open.

The panel's Agents column shows the lanes above the user's own Claude Code sessions: project,
task, state, the current step or question, its test monitor, tokens and cost (as Claude Code
reports them). Claude Code's permission questions wait on the card (Allow / Deny; a toast and
sound as for sessions; Always allows it for the rest of this lane only, as Claude Code proposes the
rule), Pause ends the process (Resume continues the session), Close removes the lane (a lane with a
result asks for a second click). Lanes are kept in `$XDG_STATE_HOME/luneo/lanes.json`; a luneod restart ends their
processes and they come back paused. Actions `lane.start|pause|close|resume|answer|reply`
(CLI `luneo run …`, not offered to agents), state in `luneo --json introspect | jq .lanes`.

Questions and review (step 3): when Claude Code asks (AskUserQuestion), the card and the start
page show the question with its options as buttons (several to pick: the options toggle, Send
answers); `@<lane> text` in the palette answers in the user's own words, a question at a time,
Deny refuses them all. When a lane is done, luneod works out what it changed: in a git repository
the commits since the lane started (HEAD at its first start) and the diff against it, new files
counted; elsewhere the files changed since the lane was made. The card shows the summary
("2 commits · 5 files, +120 −8"), the start page the commits or files under "X is done." Done
closes the lane, Hand back puts `@<lane> ` into the palette: the text goes to the lane as its next
message and it works on; Diff opens the log and diff in a terminal (`less` if installed). The start
page's lead is the oldest question; results and failures come after all questions, and a new
question replaces a result on display.

## Reading window contents (AT-SPI)
Agents read window contents through AT-SPI instead of pixels where apps support it:
`ui:tree` returns the visible accessibility tree as indented lines with refs
(`- button "Send" [focused] ref=e12`, fields with their value, text of paragraphs; a ref loads a
subtree), `ui:find` searches it by role, name or text, and `ui_edit:act` uses an element
without the mouse: its action (press, toggle …), focus, scroll into view, set or insert text,
set a value, select. Text, value, selection and checked-state changes go into the undo journal
(not for password fields). Refs also work in the mouse tools (`ref` instead of x, y: the element's
centre). Acted-on elements get a short frame. Windows without a tree (foot, games) get OCR text
lines with window-relative boxes. luneod switches `toolkit-accessibility` on once (gsettings) so
Chromium and Electron start with their bridge, which stays dormant until an agent reads; the
AT-SPI client runs in its own thread, started on the first call.
