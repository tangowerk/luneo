//! Calls over luneod's socket from a coding agent's shell (`luneo run …`, `luneo introspect`): treated like the agent's
//! MCP connection. Actions need the grant the user gave that agent over MCP, with its scope; without one, reading gives
//! the structure only (no titles, session texts or journal). Calls that ask the user each time are MCP's (its popup
//! needs the connection). A test desktop is open, as for MCP.

use serde_json::Value as Json;

use crate::ai::scope::Scope;
use crate::app::App;
use luneo_proto::{Call, Error, code};

/// Who calls: nobody special, an agent's shell without a grant, or one whose agent holds a grant.
pub enum Caller {
    Free,
    Ungranted,
    Granted { mcp: u64, scope: Scope, agent: String },
}

/// The caller behind socket client `client`.
pub fn caller(app: &mut App, client: u64) -> Caller {
    // A test desktop is open; with LUNEO_GUEST_ASK (tests of the grant) it gates like a real one.
    if crate::test_desktop() && std::env::var_os("LUNEO_GUEST_ASK").is_none() {
        return Caller::Free;
    }
    let Some(agent) = crate::ipc::peer_pid(app, client).and_then(crate::events::agent_above) else { return Caller::Free };
    // The grant of the same agent process (its `luneo mcp` connection), still in use.
    let found = app.cap.agent.grants.iter().find_map(|(c, g)| {
        let same = g.pid == Some(agent) || g.pid.and_then(crate::events::agent_above) == Some(agent);
        (same && g.last.elapsed() < crate::capture::agent::GRANT_IDLE).then(|| (*c, g.scope.clone(), g.agent.clone()))
    });
    match found {
        Some((mcp, scope, agent)) => Caller::Granted { mcp, scope, agent },
        None => Caller::Ungranted,
    }
}

const NO_GRANT: &str = "this shell runs under a coding agent: the user's grant is needed. Ask with access:request of luneo's MCP server \
                        (scope, project, reason); its grant covers this agent's shell calls too";

fn refuse(msg: impl Into<String>) -> Error {
    Error::new(code::FORBIDDEN, msg)
}

/// Whether the caller may run `call`. Ok(Some(agent)): it runs for that agent (journal origin). A call about the notes of
/// the agent's own project gets that project written in.
pub fn may_run(app: &mut App, client: u64, call: &mut Call) -> Result<Option<String>, Error> {
    let who = caller(app, client);
    if !matches!(who, Caller::Free)
        && own_notes(app, client, call)
    {
        return Ok(Some(match who {
            Caller::Granted { agent, .. } => agent,
            _ => "agent".into(),
        }));
    }
    match who {
        Caller::Free => Ok(None),
        Caller::Ungranted if crate::ai::mcp::free_read(&call.name) => Ok(None),
        Caller::Ungranted => Err(refuse(NO_GRANT)),
        Caller::Granted { mcp, scope, agent } => {
            if let Some(why) = crate::capture::control::sealed(app) {
                return Err(refuse(format!("not done: {why}")));
            }
            crate::ai::scope::check(app, mcp, &scope, &crate::ai::tool_name(&call.name), &call.params).map_err(refuse)?;
            if crate::ai::mcp::asks_each_time(call) {
                return Err(refuse(format!("{} asks the user each time: call it as luneo's MCP tool, not from the shell", call.name)));
            }
            Ok(Some(agent))
        }
    }
}

/// Whether `call` needs no grant because it is about the notes of the directory the client's coding agent works in.
pub fn own_notes(app: &App, client: u64, call: &mut Call) -> bool {
    let agent = crate::ipc::peer_pid(app, client).and_then(crate::events::agent_above);
    agent.is_some_and(|pid| crate::appinfo::notes::own_project(pid, call))
}

/// Whether the caller sees everything (`None`: yes) or only the structure.
pub fn sees_all(app: &mut App, client: u64) -> bool {
    match caller(app, client) {
        Caller::Free => true,
        Caller::Ungranted => false,
        Caller::Granted { scope, .. } => scope.whole_view(),
    }
}

/// Refuses what has no structure-only form (journal, undo, event subscriptions, reload) without a grant over everything.
pub fn needs_all(app: &mut App, client: u64, what: &str) -> Result<(), Error> {
    if sees_all(app, client) { Ok(()) } else { Err(refuse(format!("{what}: {NO_GRANT}"))) }
}

/// Areas of introspect and state that are texts of the user's work.
const PRIVATE_AREAS: &[&str] = &["agents", "ai", "journal", "clipboard", "items", "media", "notifications", "notes"];
/// Fields that hold titles, texts, places or names of networks, wherever they are.
const PRIVATE_KEYS: &[&str] =
    &["title", "body", "text", "query", "results", "url", "art", "ssid", "last", "dir", "cwd", "branch", "answer", "ask", "target", "params"];
const HIDDEN: &str = "(hidden: needs the user's grant)";

/// The structure-only form of an introspect or state tree.
pub fn structure(mut v: Json) -> Json {
    if let Some(m) = v.as_object_mut() {
        for k in PRIVATE_AREAS {
            if let Some(x) = m.get_mut(*k) {
                *x = Json::String(HIDDEN.into());
            }
        }
        // The config holds commands, providers and paths; the actions list is public anyway.
        if let Some(x) = m.get_mut("config") {
            *x = Json::String(HIDDEN.into());
        }
    }
    hide(&mut v, true);
    v
}

fn hide(v: &mut Json, top: bool) {
    match v {
        Json::Object(m) => {
            for (k, x) in m.iter_mut() {
                // The action list (schemas with `title` fields) is no user data.
                if top && k == "actions" {
                    continue;
                }
                if PRIVATE_KEYS.contains(&k.as_str()) && !x.is_null() && !x.is_boolean() && !x.is_number() {
                    *x = Json::String(HIDDEN.into());
                } else {
                    hide(x, false);
                }
            }
        }
        Json::Array(a) => a.iter_mut().for_each(|x| hide(x, false)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn structure_keeps_shape_and_numbers_but_no_texts() {
        let v = json!({
            "version": "1", "agents": [{ "last": "secret", "dir": "/home/user/x" }], "config": { "ai": { "command": "x" } },
            "wm": { "windows": [{ "id": 3, "app_id": "kitty", "title": "mail from Ann", "w": 800 }] },
            "ui": { "panel": { "open": true }, "search": { "query": "bank", "results": [{ "title": "Bank" }] } },
            "actions": [{ "name": "a.b", "params": { "title": "Params" } }],
        });
        let s = structure(v);
        assert_eq!(s["wm"]["windows"][0], json!({ "id": 3, "app_id": "kitty", "title": HIDDEN, "w": 800 }));
        assert_eq!((s["agents"].as_str(), s["config"].as_str()), (Some(HIDDEN), Some(HIDDEN)));
        assert_eq!(s["ui"]["panel"]["open"], json!(true));
        assert_eq!((s["ui"]["search"]["query"].as_str(), s["ui"]["search"]["results"].as_str()), (Some(HIDDEN), Some(HIDDEN)));
        assert_eq!(s["actions"][0]["params"]["title"], json!("Params"));
        assert!(!s.to_string().contains("secret") && !s.to_string().contains("Ann") && !s.to_string().contains("bank"));
    }
}
