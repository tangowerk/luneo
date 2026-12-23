# M5c: Claude via subscription and the MCP server (2026-12-02)

Anthropic doesn't allow third-party apps to use Claude subscription credentials; running the
unmodified Claude Code CLI signed in with the user's own subscription is fine. M5c therefore
adds a provider type that runs `claude -p`, and luneo's side of it: an MCP server that any
agent can use.

## Pieces
- **`luneo mcp`** (`crates/luneo/src/mcp.rs`): MCP over stdio (JSON-RPC, one message per line),
  a thin proxy. `tools/list` → IPC `mcp.tools`, `tools/call` → IPC `mcp.call`; reconnects once
  if luneod restarted. `LUNEO_SESSION` (set by the provider) ties calls to a palette request;
  the client name from `initialize` is the agent's name.
- **luneod side** (`ai/mcp.rs`): tools are every action except `ai.*` and `palette.type`
  (it could press Enter on the agent's own confirmation), plus `desktop_state` and `find_apps`.
  Calls of the palette's own request join its undo group and show as steps; irreversible ones
  wait in the palette. External agents: one journal entry per call with `origin` = agent name;
  irreversible calls open the palette in a confirm view ("asked by …"), auto-declined after
  60 s, the palette closes after the answer; if the user is in their own conversation the call
  is declined ("busy"). IPC replies can now be deferred (`ipc::reply`).
- **Provider `claude-code`** (`ai/claude.rs`): one process per request, stream-json in and out,
  `--resume <session>` for follow-ups. Isolated: own system prompt, `--setting-sources ""`,
  `--strict-mcp-config` with luneo only, no slash commands, `ENABLE_TOOL_SEARCH=false`, cwd
  `$HOME`. Not `--bare` (bare never reads the OAuth login). Permissions: `default` mode with
  Read/Grep/Glob/WebSearch/WebFetch and `mcp__luneo` allowed; every other tool use arrives as
  a `can_use_tool` control request and is asked in the palette (headless `luneo ask`: denied).
  Auto mode was tried first and dropped: it let `rm -rf` and `sudo pacman -S` through without a
  question when the user had asked for them. stdout is a calloop source; Esc sends SIGTERM to
  the process group; children are reaped through pidfds and start with an empty signal mask.
- **Confirmations** (`ai/mod.rs`): `Pending` has kinds (API tool calls, MCP calls, Claude
  Code permissions) and a queue. Steps of Claude Code's changing tools (Bash, Write, Edit) are
  marked "not undoable"; undo reverts only luneo's part of a request.
- **AI view** (`palette.rs`): wheel and PgUp/PgDn scrolling (the view holds still while output
  grows; Home/End jump), Ctrl+F search with highlighted hits (Enter/↓ next, ↑ previous),
  Ctrl+C copies the last answer, up to 30 turns kept. Pointer axis events reach the palette
  (`Input::Scroll`).

## Results
- 10 test phrases (`scripts/ai-phrases.sh`, dry run) with Opus/low: 9/10 (the private Chrome
  window doesn't move to an empty workspace), 1.6–3.4 s per request.
- Time to first output 1.0–1.7 s (`LUNEO_AI_DEBUG=1` logs it).
- luneod after requests: 19.2 MB PSS, 4 threads, no children left, 0 context switches over
  15 s idle.
- The author on screen: permission deny/allow, irreversible window close, undo, follow-up, Esc
  cancel, external agent confirmation, scrolling and search all fine.
