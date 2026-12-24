# M11d – agent awareness (2026-12-05)

Running Claude Code sessions in the panel, with toasts when they need the user or are done
(`crates/luneod/src/agents.rs`).

## Detection (research)

- Claude Code (2.1.x) writes `~/.claude/sessions/<pid>.json` per running process: `pid`,
  `sessionId`, `cwd`, `name` ("luneo-70"), `kind` (interactive / bg / daemon …), `procStart`
  (field 22 of /proc/<pid>/stat), `status` (`busy`, `shell`, `waiting`, `idle`) and
  `statusUpdatedAt` (ms). It writes only when the status changes (no heartbeat), so an inotify
  watch on the directory costs nothing idle. The `.key` files beside them are not read.
- Rejected: terminal titles (Claude Code puts the session summary there, no state), the transcript
  JSONL (large, needs interpretation), hooks in `~/.claude/settings.json` (documented, but changes
  the author's Claude configuration; the author chose the status files). The format is internal: unknown fields
  are ignored, a missing directory means no sessions.
- No other agent (opencode, codex, gemini, aider …) is installed; they would get their own reader.

## Behaviour

- A session counts when its pid is alive with the same start time (pids are reused) and its kind
  is interactive. Its window: walk up the process tree until a Hyprland client's pid.
- Phases: busy/shell → working, waiting → needs you (warn colour), idle → done.
- Panel: block "Agents" at the top of the right column (needs-you first, then working, then done;
  name, "Claude Code · dir", phase · since). Click or Enter jumps to the terminal. Keyboard: Right
  from the main area lands on the first session; Down leaves to the feed; Up from the top of the
  feed comes back.
- Toasts (`[app.agents]`, Setup → Features → Agent sessions): "<name> needs you" on → waiting, "<name> is done"
  on working → idle, only when the session's window isn't focused; one item per session (replaced),
  removed when the session works again or ends. Sound: luneo's notification sound unless
  `agents.sound`, `notify.sound` is off or do-not-disturb is on.

Checks: `luneo --json introspect | jq .agents`; `panel.snapshot` (dash) shows the block.
