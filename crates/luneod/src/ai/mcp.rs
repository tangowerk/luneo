//! luneod's side of `luneo mcp`: the MCP tool list and tool calls (`mcp.tools`, `mcp.call`).
//!
//! `luneo mcp` is a thin stdio proxy; everything is decided here. A call carries the AI session
//! id when the palette's claude-code provider started the proxy (`LUNEO_SESSION`): its changes
//! then join the request's undo group and its steps show in the palette (no confirmations: the
//! request was the permission). Any other caller is an external agent: read-only tools are free,
//! everything else needs one grant per connection, asked in the palette (declined after 60 s).
//! After that nothing asks again except logout, reboot and shutdown; reversible changes go to the
//! journal one entry per call (with the agent's name as origin) and the pill shows each action.

use std::collections::VecDeque;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::{Call, Class, Error, code};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::scope::Scope;
use super::{
    IRREVERSIBLE_DETAIL, NOTES_DOC, Pending, PendingKind, READ_APPS, READ_NOTES, READ_STATE, Session, Turn, changed, exec, find_apps,
    portable, push_step, resolve_app, tool_name, turn_group, wait_for_user,
};
use crate::actions;
use crate::app::App;

/// `panel.show` as an MCP tool (submitting `> …` needs the grant).
const PANEL_SHOW: &str = "panel_show";
/// `ai_wait`: default and longest wait.
const AI_WAIT: &str = "ai_wait";
const AI_WAIT_DEFAULT: f64 = 60.0;
const AI_WAIT_MAX: f64 = 300.0;

/// How long an external agent's confirmation waits for the user.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// Actions not offered over MCP: `ai.*` would call the AI from inside the AI, and
/// `panel.type` could press Enter on the agent's own confirmation.
fn offered(name: &str) -> bool {
    !name.starts_with("ai.") && !name.starts_with("capture.") && !name.starts_with("agent.") && name != "panel.type"
}

/// The grouped MCP tool list of a profile (`mcp.tools`).
pub fn tools(params: &Json) -> Result<Vec<Json>, Error> {
    let profile = super::surface::Profile::parse(params["profile"].as_str())
        .map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    Ok(super::surface::tools(&internal_tools(), profile))
}

/// Every internal tool: one per offered action plus the read and agent tools.
pub fn internal_tools() -> Vec<Json> {
    let mut v: Vec<Json> = actions::list()
        .into_iter()
        .filter(|a| offered(&a.name))
        .map(|a| {
            let mut description = a.summary.clone();
            if a.name == "app.launch" {
                description.push_str(". id may also be the app's name (\"Firefox\").");
            }
            match a.class {
                _ if POWER.contains(&a.name.as_str()) => description.push_str(". The user confirms it before it runs."),
                Class::Irreversible => description.push_str(". Can't be undone."),
                Class::Reversible => description.push_str(". The user can undo it."),
                Class::ReadOnly => {}
            }
            json!({ "name": tool_name(&a.name), "description": description, "inputSchema": portable(&a.params) })
        })
        .collect();
    v.push(json!({
        "name": READ_STATE,
        "description": "Read the current desktop state: windows (address, class, title, workspace, monitor, pid, position, size, floating/tiled, fullscreen), workspaces, monitors, audio, brightness, battery, network, settings, notification count, luneo's own UI (palette open + input, info panel, toasts on screen, recording) and the palette AI (provider, idle / working / waiting for a confirmation, last request and answer). Looks: luneo may grey or darken inactive windows (settings focus.gray / focus.dark), so only the focused window shows its full colours in screenshots.",
        "inputSchema": { "type": "object", "properties": {
            "settings": { "type": "boolean", "description": "all of luneo's settings (default: only those changed from the defaults)" },
        } },
    }));
    v.push(json!({ "name": READ_NOTES, "description": NOTES_DOC, "inputSchema": { "type": "object", "properties": {} } }));
    v.push(json!({
        "name": AI_WAIT,
        "description": "Wait until the palette AI (luneo's own assistant, started with panel_show submit or capture_ask) has finished its request or waits for the user's confirmation; returns its state, the steps it took and its answer. timeout in seconds (default 60, at most 300).",
        "inputSchema": { "type": "object", "properties": { "timeout": { "type": "number" } } },
    }));
    v.extend(crate::capture::agent::tools());
    v.extend(crate::capture::watch::tools());
    v.extend(crate::capture::control::tools());
    v.extend(crate::capture::launch::tools());
    v.extend(crate::capture::clip::tools());
    v.extend(crate::capture::testmon::tools());
    v.extend(crate::a11y::tools());
    v.extend(crate::diag::tools());
    v.push(crate::events::tool());
    v.push(super::seq::tool());
    v.push(super::scope::tool());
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
    /// `LUNEO_SESSION` of the proxy: only a hint, never trusted. Whether a connection is the panel
    /// AI's is decided by its process (`panel_connection`).
    #[serde(default)]
    #[allow(dead_code)]
    session: Option<Json>,
    /// MCP client name (external agents).
    agent: Option<String>,
    /// Tool profile of the client (`luneo mcp --profile`).
    #[serde(default)]
    profile: Option<String>,
    /// The access the registration asks for (`luneo mcp --scope`, B-187): the grant dialog
    /// proposes it; the agent can't widen it except through access:request.
    #[serde(default)]
    scope: Option<String>,
}

fn text(t: impl Into<String>, is_error: bool) -> Option<Result<Json, Error>> {
    Some(Ok(json!({ "text": t.into(), "is_error": is_error })))
}

/// Whether this connection is the MCP proxy of a `claude -p` luneod started for the panel's AI:
/// the process that connected (pid and start time from accept, still the same process) runs
/// luneo's own binary and sits in the process group of one of those runs (each is its own group
/// leader; Claude Code starts its MCP servers in its group, wrappers in between change nothing).
/// Programs the AI's Bash tool starts are in that group too, but aren't luneo.
/// Some(true): it serves the current palette session; Some(false): an earlier one (its calls end
/// there). None: any other client, whatever it says about itself.
fn panel_connection(app: &App, client: u64) -> Option<bool> {
    let runs = super::claude::runs(app);
    if runs.is_empty() {
        return None;
    }
    let peer = crate::ipc::peer(app, client)?;
    let sid = run_of(peer, &runs, &super::claude::luneo_bin())?;
    Some(app.core.ai.session.as_ref().is_some_and(|s| s.id == sid && s.agent.is_none()))
}

/// The session of the run whose group `peer` is in, if `peer` runs `luneo` (same file as
/// `luneo_bin`) and that run's leader is still the process luneod started.
fn run_of(peer: crate::procid::Proc, runs: &[(crate::procid::Proc, u64)], luneo: &std::path::Path) -> Option<u64> {
    let group = peer.pgrp()?;
    let &(_, sid) = runs.iter().find(|(r, _)| r.pid == group && r.pid != peer.pid && r.alive())?;
    let exe = peer.exe()?;
    let same = |a: &std::path::Path, b: &std::path::Path| {
        use std::os::unix::fs::MetadataExt;
        matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev() && x.ino() == y.ino())
    };
    same(&exe, luneo).then_some(sid)
}

/// Handles `mcp.call`. None: the reply waits for the user (sent through `ipc::reply`).
pub fn call(app: &mut App, client: u64, req: u64, params: Json) -> Option<Result<Json, Error>> {
    let mut p: CallParams = match serde_json::from_value(params) {
        Ok(p) => p,
        Err(e) => return Some(Err(Error::new(code::INVALID_PARAMS, e.to_string()))),
    };
    let args = if p.args.is_null() { json!({}) } else { std::mem::take(&mut p.args) };
    // `luneo events` (B-191): not an MCP tool; it may ask for read access.
    if p.tool == crate::events::FOLLOW {
        let under = crate::ipc::peer_pid(app, client).is_none_or(crate::events::under_agent);
        return crate::events::follow(app, client, req, p.agent.take(), under);
    }
    // The panel AI's own connection (Some(live)), by the process behind it; a `session` value from
    // anyone else counts for nothing.
    let panel = panel_connection(app, client);
    // The palette's own AI always gets the core profile, whatever its proxy says.
    let profile = match panel {
        Some(_) => Ok(super::surface::Profile::Core),
        None => super::surface::Profile::parse(p.profile.as_deref()),
    };
    let resolved = profile.and_then(|pr| super::surface::resolve(&p.tool, args, pr));
    let (tool, args) = match resolved {
        Ok(r) => r,
        Err(e) => return text(e, true),
    };
    p.tool = tool;
    if panel.is_none() {
        use_remembered(app, client, p.agent.as_deref());
    }
    if p.tool == READ_STATE {
        remember(app, client);
        let all = args["settings"].as_bool() == Some(true);
        if panel.is_some() {
            return text(super::desktop_state(app, all), false);
        }
        let scope = app.cap.agent.scope(client);
        let view = match &scope {
            Some(s) if s.whole_view() => super::View::Full,
            Some(s) => super::View::Scoped(s),
            None => super::View::Structure,
        };
        let head = super::scope::status(app, client);
        return text(format!("{head}\n{}", super::desktop_state_view(app, all, &view, client)), false);
    }
    // Notification texts are private (codes, messages): the palette's own AI and agents whose
    // access covers them.
    if p.tool == READ_NOTES && (panel == Some(true) || app.cap.agent.scope(client).is_some_and(|s| s.private_reads())) {
        return text(super::notifications(app), false);
    }
    if p.tool == AI_WAIT {
        if panel.is_some() {
            return text("not available to the palette's AI", true);
        }
        let secs = args["timeout"].as_f64().unwrap_or(AI_WAIT_DEFAULT).clamp(0.0, AI_WAIT_MAX);
        let turns0 = palette_turns(app);
        ai_wait(app, client, req, secs, std::time::Instant::now(), turns0);
        return None;
    }
    if p.tool == READ_APPS {
        return text(find_apps(app, args["query"].as_str().unwrap_or("")), false);
    }
    // Waiting for an event changes nothing; what it shows follows the access (B-191).
    if p.tool == crate::events::WAIT {
        crate::events::wait(app, client, req, args, panel.is_some());
        return None;
    }
    // Waiting for a window and diagnosis change nothing: free like the other read tools.
    if p.tool == crate::capture::launch::WINDOW_WAIT || crate::diag::is_tool(&p.tool) {
        agent_tool(app, client, req, &p.tool, args);
        return None;
    }
    let action = actions::list().into_iter().find(|a| offered(&a.name) && tool_name(&a.name) == p.tool);
    let agent_tool_ = is_agent_tool(&p.tool);
    if action.is_none() && !agent_tool_ && p.tool != READ_NOTES && p.tool != Scope::ACCESS_TOOL {
        return text(format!("unknown tool {}", p.tool), true);
    }
    // A search answers with its tracks once yt-dlp is done (for the palette's own session too:
    // the plain action only starts the search and returns nothing to play).
    if let Some(info) = &action
        && info.name == "music.search"
    {
        if guest_blocked("music.search") {
            return text("not on a guest desktop: music.search reaches the real system", true);
        }
        let q = args["query"].as_str().unwrap_or("").to_string();
        let asked = q.clone();
        crate::music::search_then(
            app,
            &asked,
            Box::new(move |app: &mut App, r| {
                let v = match r {
                    Ok(tracks) => json!({
                        "text": format!(
                            "{} results for {q:?} (play: media:play with tracks = some of these objects, the first plays now):\n{}",
                            tracks.len(),
                            serde_json::to_string(&tracks).unwrap_or_default()
                        ),
                        "is_error": false
                    }),
                    Err(e) => json!({ "text": format!("error: {e}"), "is_error": true }),
                };
                crate::ipc::reply(app, client, req, Ok(v));
            }),
        );
        return None;
    }
    // The palette's own claude-code request: submitting it was the user's permission.
    if let Some(live) = panel {
        return session_tool(app, client, req, &p.tool, args, action, live);
    }
    // Actions that only read (notify.list …) need no grant. Class ReadOnly alone isn't enough:
    // it also covers actions without undo that do change something (lock, suspend, eject …).
    if let Some(info) = &action
        && info.class == Class::ReadOnly
        && READS.contains(&info.name.as_str())
    {
        // Right after an agent's click the panel may be reopening or repainting: wait for it.
        if info.name == "panel.rows" {
            let get = |app: &App| {
                if crate::card::rows(app).is_empty() { Err(String::new()) } else { Ok(()) }
            };
            crate::card::settled(app, get, move |app, _| {
                let r = actions::run(app, Call { name: "panel.rows".into(), params: args }, false, false, true);
                let v = match r {
                    Ok(r) => json!({ "text": format!("{}\n{}", r.effect, r.state), "is_error": false }),
                    Err(e) => json!({ "text": format!("error: {}", e.message), "is_error": true }),
                };
                crate::ipc::reply(app, client, req, Ok(v));
            });
            return None;
        }
        let r = actions::run(app, Call { name: info.name.clone(), params: args }, false, false, true);
        return match r {
            Ok(r) if !r.state.is_null() => text(format!("{}\n{}", r.effect, r.state), false),
            Ok(r) => text(r.effect, false),
            Err(e) => text(format!("error: {}", e.message), true),
        };
    }
    // access:request (B-187): without scope it tells the current access; a scope the grant
    // already covers needs no question.
    let mut asked = None;
    if p.tool == Scope::ACCESS_TOOL {
        if args["scope"].is_null() {
            return text(super::scope::status(app, client), false);
        }
        match Scope::from_args(&args) {
            Ok(s) => asked = Some(s),
            Err(e) => return text(e, true),
        }
    }
    // Everything else changes the desktop: one grant per connection, then no more questions
    // (logout, reboot and shutdown still ask).
    if let Some(have) = app.cap.agent.scope(client) {
        match asked {
            Some(ref want) if !have.covers(app, want) => {}
            _ => return granted_call(app, client, req, &p.tool, args),
        }
    }
    if app.cap.agent.revoked.contains(&client) {
        return text("not allowed: the user stopped desktop control for this connection", true);
    }
    if let Some(why) = crate::capture::control::sealed(app) {
        return text(format!("not done: {why}"), true);
    }
    let agent = p.agent.filter(|a| !a.trim().is_empty()).unwrap_or_else(|| "agent".into());
    // What to propose: access:request's scope, else the registration's (`--scope`), else the
    // narrowest scope the call needs.
    let scope = match (asked, p.scope.as_deref().filter(|s| !s.trim().is_empty())) {
        (Some(s), _) => s,
        (None, Some(s)) => match Scope::parse(s) {
            Ok(s) => s,
            Err(e) => return text(format!("luneo mcp --scope: {e}"), true),
        },
        (None, None) => super::scope::needed(app, &p.tool, &args),
    };
    // A guest desktop (scripts/wm-guest.sh) is isolated and nobody sees its screen: access is granted,
    // and actions that would reach the real system are refused in granted_call.
    // LUNEO_GUEST_ASK=<agent name>: the guest asks that agent like a real desktop (tests of the
    // grant dialog; another agent drives the dialog).
    if crate::guest() && std::env::var("LUNEO_GUEST_ASK").ok().is_none_or(|v| v != agent) {
        let pid = crate::ipc::peer_agent_pid(app, client);
        app.cap.agent.grant(client, agent, scope, pid);
        crate::capture::control::sync(app);
        return granted_call(app, client, req, &p.tool, args);
    }
    // A coding agent on this computer using its own test monitor (B-211, `[agents]
    // test_monitor_free`): nothing reaches the person's monitors, and the PiP shows what it does.
    if scope == Scope::TestMonitor
        && app.core.config.agents.test_monitor_free
        && let Some(found) = local_agent(app, client)
    {
        eprintln!("luneod: agent {agent} ({found}): test monitor granted without asking");
        let pid = crate::ipc::peer_agent_pid(app, client);
        app.cap.agent.grant(client, agent, scope, pid);
        crate::capture::control::sync(app);
        return granted_call(app, client, req, &p.tool, args);
    }
    // Tests without a person at the keyboard (debug builds only).
    #[cfg(debug_assertions)]
    if std::env::var_os("LUNEO_AGENT_AUTOGRANT").is_some() {
        app.cap.agent.grant(client, agent, scope);
        crate::capture::control::sync(app);
        return granted_call(app, client, req, &p.tool, args);
    }
    let (effect, detail) = grant_texts(app, client, &agent, &scope, &scope, false);
    let ask = format!("{agent} wants to {}", scope.label(app));
    let kind = PendingKind::Grant {
        client,
        req,
        tool: p.tool.clone(),
        args,
        agent: agent.clone(),
        scope: scope.clone(),
        asked: scope,
        remember: false,
    };
    ask_external(app, Pending { effect, detail, kind }, agent, ask)
}

/// The coding agent behind a connection, when it is one luneo knows (by its process: Claude Code,
/// opencode, agy, Codex) and runs as the user: its program name.
pub(crate) fn local_agent(app: &App, client: u64) -> Option<String> {
    let pid = crate::ipc::peer_agent_pid(app, client)?;
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    let exe = exe.as_ref().and_then(|e| e.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    crate::agents::Agent::ALL
        .into_iter()
        .find(|a| comm.trim() == a.command() || exe == a.command())
        .map(|a| format!("{} pid {pid}", a.command()))
}

/// A connection without a grant gets the one the user remembered for its program in its folder
/// (B-187), unless the user stopped it or the desktop is sealed (lock, polkit).
fn use_remembered(app: &mut App, client: u64, agent: Option<&str>) {
    if app.cap.agent.granted(client)
        || app.cap.agent.revoked.contains(&client)
        || crate::capture::control::sealed(app).is_some()
    {
        return;
    }
    let Some(s) = super::remember::lookup(app, client) else { return };
    let agent = agent.filter(|a| !a.trim().is_empty()).unwrap_or("agent").to_string();
    eprintln!("luneod: agent {agent}: remembered grant {}", s.name());
    let pid = crate::ipc::peer_agent_pid(app, client);
    app.cap.agent.grant(client, agent, s, pid);
    crate::capture::control::sync(app);
}

/// The grant question's line and details for `scope` (`asked`: what the agent asked for; Tab
/// steps through it and the narrower ones).
pub(super) fn grant_texts(app: &App, client: u64, agent: &str, scope: &Scope, asked: &Scope, keep: bool) -> (String, String) {
    // The name is the client's own claim; the program behind the connection is the kernel's.
    let who = crate::ipc::peer_program(app, client).map_or(String::new(), |p| format!("{p} · "));
    let all = super::scope::options(app, client, asked);
    let tab = if all.len() > 1 {
        let names: Vec<String> =
            all.iter().map(|s| if s == scope { format!("[{}]", s.name()) } else { s.name() }).collect();
        format!("tab: {} · ", names.join(" › "))
    } else {
        String::new()
    };
    let effect = format!("let {agent} {}{}", scope.label(app), if keep && super::remember::rememberable(scope) { ", also next time" } else { "" });
    // Keys and choices first: the row cuts the rest.
    let (keep, until) = match (super::remember::rememberable(scope), keep) {
        (false, _) => (String::new(), format!("for this connection {GRANT_ENDS}")),
        (true, false) => ("ctrl+r remember · ".into(), format!("for this connection {GRANT_ENDS}")),
        (true, true) => (
            "ctrl+r [remember] · ".into(),
            "remembered for this program in this folder (Setup → Agents revokes it)".into(),
        ),
    };
    let detail = format!("{tab}{keep}enter allows · esc denies · {who}{} {until}", scope.detail());
    (effect, detail)
}

/// An agent's typed request reaches the palette through the compositor a moment after its
/// keyboard call returned: right after agent input, give the AI that long to start.
const AI_START_GRACE: Duration = Duration::from_millis(1500);

/// panel:ai_wait: replies once the palette's AI has settled (or after `secs`).
/// Requests of the palette's own conversation so far, and whether one is running.
fn palette_turns(app: &App) -> ((u64, usize), bool) {
    let s = app.core.ai.session.as_ref().filter(|s| s.agent.is_none());
    s.map_or(((0, 0), false), |s| ((s.id, s.turns.len()), s.busy.is_some()))
}

fn ai_wait(app: &mut App, client: u64, req: u64, secs: f64, start: std::time::Instant, turns0: ((u64, usize), bool)) {
    let typed = crate::capture::control::since_input(app).is_some_and(|d| d < AI_START_GRACE);
    if super::settled(app) && typed && start.elapsed() < AI_START_GRACE {
        let t = calloop::timer::Timer::from_duration(Duration::from_millis(50));
        let ok = app.handle().insert_source(t, move |_, _, app: &mut App| {
            ai_wait(app, client, req, secs, start, turns0);
            calloop::timer::TimeoutAction::Drop
        });
        if ok.is_ok() {
            return;
        }
    }
    let left = (secs - start.elapsed().as_secs_f64()).max(0.0);
    super::wait_settled(
        app,
        Duration::from_secs_f64(left),
        Box::new(move |app: &mut App, timed_out| {
            let ran = turns0.1 || palette_turns(app).0 != turns0.0;
            let head = if timed_out {
                format!("still working after {secs:.0} s\n")
            } else if !ran && let Some(ago) = app.core.ai.turn_done.map(|t| t.elapsed()).filter(|d| *d < Duration::from_secs(120)) {
                // Asked and answered before this wait began (a pause in between).
                format!("the last request had finished before the wait ({:.0} s ago): its answer is below\n", ago.as_secs_f64())
            } else if !ran {
                // Nothing was asked: the panel was closed, or the text went somewhere else.
                "no AI request ran while waiting (nothing reached the palette's AI; anything below is older)\n".to_string()
            } else {
                format!("settled after {:.1} s\n", start.elapsed().as_secs_f64())
            };
            let v = json!({ "text": head + &super::summary(app), "is_error": false });
            crate::ipc::reply(app, client, req, Ok(v));
        }),
    );
}

/// How long audio.volume / audio.mute with `app` wait for that app's sound to start (longer
/// while luneo's music player starts: yt-dlp resolves the track first).
const STREAM_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const STREAM_WAIT_MUSIC: std::time::Duration = std::time::Duration::from_secs(15);

/// Second line of the grant question.
const GRANT_ENDS: &str = "(ends with it or after 30 min unused; Super+Ctrl+Esc stops it)";

/// Actions an external agent may call without the grant: they only read.
/// (notify.list is not among them: notification texts are private, the grant covers them.)
/// Actions behind the grant whose answer is their data (app.list's apps and views): the reply carries
/// the state, not only the effect line (Take 9 #54: app:list said only "2 apps").
const DATA: &[&str] = &["app.list", "printer.options"];

const READS: &[&str] = &["music.search", "network.scan", "bluetooth.discover", "keys.list", "desktop.agents", "panel.rows"];

/// Actions a guest luneod refuses: they reach the user's real system (sound, radios, network,
/// drives, players, power and session, logind lock, backlights, the user's agent sessions).
/// A guest refuses what reaches the real system (one policy for every caller: actions::GUEST_SAFE).
fn guest_blocked(name: &str) -> bool {
    actions::guest_refuses(name)
}

/// Actions that keep their confirmation under a grant and in the palette AI (restart_wm closes every
/// app, like a logout).
pub const POWER: [&str; 4] = ["system.logout", "system.reboot", "system.shutdown", "system.restart_wm"];

/// Config keys that decide what runs, where data goes or who may control luneo: changing them is a way
/// to keep code running or to send keys elsewhere, so agents and the panel's AI ask first.
/// Keys that start programs are `config::STARTS_PROGRAMS` (one place, with tests); these are the
/// ones that redirect data or control luneo.
const SENSITIVE_KEYS: &[&str] = &["ai", "whatsapp", "dictation", "agents", "notify.rule", "palette.web_search", "stream"];

/// A key that is sensitive, lies inside one, or contains one (`hypr` holds `hypr.exec`: setting
/// or removing the parent changes the child too).
fn sensitive_key(key: &str) -> bool {
    crate::config::starts_programs(key) || crate::config::key_touches(key, SENSITIVE_KEYS)
}

/// A change that installs something that runs later (commands, binds, autostart, env) or redirects data
/// (AI provider commands and URLs, speech endpoint, phone control).
pub fn sensitive(call: &Call) -> bool {
    match call.name.as_str() {
        "keys.bind" | "autostart.set" => true,
        // What runs on a file or link (and so on every later file.open), and commands installed into
        // Claude Code's settings.json (status line for limits).
        "apps.default" | "agents.claude_limits" => true,
        // Mute/hide rules decide which notifications the user sees (as notify.rule does).
        "notify.mute" => true,
        // A panel item whose button runs a command, opens a file, or runs an action that would ask:
        // the user's later click must not run what the agent couldn't run itself.
        "item.add" => call.params.get("target").is_some_and(|t| match serde_json::from_value::<crate::items::Target>(t.clone()) {
            Ok(t) => target_asks(&t),
            Err(_) => !t.is_null(),
        }),
        // keyboard.layout writes only kb_layout/kb_variant/kb_options ([hypr.input] or [input]): XKB
        // names, which can't start a program (config::KEYBOARD_LAYOUT_KEYS).
        "config.set" | "config.unset" => {
            let key = call.params.get("key").and_then(|k| k.as_str()).unwrap_or("");
            sensitive_key(key)
        }
        _ => false,
    }
}

fn target_asks(t: &crate::items::Target) -> bool {
    use crate::items::Target;
    match t {
        Target::Window(_) | Target::Workspace(_) => false,
        Target::Command(_) | Target::Open(_) => true,
        Target::Run(name, params) => ai_must_ask(&Call { name: name.clone(), params: params.clone() }),
        Target::Expand { then, .. } => target_asks(then),
    }
}

/// The panel's AI reads text it didn't write (window titles, notifications, OCR, web pages): what it
/// does on its own stays reversible. Anything that can't be undone, runs a command or changes what
/// runs later asks first.
pub fn ai_must_ask(call: &Call) -> bool {
    POWER.contains(&call.name.as_str())
        || call.name == "app.run"
        || sensitive(call)
        // Closing one window is the palette's everyday request and only touches that window: no question.
        || (call.name != "window.close" && actions::find(&call.name).is_some_and(|d| d.class == Class::Irreversible))
}

/// Tools that aren't actions (screen, input, launch, clipboard, test monitor).
fn is_agent_tool(tool: &str) -> bool {
    use crate::capture::{agent, clip, control, launch, testmon, watch};
    agent::is_tool(tool)
        || watch::is_tool(tool)
        || control::is_tool(tool)
        || launch::is_tool(tool)
        || clip::is_tool(tool)
        || tool == testmon::TOOL
        || crate::a11y::is_tool(tool)
        || crate::diag::is_tool(tool)
        || tool == super::seq::TOOL
}

/// A tool call of a connection with a grant (also right after the user granted it).
pub fn granted_call(app: &mut App, client: u64, req: u64, tool: &str, mut args: Json) -> Option<Result<Json, Error>> {
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone()).unwrap_or_else(|| "agent".into());
    // A grant doesn't reach behind the lock screen or a password dialog.
    if let Some(why) = crate::capture::control::sealed(app) {
        return text(format!("not done: {why}"), true);
    }
    if tool == Scope::ACCESS_TOOL {
        return text(super::scope::status(app, client), false);
    }
    let scope = app.cap.agent.grants.get(&client).map_or(Scope::Desktop, |g| g.scope.clone());
    if tool == READ_NOTES {
        if !scope.private_reads() {
            return text(format!("not allowed with your access ({}): notifications. Ask for more with access:request", scope.name()), true);
        }
        return text(super::notifications(app), false);
    }
    if let Err(e) = super::scope::check(app, client, &scope, tool, &args) {
        return text(e, true);
    }
    crate::capture::testmon::adopt(app, client);
    if tool == super::seq::TOOL {
        super::seq::start(app, client, req, args);
        return None;
    }
    if is_agent_tool(tool) {
        crate::capture::control::acting(app, client, tool, &args);
        agent_tool(app, client, req, tool, args);
        return None;
    }
    let Some(info) = actions::list().into_iter().find(|a| offered(&a.name) && tool_name(&a.name) == tool) else {
        return text(format!("unknown tool {tool}"), true);
    };
    if guest_blocked(&info.name) {
        return text(format!("not on a guest desktop: {} would change the real system, not the guest", info.name), true);
    }
    if info.name == "app.launch" {
        resolve_app(app, &mut args);
    }
    let info_name = info.name.clone();
    // Ops that pick the active monitor by default take the agent's own (Take 10 #89).
    let key = match info.name.as_str() {
        "app.show" | "app.dual" => Some("monitor"),
        "panel.show" | "item.add" => Some("output"),
        _ => None,
    };
    if let Some(k) = key
        && args.get(k).and_then(serde_json::Value::as_str).is_none_or(str::is_empty)
        && let Some(o) = crate::capture::control::agent_output(app, client)
        && let Some(m) = args.as_object_mut()
    {
        m.insert(k.into(), json!(o));
    }
    let call = Call { name: info.name.clone(), params: args };
    // The grant covers the desktop, not installing what runs later or redirecting keys: those ask.
    if POWER.contains(&info.name.as_str()) || sensitive(&call) {
        return external_confirm(app, client, req, call, agent);
    }
    crate::capture::control::acting(app, client, tool, &call.params);
    // An app's volume right after starting it: its stream may not exist yet (mpv with yt-dlp
    // takes seconds). Wait for it instead of failing.
    if matches!(info.name.as_str(), "audio.volume" | "audio.mute")
        && let Some(q) = call.params.get("app").and_then(|v| v.as_str()).map(str::to_string)
        && app.core.audio.as_ref().is_some_and(|a| a.find_streams(&q).is_err())
    {
        let irreversible = info.class == Class::Irreversible;
        let started = std::time::Instant::now();
        let wait = if app.ui.music.player.is_some() { STREAM_WAIT_MUSIC } else { STREAM_WAIT };
        let mut pending = Some((call, agent));
        let t = calloop::timer::Timer::from_duration(std::time::Duration::from_millis(200));
        let ok = app.handle().insert_source(t, move |_, _, app: &mut App| {
            let found = app.core.audio.as_ref().is_some_and(|a| a.find_streams(&q).is_ok());
            if !found && started.elapsed() < wait {
                return calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_millis(200));
            }
            let Some((call, agent)) = pending.take() else { return calloop::timer::TimeoutAction::Drop };
            app.core.journal.set_origin(Some(agent));
            let r = actions::by_agent(|| actions::run(app, call, false, irreversible, true));
            app.core.journal.set_origin(None);
            let waited = if found { format!("waited {:.1} s for its sound, then ", started.elapsed().as_secs_f64()) } else { String::new() };
            let v = match r {
                Ok(r) => json!({ "text": format!("{waited}{}", r.effect), "is_error": false }),
                Err(e) => json!({ "text": format!("error (after waiting {:.0} s): {}", wait.as_secs_f64(), e.message), "is_error": true }),
            };
            crate::ipc::reply(app, client, req, Ok(v));
            calloop::timer::TimeoutAction::Drop
        });
        if ok.is_ok() {
            return None;
        }
        return text("internal error: no timer for waiting on the app's sound", true);
    }
    // Going to a window or an app: the panel would stay on top of it and hold the keyboard. Close it first, focus a moment later.
    if matches!(info.name.as_str(), "window.focus" | "app.show") && crate::card::is_open(app) {
        // A call that fails (a closed window, place 9 of 2) leaves the panel as it was (Take 9 #70).
        if let Err(e) = actions::by_agent(|| actions::run(app, call.clone(), true, info.class == Class::Irreversible, true)) {
            return text(format!("error: {}", e.message), true);
        }
        crate::card::close(app);
        let t = calloop::timer::Timer::from_duration(std::time::Duration::from_millis(150));
        let mut pending = Some((call, agent, info.class == Class::Irreversible));
        let ok = app.handle().insert_source(t, move |_, _, app: &mut App| {
            let Some((call, agent, irreversible)) = pending.take() else { return calloop::timer::TimeoutAction::Drop };
            app.core.journal.set_origin(Some(agent));
            let r = actions::by_agent(|| actions::run(app, call, false, irreversible, true));
            app.core.journal.set_origin(None);
            let v = match r {
                Ok(r) => json!({ "text": format!("closed the panel, then {}", r.effect), "is_error": false }),
                Err(e) => json!({ "text": format!("closed the panel; error: {}", e.message), "is_error": true }),
            };
            crate::ipc::reply(app, client, req, Ok(v));
            calloop::timer::TimeoutAction::Drop
        });
        if ok.is_ok() {
            return None;
        }
        return text("closed the panel; could not schedule the focus", true);
    }
    let launching = info.name == "app.launch";
    let opening = info.name == "file.open" && call.params["folder"].as_bool() != Some(true);
    let before = (launching || opening).then(|| crate::capture::launch::open_windows(app));
    app.core.journal.set_origin(Some(agent));
    let r = actions::by_agent(|| actions::run(app, call, false, info.class == Class::Irreversible, true));
    app.core.journal.set_origin(None);
    if opening
        && let (Some(before), Ok(r)) = (&before, &r)
    {
        let reply: crate::capture::agent::Reply = Box::new(move |app: &mut App, r| {
            let v = match r {
                Ok((t, _)) => json!({ "text": t, "is_error": false }),
                Err(e) => json!({ "text": format!("error: {e}"), "is_error": true }),
            };
            crate::ipc::reply(app, client, req, Ok(v));
        });
        crate::capture::launch::after_open(app, before.clone(), r.effect.clone(), reply);
        return None;
    }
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
    // A close is only a request: check after a moment whether the window went (apps may ask
    // "really close?").
    if info_name == "window.close"
        && let Ok(r) = &r
        && let Some(addr) = r.state["address"].as_str().map(String::from)
    {
        let effect = r.effect.clone();
        let t = calloop::timer::Timer::from_duration(std::time::Duration::from_millis(700));
        let ok = app.handle().insert_source(t, move |_, _, app: &mut App| {
            let open = crate::wmc::any_clients(app).iter().any(|c| c.address == addr);
            let v = if open {
                json!({ "text": format!("{effect}: the window is still open after 0.7 s; the app may be asking for confirmation (look at the screen)"), "is_error": true })
            } else {
                json!({ "text": format!("{effect}: closed"), "is_error": false })
            };
            crate::ipc::reply(app, client, req, Ok(v));
            calloop::timer::TimeoutAction::Drop
        });
        if ok.is_ok() {
            return None;
        }
    }
    // Stage ops answer once luneo-wm shows the result, so the next call (a second toggle, a
    // screenshot) sees it (Take 9 #74).
    if let Ok(r) = &r
        && !r.dry_run
    {
        let effect = r.effect.clone();
        let waits = crate::settle::wait(
            app,
            &info_name,
            &r.state,
            Box::new(move |app: &mut App, done| {
                let text = if done { effect } else { format!("{effect} (asked; luneo-wm doesn't show it yet after 0.8 s)") };
                crate::ipc::reply(app, client, req, Ok(json!({ "text": text, "is_error": false })));
            }),
        );
        if waits {
            return None;
        }
    }
    match r {
        Ok(r) if DATA.contains(&info_name.as_str()) && !r.state.is_null() => text(format!("{}\n{}", r.effect, r.state), false),
        Ok(r) => text(r.effect, false),
        Err(e) => text(format!("error: {}", e.message), true),
    }
}

/// A tool call of the palette's own claude-code request (`live`: its session still runs).
fn session_tool(
    app: &mut App,
    client: u64,
    req: u64,
    tool: &str,
    mut args: Json,
    action: Option<luneo_proto::ActionInfo>,
    live: bool,
) -> Option<Result<Json, Error>> {
    use crate::capture::{clip, control, launch, testmon, watch};
    // Locked screen or a password dialog: no actions at all, also for the palette's own AI.
    if let Some(why) = control::sealed(app) {
        return text(format!("not done: {why}"), true);
    }
    let shell_submit = tool == PANEL_SHOW
        && args["submit"].as_bool() == Some(true)
        && args["query"].as_str().is_some_and(|q| q.trim_start().starts_with('>'));
    if launch::is_tool(tool) || clip::is_tool(tool) || tool == testmon::TOOL || tool == super::seq::TOOL || shell_submit {
        return text("not available to the palette's AI", true);
    }
    if tool == watch::ASK {
        return text("not available to the palette's AI: it would replace its own conversation", true);
    }
    if !live {
        return text("the palette's request has ended", true);
    }
    if control::is_tool(tool) || crate::a11y::is_tool(tool) {
        return session_input(app, client, req, tool, args);
    }
    let Some(info) = action else {
        agent_tool(app, client, req, tool, args);
        return None;
    };
    if guest_blocked(&info.name) {
        return text(format!("not on a guest desktop: {} would change the real system, not the guest", info.name), true);
    }
    if info.name == "app.launch" {
        resolve_app(app, &mut args);
    }
    let call = Call { name: info.name.clone(), params: args };
    let running = app.core.ai.session.as_ref().is_some_and(|s| s.busy.is_some() && s.claude.is_some());
    if !running {
        return text("the palette's request has ended", true);
    }
    session_call(app, client, req, call)
}

/// Mouse, keyboard and accessibility for the panel's own AI (B-040). Submitting the request
/// was the permission; for the rest of the turn the request's connection acts like a granted
/// agent named [`super::INPUT_NAME`] (pointer chip, pause while the user gives input, kill
/// switch), and the panel steps aside so the input reaches the windows.
fn session_input(app: &mut App, client: u64, req: u64, tool: &str, mut args: Json) -> Option<Result<Json, Error>> {
    let Some(s) = app.core.ai.session.as_ref() else { return text("the palette's request has ended", true) };
    if s.busy.is_none() || s.claude.is_none() {
        return text("the palette's request has ended", true);
    }
    let reads = matches!(tool, crate::capture::control::WAIT) || crate::a11y::reads(tool);
    if s.dry_run && !reads {
        let name = super::surface::public_name(tool).unwrap_or_else(|| tool.to_string());
        return text(format!("dry run: {name} was not sent"), false);
    }
    if s.headless && !reads {
        return text("not available without the panel: mouse and keyboard need the user's screen", true);
    }
    if app.cap.agent.revoked.contains(&client) {
        return text("not done: the user stopped the AI's control of mouse and keyboard", true);
    }
    if !app.cap.agent.granted(client) {
        app.cap.agent.grant(client, super::INPUT_NAME.into(), Scope::Desktop, None);
        crate::capture::control::sync(app);
    }
    if let Some(s) = app.core.ai.session.as_mut() {
        s.input_client = Some(client);
    }
    if !reads {
        crate::card::step_aside(app);
    }
    // The user just pressed Enter in the panel: wait for their input to pause instead of failing.
    if crate::capture::control::is_tool(tool) && args.get("wait_idle").is_none_or(Json::is_null) {
        args["wait_idle"] = json!(true);
    }
    crate::capture::control::acting(app, client, tool, &args);
    agent_tool(app, client, req, tool, args);
    None
}

/// A call from the palette's own claude-code request.
fn session_call(app: &mut App, client: u64, req: u64, call: Call) -> Option<Result<Json, Error>> {
    let s = app.core.ai.session.as_ref().expect("checked");
    let (dry, headless) = (s.dry_run, s.headless);
    let group = turn_group(app);
    // Submitting the request was the permission for reversible changes; commands, messages and other
    // irreversible or persistent changes ask (the request may carry injected text from a window or a message).
    if ai_must_ask(&call) && !dry {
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
    let (t, is_error) = exec(app, call, dry, true, Some(group));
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
    // A limited grant (B-187): input is checked where it lands once refs are resolved.
    let scope = app.cap.agent.grants.get(&client).map(|g| g.scope.clone()).filter(|s| *s != Scope::Desktop);
    if crate::capture::control::is_tool(tool) {
        let tool = tool.to_string();
        crate::a11y::with_ref(app, args, reply, move |app, args, reply| {
            if let Some(s) = &scope
                && let Err(e) = super::scope::check_input(app, client, s, &tool, &args)
            {
                return reply(app, Err(e));
            }
            crate::capture::control::call(app, Some(client), &tool, args, reply)
        });
    } else if crate::diag::is_tool(tool) {
        crate::diag::call(app, tool, args, reply);
    } else if crate::a11y::is_tool(tool) {
        // An element ref names its own window: it must be one the grant covers.
        let rs = args.get("ref").and_then(Json::as_str).map(str::to_string).filter(|r| !r.starts_with("panel:"));
        match (scope, rs) {
            (Some(s), Some(rs)) => {
                let tool = tool.to_string();
                let r0 = rs.clone();
                crate::a11y::ref_window(app, &r0, move |app, r| match r {
                    Ok(addr) if s.sees_addr(app, &addr) => crate::a11y::call(app, client, &tool, args, reply),
                    Ok(addr) => reply(app, Err(format!("not allowed with your access ({}): element {rs} is in window {addr}", s.name()))),
                    Err(e) => reply(app, Err(e)),
                });
            }
            _ => crate::a11y::call(app, client, tool, args, reply),
        }
    } else if crate::capture::launch::is_tool(tool) {
        crate::capture::launch::call(app, client, tool, args, reply);
    } else if crate::capture::clip::is_tool(tool) {
        crate::capture::clip::call(app, tool, args, reply);
    } else if tool == crate::capture::testmon::TOOL {
        crate::capture::testmon::call(app, client, args, reply);
    } else if crate::capture::watch::is_tool(tool) {
        crate::capture::watch::call(app, client, req, tool, args, reply);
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
            return text("not done: the user is busy in the panel; try again later", true);
        }
        // The start page's conversation runs or waits for the user (also with the panel closed).
        Some(s) if s.chat.is_some() && (s.busy.is_some() || s.pending.is_some()) => {
            return text("not done: luneo's AI is busy with the user's request; try again later", true);
        }
        _ => {}
    }
    let id = super::new_session_id(app);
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
        input_client: None,
        chat: None,
        carry: None,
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
/// Windows (id, app, title, workspace, minimized) and the focused window as an MCP client last
/// heard of them: each reply starts with what changed since (new and closed windows, moves, focus),
/// so an agent often needs no screenshot to see that its click opened a dialog.
#[derive(Clone, Default)]
pub struct Seen {
    wins: Vec<(u32, String, String, u32, bool)>,
    focus: u32,
    /// The client's test monitors the user has taken over (B-196 mirror).
    taken: Vec<String>,
    /// The access the view was taken with: after a change the next view starts afresh.
    scope: Option<String>,
}

/// The windows client `client` may know of (B-187): a limited grant's only, without a grant no titles.
fn seen_now(app: &App, client: u64) -> Seen {
    let st = &app.core.wm;
    let scope = app.cap.agent.grants.get(&client).map(|g| &g.scope);
    let see = |w: &crate::wmc::Window| scope.is_none_or(|s| s.sees(app, w));
    let wins = st
        .windows
        .iter()
        .filter(|w| see(w))
        .map(|w| (w.id, w.app_id.clone(), if scope.is_some() { w.title.clone() } else { String::new() }, w.workspace, w.minimized))
        .collect();
    let focus = st.windows.iter().find(|w| w.id == st.focus.0).filter(|w| see(w)).map_or(0, |w| w.id);
    let taken = app
        .cap
        .testmon
        .mons
        .iter()
        .filter(|m| m.owner == Some(client) && crate::capture::preview::taken(app, &m.name))
        .map(|m| m.name.clone())
        .collect();
    Seen { wins, focus, taken, scope: scope.map(|s| s.name()) }
}

/// The changes between two views, as short phrases (at most 6, then a count).
fn seen_changes(app: &App, old: &Seen, new: &Seen) -> Vec<String> {
    let at = |id: u32| crate::wmc::stage_where(&app.core.wm, id);
    let short = |t: &str| t.chars().take(60).collect::<String>();
    let mut out = Vec::new();
    for w in &new.wins {
        match old.wins.iter().find(|o| o.0 == w.0) {
            None => out.push(format!("new window 0x{:x} {} \"{}\", {}", w.0, w.1, short(&w.2), at(w.0))),
            Some(o) if o.3 != w.3 => out.push(format!("0x{:x} now {}", w.0, at(w.0))),
            Some(o) if o.4 != w.4 => out.push(format!("0x{:x} {}", w.0, if w.4 { "minimized" } else { "restored" })),
            Some(_) => {}
        }
    }
    for o in &old.wins {
        if !new.wins.iter().any(|w| w.0 == o.0) {
            out.push(format!("closed 0x{:x} {} \"{}\"", o.0, o.1, short(&o.2)));
        }
    }
    for m in new.taken.iter().filter(|m| !old.taken.contains(m)) {
        out.push(format!("the user took over test monitor {m}: your input there is refused until they hand it back"));
    }
    for m in old.taken.iter().filter(|m| !new.taken.contains(m)) {
        out.push(format!("the user handed test monitor {m} back: it is yours again (look before acting)"));
    }
    if old.focus != new.focus {
        out.push(match new.wins.iter().find(|w| w.0 == new.focus) {
            Some(w) => format!("focus now 0x{:x} {} \"{}\"", w.0, w.1, short(&w.2)),
            None => "no window focused".into(),
        });
    }
    if out.len() > 6 {
        let more = out.len() - 5;
        out.truncate(5);
        out.push(format!("{more} more changes (desktop_state shows all)"));
    }
    out
}

/// Remembers what `client` now knows (desktop_state shows everything: nothing to report after it).
pub fn remember(app: &mut App, client: u64) {
    let now = seen_now(app, client);
    app.cap.agent.seen.insert(client, now);
}

/// An error reply told the client of a takeover ("the user has control"): only the takeover counts
/// as known (window changes still come with the next reply), so the hand-back is reported later.
pub fn note_taken(app: &mut App, client: u64) {
    let now = seen_now(app, client).taken;
    if let Some(s) = app.cap.agent.seen.get_mut(&client) {
        s.taken = now;
    }
}

/// Puts what changed since the client's previous reply in front of an MCP reply's text.
pub fn with_changes(app: &mut App, client: u64, v: &mut Json) {
    let now = seen_now(app, client);
    let Some(old) = app.cap.agent.seen.insert(client, now.clone()) else { return };
    if old.scope != now.scope {
        return;
    }
    let changes = seen_changes(app, &old, &now);
    if changes.is_empty() {
        return;
    }
    if let Some(t) = v.get("text").and_then(Json::as_str) {
        v["text"] = json!(format!("[since your last call: {}]\n{t}", changes.join("; ")));
    }
}

/// The client cancelled its deferred request `req`: a question still waiting for the user is dropped
/// (no reply follows: the client expects none), running waits and sequences stop at their next check.
pub fn cancel(app: &mut App, client: u64, req: u64) {
    if !app.cap.agent.deferred.contains(&(client, req)) {
        return;
    }
    let mine = |p: &Pending| {
        matches!(p.kind, PendingKind::Mcp { client: c, req: r, .. } | PendingKind::Grant { client: c, req: r, .. }
            if c == client && r == req)
    };
    if let Some(s) = app.core.ai.session.as_mut() {
        let queued = s.queue.len();
        s.queue.retain(|p| !mine(p));
        let current = s.pending.as_ref().is_some_and(mine);
        if current {
            s.pending = None;
            super::next_pending(app);
        }
        if current || app.core.ai.session.as_ref().is_some_and(|s| s.queue.len() != queued) {
            app.cap.agent.deferred.remove(&(client, req));
            return;
        }
    }
    app.cap.agent.cancelled.insert((client, req));
}

pub fn client_gone(app: &mut App, client: u64) {
    // Keys or buttons an agent held must not stay down after its connection ends.
    if app.cap.agent.grants.contains_key(&client) {
        crate::capture::control::release_all(app);
    }
    crate::capture::testmon::client_gone(app, client);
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

#[cfg(test)]
mod confirm_tests {
    use super::{Call, ai_must_ask, run_of, sensitive};
    use serde_json::json;

    fn c(name: &str, params: serde_json::Value) -> Call {
        Call { name: name.into(), params }
    }

    #[test]
    fn panel_connection_by_group_and_binary() {
        use crate::procid::Proc;
        use std::os::unix::process::CommandExt;
        // A "run": its own group leader (as claude.rs starts claude), with a shell child that
        // starts `sleep` through a wrapper (more than two steps down) and a `sh` of its own.
        let mut run = crate::spawn::command("sh")
            .args(["-c", "sh -c 'sleep 5 & echo $!; wait' & sleep 5 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut out = std::io::BufReader::new(run.stdout.take().unwrap());
        let mut pids = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut out, &mut line).unwrap();
            pids.push(line.trim().parse::<i32>().unwrap());
        }
        // `echo $!` can come before the child's exec: wait until both run sleep.
        let is_sleep = |p: i32| std::fs::read_link(format!("/proc/{p}/exe")).is_ok_and(|e| e.ends_with("sleep"));
        for _ in 0..200 {
            if pids.iter().all(|&p| is_sleep(p)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let leader = Proc::of(run.id() as i32).unwrap();
        let deep = Proc::of(pids[0]).unwrap();
        let runs = [(leader, 7u64)];
        let sleep = std::fs::read_link(format!("/proc/{}/exe", deep.pid)).unwrap();
        // The binary decides: as `sleep` it counts at any depth, as luneo it doesn't.
        assert_eq!(run_of(deep, &runs, &sleep), Some(7));
        assert_eq!(run_of(Proc::of(pids[1]).unwrap(), &runs, &sleep), Some(7));
        assert_eq!(run_of(deep, &runs, std::path::Path::new("/proc/self/exe")), None);
        // The leader itself isn't its own proxy; a stale start time of the leader or the peer
        // (a reused pid) counts for nothing.
        assert_eq!(run_of(leader, &runs, &sleep), None);
        assert_eq!(run_of(deep, &[(Proc { start: leader.start + 1, ..leader }, 7)], &sleep), None);
        assert_eq!(run_of(Proc { start: deep.start + 1, ..deep }, &runs, &sleep), None);
        // A process outside the group (this test) doesn't count either.
        let me = Proc::of(std::process::id() as i32).unwrap();
        assert_eq!(run_of(me, &runs, &std::fs::read_link("/proc/self/exe").unwrap()), None);
        // SAFETY: kill the test's own process group.
        unsafe { libc::kill(-leader.pid, libc::SIGKILL) };
        let _ = run.wait();
    }

    #[test]
    fn what_asks_first() {
        assert!(sensitive(&c("config.set", json!({ "key": "hypr.autostart", "value": [] }))));
        assert!(sensitive(&c("config.set", json!({ "key": "ai.providers.x.url", "value": "http://x" }))));
        assert!(sensitive(&c("keys.bind", json!({}))));
        assert!(sensitive(&c("autostart.set", json!({}))));
        assert!(sensitive(&c("config.set", json!({ "key": "autostart", "value": [{ "cmd": "x" }] }))));
        assert!(sensitive(&c("config.set", json!({ "key": "env.LD_PRELOAD", "value": "/x.so" }))));
        assert!(!sensitive(&c("config.set", json!({ "key": "panel.visualizer", "value": true }))));
        assert!(!sensitive(&c("config.set", json!({ "key": "aim", "value": 1 }))));
        // Parents of a sensitive key hold it: setting or removing them changes it too.
        let autostart = json!({ "autostart": [{ "cmd": "x" }] });
        assert!(sensitive(&c("config.set", json!({ "key": "hypr", "value": autostart }))));
        assert!(sensitive(&c("config.unset", json!({ "key": "hypr" }))));
        assert!(sensitive(&c("config.set", json!({ "key": "notify", "value": { "rule": [] } }))));
        assert!(sensitive(&c("config.unset", json!({ "key": " notify " }))));
        assert!(sensitive(&c("config.set", json!({ "key": "", "value": 1 }))));
        assert!(!sensitive(&c("config.set", json!({ "key": "notify.dnd", "value": true }))));
        assert!(!sensitive(&c("config.set", json!({ "key": "hyprx", "value": 1 }))));
        // Anything under [hypr] can start programs (workspace rules' on_created_empty, exec binds …).
        let rule = json!([{ "workspace": "9", "on_created_empty": "kitty" }]);
        assert!(sensitive(&c("config.set", json!({ "key": "hypr.workspace_rule", "value": rule }))));
        assert!(sensitive(&c("config.set", json!({ "key": "hypr.misc.disable_logo", "value": true }))));
        assert!(sensitive(&c("config.set", json!({ "key": "desktop.terminal", "value": "x" }))));
        assert!(sensitive(&c("config.set", json!({ "key": "bind", "value": [{ "keys": "SUPER + J", "exec": "x" }] }))));
        assert!(sensitive(&c("config.unset", json!({ "key": "desktop" }))));
        assert!(sensitive(&c("config.set", json!({ "key": "template", "value": [] }))));
        assert!(!sensitive(&c("config.set", json!({ "key": "desktop.zoom_step", "value": 0.5 }))));
        assert!(sensitive(&c("apps.default", json!({ "category": "browser", "app": "x" }))));
        assert!(sensitive(&c("agents.claude_limits", json!({ "on": true }))));
        assert!(sensitive(&c("config.set", json!({ "key": "palette.web_search", "value": "https://x/?q={q}" }))));
        assert!(!sensitive(&c("keyboard.layout", json!({ "layout": "de" }))));
        assert!(sensitive(&c("notify.mute", json!({ "app": "x" }))));
        let item = |target: serde_json::Value| c("item.add", json!({ "source": "a", "title": "t", "target": target }));
        assert!(!sensitive(&c("item.add", json!({ "source": "a", "title": "t" }))));
        assert!(!sensitive(&item(json!({ "window": "0x1" }))));
        assert!(sensitive(&item(json!({ "command": "true" }))));
        assert!(sensitive(&item(json!({ "open": "/tmp/x" }))));
        assert!(sensitive(&item(json!({ "run": ["config.set", { "key": "hypr.exec", "value": [] }] }))));
        assert!(sensitive(&item(json!({ "run": ["app.run", { "command": "true" }] }))));
        assert!(!sensitive(&item(json!({ "run": ["audio.volume", { "value": 10 }] }))));
        assert!(sensitive(&item(json!({ "bogus": 1 }))));
        assert!(ai_must_ask(&c("app.run", json!({ "command": "true" }))));
        assert!(ai_must_ask(&c("system.reboot", json!({}))));
        assert!(!ai_must_ask(&c("window.close", json!({}))));
        assert!(ai_must_ask(&c("window.close_all", json!({}))));
        assert!(ai_must_ask(&c("notify.reply", json!({}))));
        assert!(!ai_must_ask(&c("audio.volume", json!({ "value": 30 }))));
        assert!(!ai_must_ask(&c("window.focus", json!({}))));
    }
}
