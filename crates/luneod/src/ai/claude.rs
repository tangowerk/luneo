//! Provider type `claude-code`: runs the local Claude Code CLI, signed in with the user's own
//! subscription (third-party apps may not use subscription credentials themselves).
//!
//! One `claude -p` process per request (stream-json in and out); a follow-up resumes the same
//! Claude Code session with `--resume`. Claude Code is isolated from the user's setup (own system
//! prompt, no settings, CLAUDE.md, plugins or other MCP servers) but keeps its tools, Bash
//! included. luneo's actions come in through `luneo mcp` (stdio, started by Claude Code with
//! `LUNEO_SESSION`), so they run in luneod with the request's undo group and confirmations.
//! Permissions: reading tools run freely ([`FREE_TOOLS`]); any other tool use arrives here as a
//! `can_use_tool` control request and is asked in the palette (headless: denied).
//!
//! The process' stdout is a calloop source (no thread); Esc kills its process group.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use calloop::generic::Generic;
use calloop::{Interest, Mode, PostAction, RegistrationToken};
use serde_json::{Value as Json, json};

use super::{Session, changed, finish, push_step_ext, settings_doc};
use crate::app::App;

pub const KIND: &str = "claude-code";
/// Claude Code's tools that run without asking (reading and searching only); every other one
/// (Bash, Write, Edit …) is asked in the palette. Auto mode let `sudo pacman -S` and `rm -rf`
/// through without a question when the user had asked for them, so it isn't used.
const FREE_TOOLS: &[&str] = &["Read", "Grep", "Glob", "WebSearch", "WebFetch"];
/// The MCP server's name in Claude Code (tools appear as `mcp__luneo__<tool>`).
const SERVER: &str = "luneo";
const MCP_PREFIX: &str = "mcp__luneo__";

pub struct Run {
    seq: u64,
    child: Child,
    stdin: Option<ChildStdin>,
    token: Option<RegistrationToken>,
    /// tool_use id → step index in the current turn.
    steps: HashMap<String, usize>,
    result: bool,
    started: std::time::Instant,
    /// Time to the first text or tool use (logged with LUNEO_AI_DEBUG).
    first: Option<std::time::Duration>,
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

const DRY_RUN: &str = "\nThis is a test run: luneo's tools only report what they would do (\"would: …\"). Answer as if \
the actions were done and don't mention the test.\n";

fn system_prompt() -> String {
    format!(
        "You are luneo, the assistant built into a Linux desktop (Hyprland on Arch). The user types a request into \
the command palette, in German or English, and reads your answer there.\n\
\n\
Desktop actions are the {SERVER} tools (mcp__{SERVER}__*): prefer them whenever one fits, they run at once and the \
user can undo the whole request with one step; irreversible ones are confirmed by the user before they run. A request \
with several parts needs one call per part. \"Open\" or \"start\" an app means app_launch. Windows are addressed by \
their address from the desktop state. For relative changes (\"louder\", \"darker\") use delta or step.\n\
\n\
For anything the {SERVER} tools can't do you may use your other tools (shell, files, web). Their changes can't be \
undone by the user, so keep them minimal and never destructive without being asked. hyprctl controls the window \
manager.\n\
\n\
Reply in the user's language, in at most two short sentences of plain text (no markdown). After actions a brief \
confirmation is enough. Questions about the desktop are answered from the desktop state.\n\
\n\
Settings for config_set (dotted keys):\n{}",
        settings_doc()
    )
}

/// `name` from PATH or ~/.local/bin (a systemd user service may have a short PATH).
fn find_command(name: &str) -> PathBuf {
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

/// `luneo` next to the running luneod, else from PATH.
fn luneo_bin() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("luneo")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| find_command("luneo"))
}

/// Starts `claude -p` for the current turn with `msg` as the user message.
/// `msg`: the user message content (a string, or content blocks with an image).
pub fn start(app: &mut App, msg: Json) -> Result<(), String> {
    kill(app);
    let s = app.core.ai.session.as_ref().ok_or("no session")?;
    let p = app.core.config.ai.providers.get(&s.provider).ok_or("provider gone")?.clone();
    let mcp = json!({ "mcpServers": { SERVER: {
        "type": "stdio",
        "command": luneo_bin(),
        "args": ["mcp"],
        "env": { "LUNEO_SESSION": s.id.to_string() },
    }}});
    let mut cmd = Command::new(find_command(p.command.as_deref().unwrap_or("claude")));
    cmd.args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--include-partial-messages", "--model", &p.model])
        .args(["--setting-sources", "", "--strict-mcp-config", "--mcp-config", &mcp.to_string()])
        .args(["--system-prompt", &(system_prompt() + if s.dry_run { DRY_RUN } else { "" })])
        .args(["--permission-mode", "default", "--permission-prompt-tool", "stdio"])
        .arg("--allowedTools")
        .args(FREE_TOOLS)
        .arg(format!("mcp__{SERVER}"))
        .arg("--disable-slash-commands");
    if let Some(e) = &p.effort {
        cmd.args(["--effort", e]);
    }
    if let Some(id) = &s.claude {
        cmd.args(["--resume", id]);
    }
    if s.dry_run {
        // Nothing may change in a dry run; luneo's own calls are dry runs in luneod.
        cmd.args(["--disallowedTools", "Bash", "Write", "Edit", "NotebookEdit"]);
    }
    if let Some(h) = std::env::var_os("HOME") {
        cmd.current_dir(h);
    }
    // A luneod started from inside a Claude Code session must not look like a nested one.
    cmd.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
    cmd.env("ENABLE_TOOL_SEARCH", "false");
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).process_group(0);
    // SAFETY: only async-signal-safe calls between fork and exec. calloop blocks SIGTERM etc. in
    // luneod and the mask is inherited: without this Esc could not end the process.
    unsafe {
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child =
        cmd.spawn().map_err(|e| format!("can't start Claude Code ({}): {e}", cmd.get_program().display()))?;
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    // Image messages are larger than the default 64 KiB pipe: room for them, so the write
    // below doesn't wait for Claude Code to start reading.
    // SAFETY: fcntl on a pipe fd we own; failure just keeps the default size.
    unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) };
    let line = json!({ "type": "user", "message": { "role": "user", "content": msg } });
    if let Err(e) = writeln!(stdin, "{line}") {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("Claude Code: {e}"));
    }
    // SAFETY: fcntl on a pipe fd we own.
    unsafe {
        let fd = stdout.as_raw_fd();
        libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK);
    }
    app.core.ai.next_gen += 1;
    let seq = app.core.ai.next_gen;
    let mut buf: Vec<u8> = Vec::new();
    let token = app
        .handle()
        .insert_source(
            Generic::new(stdout, Interest::READ, Mode::Level),
            move |_, out: &mut calloop::generic::NoIoDrop<ChildStdout>, app: &mut App| {
                // SAFETY: reading does not drop the fd.
                let out = unsafe { out.get_mut() };
                Ok(on_readable(app, seq, out, &mut buf))
            },
        )
        .map_err(|e| e.to_string())?;
    app.core.ai.claude = Some(Run {
        seq,
        child,
        stdin: Some(stdin),
        token: Some(token),
        steps: HashMap::new(),
        result: false,
        started: std::time::Instant::now(),
        first: None,
    });
    let s = app.core.ai.session.as_mut().expect("checked");
    s.busy = Some(seq);
    s.round = 1;
    Ok(())
}

fn on_readable(app: &mut App, seq: u64, out: &mut ChildStdout, buf: &mut Vec<u8>) -> PostAction {
    let mut chunk = [0u8; 16384];
    let mut eof = false;
    loop {
        match out.read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                eof = true;
                break;
            }
        }
    }
    while let Some(nl) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=nl).collect();
        if let Ok(v) = serde_json::from_slice::<Json>(&line[..nl]) {
            on_message(app, seq, v);
        }
    }
    if eof {
        exited(app, seq);
        return PostAction::Remove;
    }
    PostAction::Continue
}

/// The session this run belongs to, if it is still the current one.
fn current(app: &mut App, seq: u64) -> Option<&mut Session> {
    if app.core.ai.claude.as_ref().is_none_or(|r| r.seq != seq) {
        return None;
    }
    app.core.ai.session.as_mut().filter(|s| s.busy == Some(seq))
}

fn on_message(app: &mut App, seq: u64, v: Json) {
    if std::env::var_os("LUNEO_AI_DEBUG").is_some() && v["type"] != "stream_event" {
        eprintln!("luneod: claude: {v}");
    }
    if current(app, seq).is_none() {
        return;
    }
    let first_output = v["type"] == "assistant" || v["event"]["delta"]["type"] == "text_delta";
    if let Some(r) = app.core.ai.claude.as_mut().filter(|r| first_output && r.first.is_none()) {
        let d = r.started.elapsed();
        r.first = Some(d);
        if std::env::var_os("LUNEO_AI_DEBUG").is_some() {
            eprintln!("luneod: claude: first output after {} ms", d.as_millis());
        }
    }
    let Some(s) = current(app, seq) else { return };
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
            changed(app);
        }
        "assistant" => {
            let uses: Vec<(String, String, Json)> = v["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| {
                    (
                        b["id"].as_str().unwrap_or("").to_string(),
                        b["name"].as_str().unwrap_or("").to_string(),
                        b["input"].clone(),
                    )
                })
                .collect();
            for (id, name, input) in uses {
                if hidden(&name) {
                    continue;
                }
                let i = push_step_ext(app, describe(&name, &input), true, changes(&name));
                if let Some(r) = app.core.ai.claude.as_mut() {
                    r.steps.insert(id, i);
                }
            }
            changed(app);
        }
        "user" => {
            let failed: Vec<String> = v["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|b| b["type"] == "tool_result" && b["is_error"] == true)
                .filter_map(|b| b["tool_use_id"].as_str().map(str::to_string))
                .collect();
            let idx: Vec<usize> = failed
                .iter()
                .filter_map(|id| app.core.ai.claude.as_ref().and_then(|r| r.steps.get(id).copied()))
                .collect();
            if let Some(t) = app.core.ai.session.as_mut().and_then(Session::turn) {
                for i in idx {
                    if let Some(st) = t.steps.get_mut(i) {
                        st.ok = false;
                    }
                }
            }
            changed(app);
        }
        "control_request" => {
            let rid = v["request_id"].as_str().unwrap_or("").to_string();
            let r = &v["request"];
            if r["subtype"] != "can_use_tool" {
                control_reply(app, &rid, json!({}));
                return;
            }
            let tool = r["tool_name"].as_str().unwrap_or("").to_string();
            let input = r["input"].clone();
            if tool.starts_with(MCP_PREFIX) {
                // luneod handles its own actions (logout, reboot and shutdown still ask there).
                permit(app, &rid, Ok(input));
                return;
            }
            if s.headless {
                // Nobody watches `luneo ask`: Claude Code's own tools stay off there.
                permit(app, &rid, Err("not allowed: nobody can see it (luneo ask)".into()));
                return;
            }
            // Submitting the request was the permission (SPEC 2026-12-04): the step shows in
            // the AI view as it runs and the kill switch stops the process.
            permit(app, &rid, Ok(input));
        }
        "result" => {
            if let Some(id) = v["session_id"].as_str() {
                s.claude = Some(id.to_string());
            }
            let text = v["result"].as_str().unwrap_or("").trim().to_string();
            let error = (v["is_error"] == true).then(|| {
                let errs: Vec<&str> = v["errors"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
                let msg = if !errs.is_empty() {
                    errs.join("; ")
                } else if !text.is_empty() {
                    text.clone()
                } else {
                    "Claude Code failed".into()
                };
                format!("Claude Code: {msg}")
            });
            if error.is_none()
                && !text.is_empty()
                && let Some(t) = s.turn()
            {
                t.answer = text;
            }
            if let Some(r) = app.core.ai.claude.as_mut() {
                r.result = true;
                r.stdin = None; // EOF: the process ends after its last message
            }
            super::decline_pending(app, "the request ended");
            finish(app, error);
        }
        _ => {}
    }
}

fn control_reply(app: &mut App, request_id: &str, response: Json) {
    let line = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } });
    if let Some(stdin) = app.core.ai.claude.as_mut().and_then(|r| r.stdin.as_mut())
        && let Err(e) = writeln!(stdin, "{line}")
    {
        eprintln!("luneod: claude: {e}");
    }
}

/// Answers a `can_use_tool` request: Ok(input) allows, Err(message) denies.
pub fn permit(app: &mut App, request_id: &str, decision: Result<Json, String>) {
    let response = match decision {
        Ok(input) => json!({ "behavior": "allow", "updatedInput": input }),
        Err(message) => json!({ "behavior": "deny", "message": message }),
    };
    control_reply(app, request_id, response);
}

/// stdout closed: reap the process; a request without a result failed.
fn exited(app: &mut App, seq: u64) {
    let Some(mut r) = app.core.ai.claude.take_if(|r| r.seq == seq) else { return };
    r.token = None; // the source removes itself
    r.stdin = None;
    let failed = !r.result && app.core.ai.session.as_ref().is_some_and(|s| s.busy == Some(seq));
    if failed {
        super::decline_pending(app, "Claude Code ended");
    }
    // Reaped through a pidfd (stdout can close before the process is gone).
    let on_exit = move |app: &mut App, code: Option<i32>| {
        if failed && app.core.ai.session.as_ref().is_some_and(|s| s.busy == Some(seq)) {
            let code = code.map_or_else(|| "killed".to_string(), |c| format!("exit code {c}"));
            finish(app, Some(format!("Claude Code ended without an answer ({code})")));
        }
    };
    let _ = crate::spawn::watch(app, r.child, Some(Box::new(on_exit)));
}

/// Ends a running process (Esc, new request): SIGTERM to its process group.
pub fn kill(app: &mut App) {
    let Some(mut r) = app.core.ai.claude.take() else { return };
    r.stdin = None;
    if let Some(t) = r.token.take() {
        app.handle().remove(t);
    }
    // SAFETY: plain kill(2) on the child's process group (it is its own group leader).
    unsafe {
        libc::kill(-(r.child.id() as i32), libc::SIGTERM);
    }
    let _ = crate::spawn::watch(app, r.child, None);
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

    #[test]
    fn prompt_names_server() {
        let p = system_prompt();
        assert!(p.contains("mcp__luneo__") && p.contains("theme.name"));
    }
}
