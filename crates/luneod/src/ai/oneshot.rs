//! A single question to the active provider without tools, conversation or panel (notification
//! digests, B-060). Runs on its own thread; the answer comes back to the loop.

use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

use calloop::channel::{Event, channel};

use super::llm::{Api, Msg, Req};
use crate::app::App;

/// Asks `prompt` with `system` through the provider chosen for `func` (digest, chats, phone;
/// see `AiCfg::for_fn`); `done` runs on the loop with the answer.
pub fn ask(
    app: &mut App,
    func: &str,
    system: String,
    prompt: String,
    done: impl FnOnce(&mut App, Result<String, String>) + 'static,
) -> Result<(), String> {
    let (name, p) = app.core.config.ai.for_fn(func).map(|(n, p)| (n.to_string(), p.clone())).ok_or("no AI provider configured")?;
    ask_with(app, name, p, system, prompt, done)
}

/// Asks one named provider (Setup → AI's test).
pub fn ask_with(
    app: &mut App,
    name: String,
    p: crate::config::ProviderCfg,
    system: String,
    prompt: String,
    done: impl FnOnce(&mut App, Result<String, String>) + 'static,
) -> Result<(), String> {
    if p.model.is_empty() {
        return Err(format!("no model chosen for {name}: Setup → AI"));
    }
    let max_tokens = app.core.config.ai.max_tokens.min(1024);
    let job: Box<dyn FnOnce() -> Result<String, String> + Send> = if p.kind == "claude-code" {
        Box::new(move || claude_code(&p, &system, &prompt))
    } else {
        let api = Api::parse(&p.kind).ok_or("unknown provider type")?;
        let req = Req {
            api,
            url: p.url.clone(),
            model: p.model.clone(),
            key: None,
            effort: None,
            temperature: p.temperature,
            max_tokens,
            system,
            tools: Vec::new(),
            messages: vec![Msg::User(prompt)],
        };
        let want_key = p.key;
        Box::new(move || super::worker::complete(&name, want_key, req))
    };
    let (tx, rx) = channel::<Result<String, String>>();
    let mut done = Some(done);
    app.handle()
        .insert_source(rx, move |ev, _, app: &mut App| {
            if let Event::Msg(r) = ev
                && let Some(f) = done.take()
            {
                f(app, r);
            }
        })
        .map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("luneo-oneshot".into())
        .spawn(move || {
            let _ = tx.send(job());
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Claude Code (`claude -p`, the user's own login): no tools, no settings, no MCP.
fn claude_code(p: &crate::config::ProviderCfg, system: &str, prompt: &str) -> Result<String, String> {
    let mut cmd = Command::new(super::claude::find_command(p.command.as_deref().unwrap_or("claude")));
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
    // SAFETY: only async-signal-safe calls between fork and exec; the thread inherited luneod's
    // blocked signal mask, which the child must not keep.
    unsafe {
        cmd.pre_exec(|| {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::pthread_sigmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let mut child = cmd.spawn().map_err(|e| format!("can't start Claude Code: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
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

/// The plain text of a model answer (`llm` may leave Markdown emphasis in).
pub fn plain(s: &str) -> String {
    s.replace("**", "").trim().to_string()
}
