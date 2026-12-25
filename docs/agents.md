# Agents and the MCP server

luneo lets AI agents see and drive the desktop, always visibly and with a kill switch. luneo
accompanies coding-agent sessions (who works, who waits, jump in), the panel search takes
AI requests after `<`, and `luneo mcp` serves the desktop to any MCP client. Setting up an AI
provider: [guide.md](guide.md#providers).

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

**The shell counts too.** A `luneo` command an agent runs in its shell (`luneo run …`, `luneo introspect`,
`luneo journal`) is treated like its MCP connection: actions need the grant the user gave that agent over MCP, with
its scope; without one, `introspect` and `state` give the structure only (no titles, session texts, config) and
`journal`, `undo`, `subscribe` and `reload` are refused. No second question: the MCP grant of the same agent covers
its shell, and it ends with it. Calls that ask each time (logout, key binds …) work only as MCP tools. A test
desktop (`scripts/wm-guest.sh`) stays open. luneo-wm shows its private protocol `luneo_wm_v1` (window titles, binds,
window requests) only to luneod; `luneo-wm msg` works in a test desktop only.

### The approval popup (B-215)
Every question luneo asks an agent's user comes as one popup, centred on the active monitor and
holding the keyboard: who asks, the question, a box with project, reason and what the grant
allows, what luneo itself sees of the asking program (name, pid, working folder), then Allow
(Enter), Deny (Esc) and Not now (N). Several questions queue ("1 of 2").

- No question without a purpose: `access:request` takes `project` and `reason` (one short
  sentence). Without them the agent hears `not asked: …` at once and nothing shows. The purpose
  is kept for the connection, so a later call that asks (power, autostart, binds …) shows it too;
  such a call may carry its own `reason`.
- Not now: the agent hears `postponed … decides at HH:MM` at once and keeps working. The question
  comes back after 5 minutes, as often as needed, until the connection ends; the frame shows
  "n questions waiting" (a click brings them back now). Allowed later, the grant applies to the
  connection; a postponed call passes the next time the agent sends it unchanged.
- No answer within 60 s counts as Not now (the agent hears `postponed (no answer within 60 s)`).
- Significant questions (the whole desktop, logout/reboot/shutdown/restart, calls that install
  what runs later) have an accent frame and a band naming why; Allow must be held (Enter or the
  button, 1 s).
- While a question is open, agents' input and screenshots are refused.
- luneo's own questions use the same popup, without Not now: what can't be undone in the panel,
  deletions in Setup, screen sharing and remote control (docs/w7-luneo-wm.md), pairings (Bluetooth,
  Moonlight's PIN). A yes in the first 300 ms after a question appeared doesn't count, and a key
  held down from before neither answers it nor reaches what is behind it afterwards.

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
never a wider one. `access:request` (`scope`, `app`, `window`, `project`, `reason`) asks for another scope later; a
connection that has a grant gets yes or no (Esc keeps what it has); without `scope` it tells the
current access, which also heads `desktop_state`. A refused call says why and points to
`access:request`. desktop_state and the change line only show the windows the scope covers.
`[app.access] max_test_monitors` (default 4) limits test monitors at once.

Ctrl+R in the dialog remembers a `read`, `testmonitor`, `app` or `window` grant (never `desktop`)
for the program behind the connection, as the kernel names its executable (a version directory
such as `…/versions/2.1.3` counts as `…/versions/*`, so updates keep it), in that program's working
directory: its next connections there get it without asking, unless they ask for more. Setup → Features →
Desktop access lists them with their last use; Enter twice revokes one (running connections keep it until they end;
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
and `screen:ocr`. Images go out as JPEG with the long edge `[app.access] image_px` (default 1568,
Setup → Features → Desktop access; `max_px` per capture), the check picture of input calls with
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
picture-in-picture once a window is there, on the monitor of the agent's terminal, with the session's status dot
(drawn by luneo-wm at the test monitor's frame rate; `[app.access] preview`, default on; corner and width as
app PiPs; its × hides it, a click or "Larger" opens the larger mirror, closing the mirror brings it back) (a test monitor
nothing shows, no picture, capture or input for 2 s, gets frame callbacks about once a second; a screenshot or
input brings the full rate back at once and waits up to 50 ms for the apps' current picture). Programs there
are silent: each test monitor has its own sink (never in the output list) that their streams are pinned to; the
PiP's speaker button plays it on the default output, a recording of the test monitor always takes its sound;
fullscreen requests there are granted at the test monitor's size; X11 programs started there get the test monitor's
own X display (an Xwayland of its own, started by the first of them and ended with the test monitor), so they show
there too and never on the person's screens. Typing on a test monitor uses a keymap that stays the same for ASCII,
Latin-1 and € (X apps apply a new keymap a moment late and lost the keys right after it). Programs started there
with `exec workspace=…` can be typed into by window address while the user keeps working; after a mouse action
there the pointer and focus go back to the user. It goes when the user ends the grant, or 60 s after the connection
closed (a new connection of the same agent takes it over); windows the agent didn't start come to the user's
workspace. `desktop_state` also shows luneo's own panel and toasts and the panel AI's state; `panel:ask` and
`panel:show` (`query`, `submit`; a `>` command only with the grant) drive the panel visibly, `panel:ai_wait`
returns its answer.

## Events instead of polling (B-191)
`event:wait` answers with the first matching event (default 60 s, at most 30 min; clients that send a
progressToken get progress notifications meanwhile): `notification` (`app`, `text`: regexes on the app name and
on summary + body), `window` (`change` opened / closed / title; `app` on the class, `text` on the title, `pid`),
`process` (a `pid` ends: with its exit code when `app:exec` started it, otherwise only that it ended; one that has
already ended answers at once) and `state` (`cond` as in `luneo wait`: `PATH OP VALUE` on the introspect state,
checked four times a second; one that holds already answers at once).
`luneo events [kind …]` follows them as one JSON line each, for example under Claude Code's Monitor tool. Texts,
titles and state values need read access (`read` or `desktop`); without it an agent gets the structure (kind, app,
address, pid). `luneo events` run under a coding agent (any ancestor process: claude, opencode, agy, codex, pi) asks
the user once for read access and sends the structure until then. Run by the user, outside an agent, it sends
everything. luneo watches nothing while nobody waits or follows.

## Agent views: asking the user something (B-222)
A coding agent can show the user a small window instead of a wall of text: which of three drafts, which of twelve findings, what
name. It describes blocks, luneo draws them in the user's theme and keeps the answer until the agent fetches it.

- `view:ask {title, blocks}` returns the view's number at once. 1–4 blocks, answered together with one Send:
  `{"type": "choice", "question", "options": [{"label", "detail", "image", "open"}]}` (one of 2–6; `image`: absolute path of a png,
  jpg or svg, or of a short video (mp4, webm, mov, mkv, gif: without sound, over and over, while it is in sight; needs ffmpeg), shown side by side and large on demand; `open`: an http(s) address or the absolute path of an HTML file, a button
  opens it in the browser, for a mockup to try), `{"type": "list", "question", "items": [{"label", "detail", "tag",
  "ticked"}]}` (any of up to 50), `{"type": "text", "question", "hint"}`,
  `{"type": "picture", "question", "pictures": [{"image", "label", "detail", "open"}]}` (one large, or two side by side as before and
  after; only to look at, a choice or text below asks about it). No HTML inside the window: an agent renders a mockup to a picture. Below them there is always a line for a note; a note
  alone is an answer too ("none of these, rather …").
- `view:answer {view, timeout}` waits (default 45 s, at most a week; some clients end a tool call after a minute) and returns
  `state`: `answered` with `answers` in the order of the blocks (`picked` + `number`, `ticked` + `not_ticked`, `text`, `shown`) and
  `note`; `dismissed`; or `open`: not answered yet, call again or do something else first.
- `view:withdraw {view}` takes it back. One open view per session; it ends with the session. A restart of luneod keeps it.
- Without MCP: `luneo view FILE|-` asks and waits for the answer (exit 0 answered, 4 dismissed, 5 still open), `--no-wait`,
  `luneo view answer N`, `luneo view withdraw N`.

The user may answer hours later, and luneo never types into a session: what wakes the agent is its own waiting call. So every
`view:ask` tells it to leave one in the background, `view:answer` with a long timeout or `luneo view answer N --wait`. Both outlast a restart of
luneod. An agent that can't do that is told to ask the user for a word, and luneo shows the user a toast when an answer lies there unfetched.

No grant is asked: a view reads and changes nothing. So it is only for coding agents luneo knows by their process (Claude
Code, opencode, agy, Codex, Pi), run by the user, and luneo writes above every view whose it is. The window opens
at once over the terminal the agent runs in; working in another window, the user keeps the keyboard there, and keys typed on
while it appears are not taken as an answer. While no monitor shows the terminal (or the panel is open) a toast and the session's waiting dot
say so, and the window opens when the terminal is back on screen; a click on the toast brings both to the front. Esc puts it off
and keeps what was filled in, the session's entry opens it again. If the agent's
turn is over before it has fetched the answer, luneo says so and leads to the session: it never types there itself. Never
ask for passwords or permissions in a view. The user switches views off in Setup → Features → Agent sessions.

## Coding-agent sessions (B-189)
Two switches in Setup → Features: **Agent sessions** (this section) and **Desktop access** (everything above: MCP). What the
sessions do is read by a service of its own, `luneo-lookout`; luneod gets the finished list and adds the terminal's window,
the dots, the toasts and the way in.

luneo accompanies coding agents, it doesn't run them: the sessions run in the user's terminals,
luneo shows what they do and brings the one that waits to the front. Questions are answered in
the session's own terminal; luneo has no answer buttons (except for the views above, which the agent asked for). Every
agent is shown the same way, whatever it writes itself: project, agent and model ("Claude Code · Opus 5.6"), state, the step
under one name for each kind of tool (Shell, Read, Edit …), the last text, context, branch. Before the first prompt a
session is "ready" and shows the model it starts with, where the agent tells it. Detected today: Claude Code (its
`~/.claude/sessions/<pid>.json`, the transcript for the current step) and agy, the Antigravity CLI
(no hooks needed: the `agy` process holds its conversation open, luneo reads its state read-only
from `~/.gemini/antigravity-cli` – working, waiting for an approval, done – and the current tool
call from its transcript) and opencode (luneo listens to the events of opencode's background
service, whose address is in `$XDG_STATE_HOME/opencode/service.json`: working, waiting for a
permission or a question, done), Codex and Pi (a tool that asks: menu, question …; Pi has no permissions). A terminal running an agent wears the icon
the agent installed (e.g. `antigravity`), else luneo's own mark.

- Panel: the waiting sessions stand under "Needs you", above the notifications (Enter or a click
  jumps in).
- Frame: a pill with one dot per session (the theme's warning colour: waits, ok colour: works,
  text colour: done), waiting ones first; its border takes the warning colour while one waits.
  A click opens the Agents window.
- Toast and sound when a session starts waiting or is done (`[app.agents] toast_waiting`,
  `toast_done`, `sound`), unless its terminal has the focus.
- Agents window (`luneo-agents`; search "agents", or the frame's dots): running sessions (waiting first) and the
  ones that ended today (since luneod started); the preview shows state, folder, start, context,
  branch, the current step, the last text and a picture of the session's test monitor, new every second (a click opens
  the live mirror).
  Enter jumps into the terminal; Tab: watch its test monitor (the mirror, click or type to take
  over), open its folder, a new session there.
- New session: `claude <project>` (or `opencode`, `agy`, `codex`) in the search opens the user's
  terminal in that project (a direct subfolder of `[app.agents] project_root`, default `~/projects`)
  with the agent running. Actions `session.new`, `session.jump`, `session.mirror` (not offered to
  agents).
- A session's test monitor is found through the process tree: the MCP client that owns it runs
  below the session's process.

Earlier versions had agent lanes (B-196, headless Claude Code with Allow/Deny and answers in the
panel) and a Claude Code PermissionRequest hook; both are gone. luneod removes its old hook entry
from `~/.claude/settings.json` at start.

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
