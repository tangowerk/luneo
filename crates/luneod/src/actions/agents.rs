//! Coding agent sessions: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "desktop.agents",
        class: Class::ReadOnly,
        summary: "The coding-agent sessions luneo follows (Claude Code, Antigravity, opencode … as in the Agents app): name, project dir, state (working, waiting for an answer, done), their terminal window address, what each is doing, its open question and last text; plus what agents did on this desktop lately (their clicks, keys and other tool calls, newest first) and the newest undoable changes with who made them",
        schema: schema::<AgentsParams>,
        run: desktop_agents,
        guest: true,
    },
    Def {
        name: "agents.claude_limits",
        class: Class::Reversible,
        summary: "Show Claude Code's subscription limits in the Agents window: on puts luneo's status line command into Claude Code's settings (the user's own one keeps showing), off gives it back",
        schema: schema::<NotifyDndParams>,
        run: agents_claude_limits,
        guest: false,
    },
    Def {
        name: "session.jump",
        class: Class::ReadOnly,
        summary: "Bring a coding-agent session's terminal to the front (pid from desktop:agents); the user answers it there",
        schema: schema::<AgentPidParams>,
        run: session_jump,
        guest: false, // the guest's own sessions only (guest_fake)
    },
    Def {
        name: "session.view",
        class: Class::ReadOnly,
        summary: "Open what a coding agent shows the user (a view: introspect .agents.views[].view)",
        schema: schema::<ViewParams>,
        run: session_view,
        guest: true, // the guest's own views only
    },
    Def {
        name: "session.mirror",
        class: Class::ReadOnly,
        summary: "Open the mirror of the test monitor a coding-agent session made (watch it, take over)",
        schema: schema::<AgentPidParams>,
        run: session_mirror,
        guest: false,
    },
    Def {
        name: "session.new",
        class: Class::ReadOnly,
        summary: "Open a new coding-agent session (agent: claude, opencode, agy, codex or pi) in the user's terminal in folder dir; luneo then only watches it",
        schema: schema::<SessionNewParams>,
        run: session_new,
        guest: false, // a real agent with the user's account (LUNEO_GUEST_ALLOW=session.new with fake agents on PATH)
    },
    Def {
        name: "access.forget",
        class: Class::Irreversible,
        summary: "Forget the access an agent's program was remembered with in a folder: it has to ask again",
        schema: schema::<ForgetParams>,
        run: access_forget,
        guest: true,
    },
    Def {
        name: "agent.stop",
        class: Class::ReadOnly,
        summary: "Kill switch: end every agent's access (those connections can't ask again) and stop a running palette AI request",
        schema: schema::<Empty>,
        run: agent_stop,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentsParams {
    /// How many recent agent actions and changes (default 15).
    limit: Option<usize>,
}

pub(super) fn desktop_agents(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: AgentsParams = params(p)?;
    let r = crate::agents::report(app, p.limit.unwrap_or(15).clamp(1, 60));
    let n = r["sessions"].as_array().map_or(0, |a| a.len());
    Ok(Outcome { effect: format!("{n} agent sessions"), inverse: None, key: None, state: r })
}

pub(super) fn agents_claude_limits(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let was = crate::agents::claude::statusline_on();
    let on = p.on.unwrap_or(!was);
    let effect = crate::agents::claude::set_statusline(on, dry).map_err(failed)?;
    let inverse = (on != was).then(|| call("agents.claude_limits", json!({ "on": was })));
    Ok(Outcome { effect, inverse, key: Some("agents.claude_limits".into()), state: json!({ "on": on }) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ForgetParams {
    /// The program, as remembered.
    program: String,
    folder: String,
}

pub(super) fn access_forget(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ForgetParams = params(p)?;
    let l = &mut app.cap.agent.remembered;
    let name = l.entries().iter().find(|e| e.program == p.program && e.cwd == p.folder).map(|e| e.name.clone()).ok_or_else(|| failed("nothing remembered there"))?;
    if !dry {
        l.forget(&p.program, &p.folder);
        crate::ai::remember::publish(app);
    }
    Ok(Outcome { effect: format!("{name} in {}: asks again next time", crate::ai::remember::short_dir(&p.folder)), inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AgentPidParams {
    /// The session's process id (introspect .agents.sessions[].pid).
    pid: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionNewParams {
    /// claude, opencode, agy, codex or pi.
    agent: String,
    /// The folder (`~/` allowed).
    dir: String,
}

pub(super) fn session_jump(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AgentPidParams = params(p)?;
    let s = app.core.agents.list.iter().find(|s| s.pid == p.pid).ok_or_else(|| failed(format!("no agent session {}", p.pid)))?;
    let effect = format!("{} {}", if dry { "would jump into" } else { "jumped into" }, s.name);
    if !dry {
        crate::agents::jump(app, p.pid);
    }
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ViewParams {
    /// The view's number.
    view: u64,
}

pub(super) fn session_view(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ViewParams = params(p)?;
    let effect = crate::agents::views::open(app, p.view, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn session_mirror(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AgentPidParams = params(p)?;
    let s = app.core.agents.list.iter().find(|s| s.pid == p.pid).ok_or_else(|| failed(format!("no agent session {}", p.pid)))?;
    let mon = crate::agents::monitor(app, s).ok_or_else(|| failed(format!("{} has no test monitor", s.name)))?;
    let effect = format!("{} the mirror of {mon}", if dry { "would open" } else { "opened" });
    if !dry {
        crate::agents::mirror(app, p.pid);
    }
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn session_new(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SessionNewParams = params(p)?;
    let agent = crate::optional::Agent::parse(&p.agent).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("no agent {:?}", p.agent)))?;
    let effect = crate::agents::new_session(app, agent, &crate::wsdir::expand(p.dir.trim()), dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn agent_stop(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let ai = crate::ai::is_busy(app);
    let n = if dry { app.cap.agent.grants.len() } else { crate::capture::control::stop(app) };
    let also = if ai { " and the palette AI request" } else { "" };
    Ok(Outcome { effect: format!("agent control stopped ({n} agent(s)){also}"), inverse: None, key: None, state: Json::Null })
}
