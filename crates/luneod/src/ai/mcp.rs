//! luneod's side of `luneo mcp`: the MCP tool list and tool calls (`mcp.tools`, `mcp.call`).
//!
//! `luneo mcp` is a thin stdio proxy; everything is decided here. A call carries the AI session
//! id when the palette's claude-code provider started the proxy (`LUNEO_SESSION`): its changes
//! then join the request's undo group and its steps show in the palette. Any other caller is an
//! external agent: reversible changes go to the journal one entry per call (with the agent's name
//! as origin), irreversible ones open the palette for a confirmation (declined after 60 s).

use std::collections::VecDeque;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::{Call, Class, Error, code};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::{
    IRREVERSIBLE_DETAIL, NOTES_DOC, Pending, PendingKind, READ_APPS, READ_NOTES, READ_STATE, Session, Turn, changed, exec, find_apps,
    portable, push_step, resolve_app, tool_name, turn_group, wait_for_user,
};
use crate::actions;
use crate::app::App;

/// `palette.show` as an MCP tool (submitting `> …` needs the grant).
const PALETTE_SHOW: &str = "palette_show";
/// `ai_wait`: default and longest wait.
const AI_WAIT: &str = "ai_wait";
const AI_WAIT_DEFAULT: f64 = 60.0;
const AI_WAIT_MAX: f64 = 300.0;

/// How long an external agent's confirmation waits for the user.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// Actions not offered over MCP: `ai.*` would call the AI from inside the AI, and
/// `palette.type` could press Enter on the agent's own confirmation.
fn offered(name: &str) -> bool {
    !name.starts_with("ai.") && !name.starts_with("capture.") && !name.starts_with("agent.") && name != "palette.type"
}

/// MCP tool list: every offered action plus the two read tools.
pub fn tools() -> Vec<Json> {
    let mut v: Vec<Json> = actions::list()
        .into_iter()
        .filter(|a| offered(&a.name))
        .map(|a| {
            let mut description = a.summary.clone();
            if a.name == "app.launch" {
                description.push_str(". id may also be the app's name (\"Firefox\").");
            }
            match a.class {
                Class::Irreversible => description.push_str(". Irreversible: the user confirms it before it runs."),
                Class::Reversible => description.push_str(". The user can undo it."),
                Class::ReadOnly => {}
            }
            json!({ "name": tool_name(&a.name), "description": description, "inputSchema": portable(&a.params) })
        })
        .collect();
    v.push(json!({
        "name": READ_STATE,
        "description": "Read the current desktop state: windows (address, class, title, workspace, monitor, pid, position, size, floating/tiled, fullscreen), workspaces, monitors, audio, brightness, battery, network, settings, notification count, luneo's own UI (palette open + input, info panel, toasts on screen, recording) and the palette AI (provider, idle / working / waiting for a confirmation, last request and answer).",
        "inputSchema": { "type": "object", "properties": {} },
    }));
    v.push(json!({ "name": READ_NOTES, "description": NOTES_DOC, "inputSchema": { "type": "object", "properties": {} } }));
    v.push(json!({
        "name": AI_WAIT,
        "description": "Wait until the palette AI (luneo's own assistant, started with palette_show submit or capture_ask) has finished its request or waits for the user's confirmation; returns its state, the steps it took and its answer. timeout in seconds (default 60, at most 300).",
        "inputSchema": { "type": "object", "properties": { "timeout": { "type": "number" } } },
    }));
    v.extend(crate::capture::agent::tools());
    v.extend(crate::capture::watch::tools());
    v.extend(crate::capture::control::tools());
    v.extend(crate::capture::launch::tools());
    v.extend(crate::capture::clip::tools());
    v.extend(crate::capture::testmon::tools());
    v.push(json!({
        "name": READ_APPS,
        "description": "Search the installed applications by name, purpose or keyword; returns names, desktop ids and their extra actions.",
        "inputSchema": { "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] },
    }));
    v
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallParams {
    tool: String,
    #[serde(default)]
    args: Json,
    /// AI session id (set by the claude-code provider).
    session: Option<u64>,
    /// MCP client name (external agents).
    agent: Option<String>,
}

fn text(t: impl Into<String>, is_error: bool) -> Option<Result<Json, Error>> {
    Some(Ok(json!({ "text": t.into(), "is_error": is_error })))
}

/// Handles `mcp.call`. None: the reply waits for the user (sent through `ipc::reply`).
pub fn call(app: &mut App, client: u64, req: u64, params: Json) -> Option<Result<Json, Error>> {
    let p: CallParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => return Some(Err(Error::new(code::INVALID_PARAMS, e.to_string()))),
    };
    let mut args = if p.args.is_null() { json!({}) } else { p.args };
    if p.tool == READ_STATE {
        return text(super::desktop_state(app), false);
    }
    if p.tool == READ_NOTES {
        return text(super::notifications(app), false);
    }
    if p.tool == AI_WAIT {
        if p.session.is_some() {
            return text("not available to the palette's AI", true);
        }
        let secs = args["timeout"].as_f64().unwrap_or(AI_WAIT_DEFAULT).clamp(0.0, AI_WAIT_MAX);
        let start = std::time::Instant::now();
        super::wait_settled(
            app,
            Duration::from_secs_f64(secs),
            Box::new(move |app: &mut App, timed_out| {
                let head = if timed_out {
                    format!("still working after {secs:.0} s\n")
                } else {
                    format!("settled after {:.1} s\n", start.elapsed().as_secs_f64())
                };
                let v = json!({ "text": head + &super::summary(app), "is_error": false });
                crate::ipc::reply(app, client, req, Ok(v));
            }),
        );
        return None;
    }
    if p.tool == READ_APPS {
        return text(find_apps(app, args["query"].as_str().unwrap_or("")), false);
    }
    let input = crate::capture::control::is_tool(&p.tool);
    // `palette_show` submitting a shell command (`> …`) runs it: gated like exec.
    let shell_submit = p.tool == PALETTE_SHOW
        && args["submit"].as_bool() == Some(true)
        && args["query"].as_str().is_some_and(|q| q.trim_start().starts_with('>'));
    let launch = crate::capture::launch::is_tool(&p.tool) || shell_submit;
    if launch && !shell_submit && !crate::capture::launch::needs_grant(&p.tool) {
        agent_tool(app, client, req, &p.tool, args);
        return None;
    }
    let clip = crate::capture::clip::is_tool(&p.tool);
    let testmon = p.tool == crate::capture::testmon::TOOL;
    if (launch || clip || testmon) && p.session.is_some() {
        return text("not available to the palette's AI", true);
    }
    let clip_read = p.tool == crate::capture::clip::READ;
    if crate::capture::agent::is_tool(&p.tool) || crate::capture::watch::is_tool(&p.tool) || input || launch || clip || testmon {
        let in_session = p.session.is_some_and(|id| app.core.ai.session.as_ref().is_some_and(|s| s.id == id));
        if in_session && input {
            // The palette holds the keyboard while its AI runs: input would land in the palette.
            return text("not available to the palette's AI: mouse and keyboard tools need an external agent", true);
        }
        if in_session && p.tool == crate::capture::watch::ASK {
            return text("not available to the palette's AI: it would replace its own conversation", true);
        }
        let allowed = if clip_read { app.cap.agent.may_read_clipboard(client) } else { app.cap.agent.granted(client) };
        if in_session || allowed {
            agent_tool(app, client, req, &p.tool, args);
            return None;
        }
        if app.cap.agent.revoked.contains(&client) {
            return text("not allowed: the user stopped desktop control for this connection", true);
        }
        if let Some(why) = crate::capture::control::sealed(app) {
            return text(format!("not done: {why}"), true);
        }
        let agent = p.agent.filter(|a| !a.trim().is_empty()).unwrap_or_else(|| "agent".into());
        // Tests without a person at the keyboard (debug builds only).
        #[cfg(debug_assertions)]
        if std::env::var_os("LUNEO_AGENT_AUTOGRANT").is_some() {
            app.cap.agent.grant(client, agent);
            if clip_read {
                app.cap.agent.clip_read.insert(client);
            }
            crate::capture::control::sync(app);
            agent_tool(app, client, req, &p.tool, args);
            return None;
        }
        let has_grant = app.cap.agent.granted(client);
        let (effect, detail, ask) = if clip_read && has_grant {
            (
                format!("let {agent} read the clipboard"),
                "the current clipboard text for this connection (never password-manager entries, never the history) · enter allows · esc denies".to_string(),
                format!("{agent} wants to read the clipboard"),
            )
        } else if clip_read {
            (
                format!("let {agent} see and control the desktop and read the clipboard"),
                "screen, mouse, keyboard and the current clipboard text for this connection (ends with it or after 30 min unused; Super+Ctrl+Esc stops it) · enter allows · esc denies".to_string(),
                format!("{agent} wants to control the desktop and read the clipboard"),
            )
        } else {
            (
                format!("let {agent} see and control the desktop"),
                "screen, mouse and keyboard for this connection (ends with it or after 30 min unused; Super+Ctrl+Esc stops it) · enter allows · esc denies".to_string(),
                format!("{agent} wants to see and control the desktop"),
            )
        };
        let pending =
            Pending { effect, detail, kind: PendingKind::Grant { client, req, tool: p.tool.clone(), args, agent: agent.clone() } };
        return ask_external(app, pending, agent, ask);
    }
    let Some(info) = actions::list().into_iter().find(|a| offered(&a.name) && tool_name(&a.name) == p.tool) else {
        return text(format!("unknown tool {}", p.tool), true);
    };
    if info.name == "app.launch" {
        resolve_app(app, &mut args);
    }
    let call = Call { name: info.name.clone(), params: args };
    let in_session = p.session.is_some_and(|id| {
        app.core.ai.session.as_ref().is_some_and(|s| s.id == id && s.busy.is_some() && s.claude.is_some())
    });
    if in_session {
        return session_call(app, client, req, call, info.class);
    }
    let agent = p.agent.filter(|a| !a.trim().is_empty()).unwrap_or_else(|| "agent".into());
    if info.class != Class::Irreversible {
        let launching = info.name == "app.launch";
        let before = launching.then(|| crate::capture::launch::open_windows(app));
        app.core.journal.set_origin(Some(agent));
        let r = actions::run(app, call, false, false, true);
        app.core.journal.set_origin(None);
        if let (Some(before), Ok(r)) = (before, &r)
            && r.state["wait_window"].as_bool() == Some(true)
        {
            let reply: crate::capture::agent::Reply = Box::new(move |app: &mut App, r| {
                let v = match r {
                    Ok((t, _)) => json!({ "text": t, "is_error": false }),
                    Err(e) => json!({ "text": format!("error: {e}"), "is_error": true }),
                };
                crate::ipc::reply(app, client, req, Ok(v));
            });
            crate::capture::launch::after_launch(app, before, &r.state, r.effect.clone(), reply);
            return None;
        }
        return match r {
            // Read-only actions answer with their data (notify.list …).
            Ok(r) if info.class == Class::ReadOnly && !r.state.is_null() => text(format!("{}\n{}", r.effect, r.state), false),
            Ok(r) => text(r.effect, false),
            Err(e) => text(format!("error: {}", e.message), true),
        };
    }
    external_confirm(app, client, req, call, agent)
}

/// A call from the palette's own claude-code request.
fn session_call(app: &mut App, client: u64, req: u64, call: Call, class: Class) -> Option<Result<Json, Error>> {
    let s = app.core.ai.session.as_ref().expect("checked");
    let (dry, headless) = (s.dry_run, s.headless);
    let group = turn_group(app);
    if class == Class::Irreversible && !dry {
        let name = call.name.clone();
        if headless {
            push_step(app, format!("skipped {name}: needs confirmation"), false);
            return text("not done: irreversible actions need a confirmation in the palette", true);
        }
        let effect =
            actions::run(app, call.clone(), true, false, false).map(|r| r.effect).unwrap_or_else(|e| e.message);
        let kind = PendingKind::Mcp { client, req, call, group: Some(group), origin: None };
        wait_for_user(app, Pending { effect, detail: IRREVERSIBLE_DETAIL.into(), kind });
        return None;
    }
    let (t, is_error) = exec(app, call, dry, false, Some(group));
    text(t, is_error)
}

/// Runs a screen image or input tool and replies with its text and images.
pub fn agent_tool(app: &mut App, client: u64, req: u64, tool: &str, args: Json) {
    let reply: crate::capture::agent::Reply = Box::new(move |app: &mut App, r| {
        let v = match r {
            Ok((t, imgs)) => json!({ "text": t, "is_error": false, "images": imgs }),
            Err(e) => json!({ "text": format!("error: {e}"), "is_error": true }),
        };
        crate::ipc::reply(app, client, req, Ok(v));
    });
    if crate::capture::control::is_tool(tool) {
        crate::capture::control::call(app, tool, args, reply);
    } else if crate::capture::launch::is_tool(tool) {
        crate::capture::launch::call(app, tool, args, reply);
    } else if crate::capture::clip::is_tool(tool) {
        crate::capture::clip::call(app, tool, args, reply);
    } else if tool == crate::capture::testmon::TOOL {
        crate::capture::testmon::call(app, args, reply);
    } else if tool == PALETTE_SHOW {
        let r = actions::run(app, Call { name: "palette.show".into(), params: args }, false, false, true);
        reply(app, r.map(|r| (r.effect, Vec::new())).map_err(|e| e.message));
    } else if crate::capture::watch::is_tool(tool) {
        crate::capture::watch::call(app, client, tool, args, reply);
    } else {
        crate::capture::agent::call(app, tool, args, reply);
    }
}

/// An external agent's irreversible call: the palette asks the user.
fn external_confirm(app: &mut App, client: u64, req: u64, call: Call, agent: String) -> Option<Result<Json, Error>> {
    let effect = match actions::run(app, call.clone(), true, false, false) {
        Ok(r) => r.effect,
        Err(e) => return text(format!("error: {}", e.message), true),
    };
    let kind = PendingKind::Mcp { client, req, call, group: None, origin: Some(agent.clone()) };
    let pending =
        Pending { effect: effect.clone(), detail: format!("asked by {agent} · {IRREVERSIBLE_DETAIL}"), kind };
    let ask = format!("{agent} wants to run {}", call_name(&effect));
    ask_external(app, pending, agent, ask)
}

/// Opens the palette with an external agent's confirmation (or queues it).
fn ask_external(app: &mut App, pending: Pending, agent: String, ask: String) -> Option<Result<Json, Error>> {
    match app.core.ai.session.as_ref() {
        // Another agent's confirmation is already open: queue behind it.
        Some(s) if s.agent.is_some() => {
            wait_for_user(app, pending);
            return None;
        }
        // The user is in a conversation of their own: don't take it over.
        Some(s) if crate::palette::is_open(app) && !s.headless => {
            return text("not done: the user is busy in the palette; try again later", true);
        }
        _ => {}
    }
    app.core.ai.next_id += 1;
    let id = app.core.ai.next_id;
    app.core.ai.session = Some(Session {
        id,
        provider: agent.clone(),
        model: "MCP".into(),
        messages: Vec::new(),
        turns: vec![Turn { ask, ..Turn::default() }],
        busy: None,
        pending: Some(pending),
        queue: VecDeque::new(),
        round: 0,
        dry_run: false,
        headless: false,
        claude: None,
        agent: Some(agent),
    });
    crate::palette::open_ai(app);
    let timer = app.handle().insert_source(Timer::from_duration(CONFIRM_TIMEOUT), move |_, _, app: &mut App| {
        if app.core.ai.session.as_ref().is_some_and(|s| s.id == id && s.agent.is_some()) {
            super::decline_pending(app, "no confirmation within 60 s");
        }
        TimeoutAction::Drop
    });
    if let Err(e) = timer {
        eprintln!("luneod: confirm timer: {e}");
    }
    changed(app);
    None
}

fn call_name(effect: &str) -> String {
    format!("\"{effect}\"")
}

/// The last confirmation of an external agent was answered: close the palette it opened.
pub fn agent_done(app: &mut App) {
    if app.core.ai.session.as_ref().is_some_and(|s| s.agent.is_some()) {
        crate::palette::close(app);
        app.core.ai.session = None;
    }
}

/// An IPC client disconnected: its waiting confirmations are dropped.
pub fn client_gone(app: &mut App, client: u64) {
    // Keys or buttons an agent held must not stay down after its connection ends.
    if app.cap.agent.grants.contains_key(&client) {
        crate::capture::control::release_all(app);
    }
    app.cap.agent.client_gone(client);
    // An agent's recording ends with its connection.
    if app.cap.video.rec.as_ref().is_some_and(|r| r.agent == Some(client)) {
        crate::capture::video::stop(app);
    }
    crate::capture::control::sync(app);
    let Some(s) = app.core.ai.session.as_mut() else { return };
    let mine = |p: &Pending| {
        matches!(p.kind, PendingKind::Mcp { client: c, .. } | PendingKind::Grant { client: c, .. } if c == client)
    };
    s.queue.retain(|p| !mine(p));
    if s.pending.as_ref().is_some_and(mine) {
        s.pending = None;
        super::next_pending(app);
    }
}
