//! Curated desktop state for clients that only show it (schema `state/1`; luneodeck H001, the
//! Stream Deck daemon): method `state` returns every area, events `state.<area>` carry the whole
//! area again after a change.
//!
//! Changes are pushed, not polled: the modules that own the data call [`touch`], which (only
//! while someone subscribed to `state.*`) compares every area with what was sent last, at most
//! every [`GAP`]. Without a subscriber `touch` returns at once: no idle cost.

use std::collections::HashMap;
use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;

pub const SCHEMA: &str = "state/1";
pub const AREAS: [&str; 4] = ["agents", "notify", "capture", "dictation"];
/// Shortest time between two events of one area (debounce).
const GAP: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct Sync {
    /// Area JSON as last sent (empty while nobody listens).
    sent: HashMap<&'static str, Json>,
    /// A comparison is due (timer running).
    due: bool,
}

/// Every area plus the schema.
pub fn snapshot(app: &App) -> Json {
    let mut v = json!({ "schema": SCHEMA });
    for a in AREAS {
        v[a] = area(app, a);
    }
    v
}

fn area(app: &App, name: &str) -> Json {
    match name {
        "agents" => agents(app),
        "notify" => json!({ "dnd": app.core.config.notify.dnd, "live": crate::notify::live_count(app) }),
        "capture" => capture(app),
        "dictation" => dictation(app),
        _ => Json::Null,
    }
}

/// Last path component of `~/projects/x` (never the full path).
pub fn project(dir: &str) -> &str {
    dir.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Phase names of `state/1` (stable, unlike the panel's labels).
fn phase(p: crate::agents::Phase) -> &'static str {
    use crate::agents::Phase::*;
    match p {
        Working => "working",
        NeedsYou => "needs_you",
        Done => "done",
        Other => "other",
    }
}

/// Seconds since the epoch of a millisecond time.
fn secs(ms: u64) -> u64 {
    ms / 1000
}

fn agents(app: &App) -> Json {
    let a = &app.core.agents;
    let asks: Vec<Json> = a
        .asks
        .iter()
        .map(|q| {
            let s = a.list.iter().find(|s| s.session_id == q.session_id);
            json!({
                "session": q.session_id,
                "pid": s.map(|s| s.pid),
                "project": s.map(|s| project(&s.dir)),
                "tool": q.tool,
                "target": q.target,
                "since": secs(q.since),
            })
        })
        .collect();
    json!({
        "asks": asks,
        "sessions": a.list.iter().map(|s| json!({
            "pid": s.pid, "session": s.session_id, "name": s.name, "project": project(&s.dir), "phase": phase(s.phase), "since": secs(s.since),
        })).collect::<Vec<_>>(),
    })
}

fn capture(app: &App) -> Json {
    let v = crate::capture::video::state(app);
    let since = v["seconds"].as_f64().map(|s| secs(crate::journal::now_ms().saturating_sub((s * 1000.0) as u64)));
    json!({ "recording": since, "since": since, "paused": v["state"] == "paused" })
}

/// `recording`: start time (s) while recording, else null.
fn dictation(app: &App) -> Json {
    let (rec, busy) = crate::dictate::recording(app);
    let since = rec.map(|d| secs(crate::journal::now_ms().saturating_sub(d.as_millis() as u64)));
    json!({ "recording": since, "since": since, "busy": busy, "enabled": app.core.config.dictation.enabled })
}

// ---------------------------------------------------------------------------------------------
// Events

fn wanted(app: &App, area: &str) -> bool {
    crate::ipc::wants(app, &format!("state.{area}"))
}

/// Data behind an area may have changed: compare soon (nothing while nobody listens).
pub fn touch(app: &mut App) {
    if app.core.state.due || !crate::ipc::wants(app, "state.") {
        return;
    }
    app.core.state.due = true;
    let _ = app.handle().insert_source(Timer::from_duration(GAP), |_, _, app: &mut App| {
        app.core.state.due = false;
        flush(app);
        TimeoutAction::Drop
    });
}

/// Sends `state.<area>` for every listened-to area that differs from what was sent.
fn flush(app: &mut App) {
    for a in AREAS {
        if !wanted(app, a) {
            continue;
        }
        let now = area(app, a);
        if app.core.state.sent.get(a) == Some(&now) {
            continue;
        }
        app.core.state.sent.insert(a, now.clone());
        crate::ipc::broadcast(app, &format!("state.{a}"), now);
    }
}

/// Subscriptions changed (subscribe, client gone): forget the sent areas when nobody listens
/// any more; the first listener's baseline is the state now (what `state` gave it).
pub fn subs_changed(app: &mut App) {
    if !crate::ipc::wants(app, "state.") {
        app.core.state.sent.clear();
    } else if app.core.state.sent.is_empty() {
        for a in AREAS {
            let v = area(app, a);
            app.core.state.sent.insert(a, v);
        }
    }
}

pub fn introspect(app: &App) -> Json {
    let s = &app.core.state;
    json!({ "listening": crate::ipc::wants(app, "state."), "due": s.due, "sent": s.sent.keys().collect::<Vec<_>>() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_is_the_last_part() {
        assert_eq!(project("~/projects/luneo"), "luneo");
        assert_eq!(project("/home/user/x/"), "x");
        assert_eq!(project("plain"), "plain");
    }
}
