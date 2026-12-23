//! Provider type `claude-code`: runs the local Claude Code CLI, signed in with the user's own
//! subscription (third-party apps may not use subscription credentials themselves).
//!
//! One `claude -p` process per request (stream-json in and out); a follow-up resumes the same
//! Claude Code session with `--resume`. Claude Code is isolated from the user's setup (own system
//! prompt, no settings, CLAUDE.md, plugins or other MCP servers) but keeps its tools, Bash
//! included. luneo's actions come in through `luneo mcp` (stdio, started by Claude Code with
//! `LUNEO_SESSION`), so they run in luneod with the request's undo group and confirmations.
//! Permissions: reading tools run freely ([`FREE_TOOLS`]); any other tool use arrives here as a
//! `can_use_tool` control request (the request was the permission; headless: denied).
//!
//! A thread reads the process' stdout; cancelling kills its process group.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::mind::{Mind, Provider, Session};
use crate::{Ev, emit, prompt};

pub const KIND: &str = "claude-code";
/// Claude Code's tools that run without asking (reading and searching only); every other one
/// (Bash, Write, Edit …) arrives as a control request. Auto mode let `sudo pacman -S` and `rm -rf`
/// through without a question when the user had asked for them, so it isn't used.
const FREE_TOOLS: &[&str] = &["Read", "Grep", "Glob", "WebSearch"];
/// Claude Code's built-in tools the panel AI gets (no agents, todo lists, notebooks, plan mode).
const BUILTIN_TOOLS: &str = "Bash,Read,Edit,Write,Glob,Grep,WebSearch,WebFetch";
/// A conversation's process ends after this long without a question (the warm spare stays).
const IDLE_END: Duration = Duration::from_secs(600);
/// The MCP server's name in Claude Code (tools appear as `mcp__luneo__<tool>`).
const SERVER: &str = "luneo";
const MCP_PREFIX: &str = "mcp__luneo__";

pub struct Run {
    pub seq: u64,
    /// The session it serves (its `LUNEO_SESSION`).
    pub session: u64,
    child: Child,
    stdin: Option<ChildStdin>,
    /// tool_use id → step index in the current turn.
    steps: HashMap<String, usize>,
    /// No question is open.
    result: bool,
    /// Of the question, or since when it waits.
    since: Instant,
}

/// Claude Code's tools that change something outside luneo's journal.
fn changes(tool: &str) -> bool {
    matches!(tool, "Bash" | "Write" | "Edit" | "NotebookEdit")
}

/// Internal tools that are not worth a step line.
fn hidden(tool: &str) -> bool {
    tool.starts_with(MCP_PREFIX) || matches!(tool, "ToolSearch" | "TodoWrite")
}

fn tilde(p: &str) -> String {
    match std::env::var("HOME") {
        Ok(h) if !h.is_empty() && p.starts_with(&h) => format!("~{}", &p[h.len()..]),
        _ => p.to_string(),
    }
}

/// One line for a tool use, e.g. `$ pacman -Qu` or `Read ~/.config/hypr/hyprland.lua`.
pub fn describe(tool: &str, input: &Json) -> String {
    let s = |k: &str| input[k].as_str().unwrap_or("").to_string();
    let d = match tool {
        "Bash" => format!("$ {}", s("command")),
        "Read" | "Write" | "Edit" | "NotebookEdit" => format!("{tool} {}", tilde(&s("file_path"))),
        "Glob" | "Grep" => format!("{tool} {}", s("pattern")),
        "WebSearch" => format!("search: {}", s("query")),
        "WebFetch" => format!("fetch {}", s("url")),
        _ => tool.to_string(),
    };
    let line = d.lines().next().unwrap_or("").to_string();
    let more = d.lines().nth(1).is_some();
    let mut out: String = line.chars().take(160).collect();
    if more || line.chars().count() > 160 {
        out.push('…');
    }
    out
}

/// `name` from PATH or ~/.local/bin (a systemd user service may have a short PATH).
pub fn find_command(name: &str) -> PathBuf {
    if name.contains('/') {
        return PathBuf::from(name);
    }
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(h) = std::env::var_os("HOME") {
        dirs.push(Path::new(&h).join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(name))
}

/// A started Claude Code that waits for the first message of the next conversation (the AI stays warm: KC 2026-12-05).
/// Its session id is reserved when it starts.
pub struct Spare {
    run: Run,
    /// Provider name, command, model and effort it was started with.
    key: String,
    /// Starts that died young in a row (stops retrying after a few).
    failures: u8,
}

fn spare_key(name: &str, p: &Provider) -> String {
    format!("{name}|{}|{}|{}", p.command.as_deref().unwrap_or("claude"), p.model, p.effort.as_deref().unwrap_or(""))
}

/// Ends a process: SIGTERM to its group.
fn end_run(mut r: Run) {
    r.stdin = None;
    let pid = r.child.id();
    // SAFETY: plain kill(2) on the child's process group (it is its own group leader).
    unsafe {
        libc::kill(-(pid as i32), libc::SIGTERM);
    }
    reap(r.child);
}

/// Waits for a child on a thread (stdout can close before the process is gone), and tells luneod.
fn reap(mut child: Child) {
    std::thread::spawn(move || {
        let pid = child.id();
        let _ = child.wait();
        emit(&json!({ "event": "gone", "pid": pid }));
    });
}

/// Field 22 of /proc/PID/stat: with the pid it names a process for good.
fn started(pid: u32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    s.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

impl Mind {
    /// The id a new conversation gets when it can take the spare (else None: a new id).
    pub fn spare_id(&self, provider: &str, dry_run: bool) -> Option<u64> {
        let p = self.cfg.providers.get(provider)?;
        let sp = self.spare.as_ref()?;
        (!dry_run && sp.key == spare_key(provider, p)).then_some(sp.run.session)
    }

    /// Starts a spare process when the active provider is claude-code and none (or a stale one) runs.
    pub fn ensure_spare(&mut self) {
        let active = self.cfg.active().filter(|(_, p)| p.kind == KIND && self.cfg.warm).map(|(n, p)| (n.to_string(), p.clone()));
        let Some((name, p)) = active else {
            self.drop_spare();
            return;
        };
        let key = spare_key(&name, &p);
        let failures = match &self.spare {
            Some(sp) if sp.key == key => return,
            Some(_) => 0,
            None => self.spare_failures,
        };
        self.drop_spare();
        if failures >= 3 {
            return;
        }
        match self.spawn(crate::mind::new_id(), false, None, &p) {
            Ok(run) => self.spare = Some(Spare { run, key, failures }),
            Err(e) => eprintln!("luneo-mind: claude: warm process: {e}"),
        }
    }

    pub fn drop_spare(&mut self) {
        if let Some(sp) = self.spare.take() {
            end_run(sp.run);
        }
    }

    /// Pids of the warm process and the conversation's (introspection).
    pub fn claude_pids(&self) -> (Option<u32>, Option<u32>) {
        (self.spare.as_ref().map(|s| s.run.child.id()), self.claude.as_ref().map(|r| r.child.id()))
    }

    /// Ends the conversation's process (cancelled, new conversation).
    pub fn claude_kill(&mut self) {
        if let Some(r) = self.claude.take() {
            end_run(r);
        }
    }

    /// When the conversation's process has waited long enough.
    pub fn claude_idle(&self) -> Option<Instant> {
        self.claude.as_ref().filter(|r| r.result).map(|r| r.since + IDLE_END)
    }

    /// Sends `msg` (the user message content: a string, or content blocks with an image) for the
    /// current turn: to the session's own live process, the spare, or a newly started process.
    pub fn claude_start(&mut self, msg: Json) -> Result<(), String> {
        let s = self.session.as_ref().ok_or("no session")?;
        let (sid, dry, resume, provider) = (s.id, s.dry_run, s.claude.clone(), s.provider.clone());
        let p = self.cfg.providers.get(&provider).ok_or("provider gone")?.clone();
        let reuse = self.claude.as_ref().is_some_and(|r| r.session == sid && r.result && r.stdin.is_some());
        if !reuse {
            self.claude_kill();
            let run = match self.spare.take_if(|sp| sp.run.session == sid) {
                Some(sp) => {
                    self.spare_failures = 0;
                    sp.run
                }
                None => self.spawn(sid, dry, resume.as_deref(), &p)?,
            };
            self.claude = Some(run);
        }
        let r = self.claude.as_mut().expect("set");
        let line = json!({ "type": "user", "message": { "role": "user", "content": msg } });
        let sent = r.stdin.as_mut().ok_or("Claude Code: no input".to_string()).and_then(|stdin| {
            writeln!(stdin, "{line}").and_then(|_| stdin.flush()).map_err(|e| format!("Claude Code: {e}"))
        });
        if let Err(e) = sent {
            self.claude_kill();
            return Err(e);
        }
        r.result = false;
        r.steps.clear();
        r.since = Instant::now();
        let seq = r.seq;
        let s = self.session.as_mut().expect("checked");
        s.busy = Some(seq);
        s.round = 1;
        Ok(())
    }

    /// Starts `claude -p` (stream-json in and out) serving session `session`; it waits for
    /// messages on stdin and stays until stdin closes or it is killed.
    fn spawn(&mut self, session: u64, dry_run: bool, resume: Option<&str>, p: &Provider) -> Result<Run, String> {
        let mcp = json!({ "mcpServers": { SERVER: {
            "type": "stdio",
            "command": self.luneo,
            "args": ["mcp", "--profile", "core"],
            "env": { "LUNEO_SESSION": session.to_string() },
        }}});
        let system = prompt::claude(&self.wm, &self.settings, SERVER) + if dry_run { prompt::DRY_RUN } else { "" };
        let mut cmd = luneo_proto::spawn::command(find_command(p.command.as_deref().unwrap_or("claude")));
        cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
            .args(["--include-partial-messages", "--model", &p.model])
            .args(["--setting-sources", "", "--strict-mcp-config", "--mcp-config", &mcp.to_string()])
            .args(["--system-prompt", &system])
            // Claude Code records the first prompt of a conversation and reuses it on --resume: a
            // conversation started as a dry run would keep saying "would" after a real follow-up
            // (and the other way round), and a luneo update would never reach it (B-042).
            .args(["--system-prompt-snapshot", "off"])
            .args(["--permission-mode", "default", "--permission-prompt-tool", "stdio"])
            // Only the built-in tools the AI needs: every other one costs context on each request.
            .args(["--tools", BUILTIN_TOOLS])
            .arg("--allowedTools")
            .args(FREE_TOOLS)
            .arg(format!("mcp__{SERVER}"))
            .arg("--disable-slash-commands");
        if let Some(e) = &p.effort {
            cmd.args(["--effort", e]);
        }
        if let Some(id) = resume {
            cmd.args(["--resume", id]);
        }
        if dry_run {
            // Nothing may change in a dry run; luneo's own calls are dry runs in luneod.
            cmd.args(["--disallowedTools", "Bash", "Write", "Edit", "NotebookEdit"]);
        }
        if let Some(h) = std::env::var_os("HOME") {
            cmd.current_dir(h);
        }
        // Started from inside a Claude Code session it must not look like a nested one.
        cmd.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
        cmd.env("ENABLE_TOOL_SEARCH", "false");
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).process_group(0);
        let mut child = cmd.spawn().map_err(|e| format!("can't start Claude Code ({}): {e}", cmd.get_program().display()))?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        // Image messages are larger than the default 64 KiB pipe: room for them, so the write
        // doesn't wait for Claude Code to read.
        // SAFETY: fcntl on a pipe fd we own; failure just keeps the default.
        unsafe {
            libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20);
        }
        // luneod knows its `luneo mcp` by this process (before it can connect).
        if let Some(start) = started(child.id()) {
            emit(&json!({ "event": "process", "pid": child.id(), "start": start, "session": session }));
        }
        let seq = self.next_seq();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
                if let Ok(v) = serde_json::from_slice::<Json>(&l)
                    && tx.send(Ev::Claude(seq, v)).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Ev::ClaudeEnd(seq));
        });
        // No question yet: it may end without being a failure.
        Ok(Run { seq, session, child, stdin: Some(stdin), steps: HashMap::new(), result: true, since: Instant::now() })
    }

    /// The session this run belongs to, if it is still the current one.
    fn claude_session(&mut self, seq: u64) -> Option<&mut Session> {
        if self.claude.as_ref().is_none_or(|r| r.seq != seq) {
            return None;
        }
        self.session.as_mut().filter(|s| s.busy == Some(seq))
    }

    pub fn claude_said(&mut self, seq: u64, v: Json) {
        if crate::worker::debug() && v["type"] != "stream_event" {
            eprintln!("luneo-mind: claude: {v}");
        }
        let first_output = v["type"] == "assistant" || v["event"]["delta"]["type"] == "text_delta";
        let Some(s) = self.claude_session(seq) else { return };
        if first_output && let Some(t) = s.turn() {
            t.first_output();
        }
        match v["type"].as_str().unwrap_or("") {
            "system" if v["subtype"] == "init" => {
                if let Some(id) = v["session_id"].as_str() {
                    s.claude = Some(id.to_string());
                }
            }
            "stream_event" => {
                let e = &v["event"];
                match e["type"].as_str() {
                    // A later message's text replaces the earlier one (that was a preamble to tool calls).
                    Some("message_start") => {
                        if let Some(t) = s.turn() {
                            t.answer.clear();
                        }
                    }
                    Some("content_block_delta") if e["delta"]["type"] == "text_delta" => {
                        if let (Some(t), Some(x)) = (s.turn(), e["delta"]["text"].as_str()) {
                            t.answer.push_str(x);
                        }
                    }
                    _ => return,
                }
                self.changed();
            }
            "assistant" => {
                for b in blocks(&v, "tool_use") {
                    let name = b["name"].as_str().unwrap_or("");
                    if hidden(name) {
                        continue;
                    }
                    let i = self.push_step(describe(name, &b["input"]), true, changes(name));
                    if let Some(r) = self.claude.as_mut() {
                        r.steps.insert(b["id"].as_str().unwrap_or("").to_string(), i);
                    }
                }
                self.changed();
            }
            // Tool results go under their step (folded in the window).
            "user" => {
                for b in blocks(&v, "tool_result") {
                    let i = b["tool_use_id"].as_str().and_then(|id| self.claude.as_ref()?.steps.get(id).copied());
                    let Some(st) = i.and_then(|i| self.session.as_mut()?.turn()?.steps.get_mut(i)) else { continue };
                    let out = result_text(&b["content"]);
                    if !out.trim().is_empty() {
                        st.output = Some(out);
                    }
                    st.ok &= b["is_error"] != true;
                }
                self.changed();
            }
            "control_request" => {
                let headless = s.headless;
                let rid = v["request_id"].as_str().unwrap_or("").to_string();
                let r = &v["request"];
                let answer = if r["subtype"] != "can_use_tool" {
                    json!({})
                } else if headless && !r["tool_name"].as_str().unwrap_or("").starts_with(MCP_PREFIX) {
                    // Nobody watches `luneo ask`: Claude Code's own tools stay off there.
                    json!({ "behavior": "deny", "message": "not allowed: nobody can see it (luneo ask)" })
                } else {
                    // Submitting the request was the permission (SPEC 2026-12-04): the step shows as it runs, and
                    // luneod asks for its own actions where it must (logout, reboot, commands).
                    json!({ "behavior": "allow", "updatedInput": r["input"] })
                };
                self.control_reply(&rid, answer);
            }
            "result" => {
                if let Some(id) = v["session_id"].as_str() {
                    s.claude = Some(id.to_string());
                }
                let text = v["result"].as_str().unwrap_or("").trim().to_string();
                let error = (v["is_error"] == true).then(|| {
                    let errs: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                    let msg = match (errs.is_empty(), text.is_empty()) {
                        (false, _) => errs.join("; "),
                        (true, false) => text.clone(),
                        _ => "Claude Code failed".into(),
                    };
                    format!("Claude Code: {msg}")
                });
                if error.is_none()
                    && !text.is_empty()
                    && let Some(t) = s.turn()
                {
                    t.answer = text;
                }
                // The process stays for follow-up questions (it ends with the conversation, or
                // after a while without one: a later follow-up resumes the session).
                if let Some(r) = self.claude.as_mut() {
                    r.result = true;
                    r.since = Instant::now();
                }
                self.finish(error);
                self.ensure_spare();
            }
            _ => {}
        }
    }

    fn control_reply(&mut self, request_id: &str, response: Json) {
        let line = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } });
        if let Some(stdin) = self.claude.as_mut().and_then(|r| r.stdin.as_mut())
            && let Err(e) = writeln!(stdin, "{line}")
        {
            eprintln!("luneo-mind: claude: {e}");
        }
    }

    /// stdout closed: reap the process; a request without a result failed.
    pub fn claude_ended(&mut self, seq: u64) {
        if let Some(sp) = self.spare.take_if(|sp| sp.run.seq == seq) {
            // Died while waiting: try again a little later (a few times).
            let young = sp.run.since.elapsed() < Duration::from_secs(30);
            self.spare_failures = if young { sp.failures + 1 } else { 0 };
            eprintln!("luneo-mind: claude: warm process ended");
            reap(sp.run.child);
            self.spare_at = Some(Instant::now() + Duration::from_secs(5));
            return;
        }
        let Some(mut r) = self.claude.take_if(|r| r.seq == seq) else { return };
        let failed = !r.result && self.session.as_ref().is_some_and(|s| s.busy == Some(seq));
        if !failed {
            return reap(r.child);
        }
        // Its output is closed: it is about to be gone.
        let code = (0..20).find_map(|_| {
            let c = r.child.try_wait().ok().flatten();
            if c.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
            c
        });
        reap(r.child);
        let code = code.and_then(|c| c.code()).map_or_else(|| "killed".to_string(), |c| format!("exit code {c}"));
        self.finish(Some(format!("Claude Code ended without an answer ({code})")));
    }
}

/// The content blocks of `kind` in a message.
fn blocks<'a>(v: &'a Json, kind: &'a str) -> impl Iterator<Item = &'a Json> {
    v["message"]["content"].as_array().into_iter().flatten().filter(move |b| b["type"] == kind)
}

/// A tool_result's text (a string or text blocks), cut to what the window can show.
fn result_text(content: &Json) -> String {
    let text = match content {
        Json::String(s) => s.clone(),
        Json::Array(a) => a.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    const MAX_LINES: usize = 200;
    const MAX_BYTES: usize = 16_000;
    let mut out: String = text.lines().take(MAX_LINES).collect::<Vec<_>>().join("\n");
    if out.len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    let left = text.lines().count().saturating_sub(MAX_LINES);
    if left > 0 {
        out.push_str(&format!("\n… {left} more lines"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_tools() {
        assert_eq!(describe("Bash", &json!({ "command": "pacman -Qu\nls" })), "$ pacman -Qu…");
        assert_eq!(describe("WebSearch", &json!({ "query": "wetter" })), "search: wetter");
        assert!(changes("Edit") && !changes("Read"));
        assert!(hidden("mcp__luneo__audio_volume") && !hidden("Bash"));
    }
}
