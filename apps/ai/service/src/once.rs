//! One question without tools and without a conversation (digests, reply suggestions, Setup's test), on a thread of its own.

use std::io::Write;
use std::process::Stdio;

use crate::claude;
use crate::llm::{Api, Msg, Req};
use crate::mind::Provider;

pub fn ask(name: &str, p: &Provider, max_tokens: u32, system: &str, prompt: &str) -> Result<String, String> {
    if p.kind == claude::KIND {
        return claude_code(p, system, prompt);
    }
    let req = Req {
        api: Api::parse(&p.kind).ok_or("unknown provider type")?,
        url: p.url.clone(),
        model: p.model.clone(),
        key: None,
        effort: None,
        temperature: p.temperature,
        max_tokens: max_tokens.min(1024),
        system: system.into(),
        tools: Vec::new(),
        messages: vec![Msg::User(prompt.into())],
    };
    crate::worker::complete(name, p.key, req)
}

/// Claude Code (`claude -p`, the user's own login): no tools, no settings, no MCP.
fn claude_code(p: &Provider, system: &str, prompt: &str) -> Result<String, String> {
    let mut cmd = luneo_proto::spawn::command(claude::find_command(p.command.as_deref().unwrap_or("claude")));
    cmd.args(["-p", "--output-format", "text", "--model", &p.model])
        .args(["--setting-sources", "", "--strict-mcp-config", "--tools", ""])
        .args(["--system-prompt", system])
        .args(["--disable-slash-commands", "--no-session-persistence"]);
    if let Some(e) = &p.effort {
        cmd.args(["--effort", e]);
    }
    if let Some(h) = std::env::var_os("HOME") {
        cmd.current_dir(h);
    }
    cmd.env_remove("CLAUDECODE").env_remove("CLAUDE_CODE_ENTRYPOINT");
    // The prompt goes in on stdin: it carries text from others (messages, notifications), which as an
    // argument could start with `-` and be read as an option.
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("can't start Claude Code: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let prompt = prompt.to_string();
        // Its own thread: a long prompt must not block while the child's output pipes fill.
        std::thread::spawn(move || {
            let _ = stdin.write_all(prompt.as_bytes());
        });
    }
    let out = child.wait_with_output().map_err(|e| format!("Claude Code: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || text.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Claude Code: {}", err.lines().last().unwrap_or("no answer")));
    }
    Ok(text)
}
