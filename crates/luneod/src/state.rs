//! Curated desktop state for clients that only show it (B-115, schema `state/1`): the tablet
//! companion through `luneo-bridge`, a status bar … Method `state` returns every area; events
//! `state.<area>` carry the whole area again after a change.
//!
//! Changes are pushed, not polled: the modules that own the data call [`touch`], which (only
//! while someone subscribed to `state.*`) compares every area with what was sent last, at most
//! every [`GAP`]. The load meters are sampled every [`LOAD_EVERY`] only while someone subscribed
//! to `state.load`; that tick also re-checks the other areas, in case a change slipped by.

use std::collections::HashMap;
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;

pub const SCHEMA: &str = "state/1";
pub const AREAS: [&str; 8] = ["agents", "media", "audio", "load", "system", "notify", "lock", "capture"];
/// Shortest time between two events of one area (debounce).
const GAP: Duration = Duration::from_millis(250);
const LOAD_EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Sync {
    /// Area JSON as last sent (empty while nobody listens).
    sent: HashMap<&'static str, Json>,
    /// A comparison is due (timer running).
    due: bool,
    /// Load sampling for `state.load` (its own meters: the card's keep their own baseline).
    load: crate::status::Load,
    load_timer: Option<RegistrationToken>,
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
        "media" => crate::media::brief(app),
        "audio" => audio(app),
        "load" => load(&app.core.state.load),
        "system" => system(app),
        "notify" => notify(app),
        "lock" => json!({ "state": app.core.lock.state }),
        "capture" => capture(app),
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

fn agents(app: &App) -> Json {
    let a = &app.core.agents;
    json!({
        "sessions": a.list.iter().map(|s| json!({
            "id": s.pid, "name": s.name, "project": project(&s.dir), "phase": phase(s.phase), "since": s.since / 1000,
        })).collect::<Vec<_>>(),
        "asks": a.asks.len(),
    })
}

fn audio(app: &App) -> Json {
    let Some(a) = &app.core.audio else { return Json::Null };
    let st = a.state();
    let level = |t: &str, list: &str| {
        let l = &st[t];
        if l.is_null() {
            return Json::Null;
        }
        let desc = st[list].as_array().and_then(|v| v.iter().find(|d| d["name"] == l["node"])).map(|d| d["desc"].clone());
        json!({ "percent": l["percent"], "muted": l["muted"], "desc": desc.unwrap_or(Json::Null) })
    };
    let devices = |list: &str| {
        st[list]
            .as_array()
            .map(|v| v.iter().map(|d| json!({ "name": d["name"], "desc": d["desc"], "default": d["default"] })).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    json!({
        "output": level("output", "outputs"),
        "input": level("input", "inputs"),
        "outputs": devices("outputs"),
        "inputs": devices("inputs"),
    })
}

/// Load values rounded to whole percent (as 0–1): finer changes are noise.
fn load(l: &crate::status::Load) -> Json {
    let r = |v: f32| (v * 100.0).round() as f64 / 100.0;
    json!({ "cpu": r(l.cpu.value), "ram": r(l.ram.value), "gpu": l.gpu.map(|g| r(g.value)) })
}

fn system(app: &App) -> Json {
    let Some(sb) = &app.core.sysbus else { return Json::Null };
    let s = &sb.state;
    let tailscale = s.vpns.iter().find(|v| v.name.starts_with("tailscale")).map(|v| v.up);
    json!({
        "battery": s.battery.as_ref().map(|b| json!({ "percent": b.percent, "charging": b.charging, "plugged": b.plugged })),
        "net": s.net.as_ref().map(|n| json!({ "kind": n.kind, "name": n.name, "strength": n.strength })),
        "vpns": s.vpns.iter().filter(|v| !v.name.starts_with("tailscale")).map(|v| json!({ "name": v.name, "up": v.up })).collect::<Vec<_>>(),
        "tailscale": tailscale,
    })
}

/// The panel's items in short: no commands or paths (`target`), no notification internals.
pub fn item(i: &Json) -> Json {
    json!({
        "id": i["id"], "kind": i["kind"], "source": i["source"], "app": i["notif"]["app"].as_str().or(i["source"].as_str()),
        "title": i["title"], "body": i["body"], "urgency": i["urgency"], "created": i["created"], "read": i["read"],
        "dismissable": i["dismissable"],
    })
}

fn notify(app: &App) -> Json {
    let items = json!(app.core.items.all());
    json!({
        "dnd": app.core.config.notify.dnd,
        "live": crate::notify::live_count(app),
        "items": items.as_array().map(|v| v.iter().map(item).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

fn capture(app: &App) -> Json {
    let v = crate::capture::video::state(app);
    let recording = !v.is_null();
    let since = v["seconds"].as_f64().map(|s| crate::journal::now_ms().saturating_sub((s * 1000.0) as u64) / 1000);
    json!({ "recording": recording, "paused": v["state"] == "paused", "since": since })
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

/// Before a `state` call: the load meters are only sampled for `state.load` listeners, else
/// once now (the CPU value then averages since the previous sample).
pub fn fresh_load(app: &mut App) {
    if app.core.state.load_timer.is_none() {
        app.core.state.load.sample();
    }
}

/// Subscriptions changed (subscribe, client gone): start or stop the load sampling, forget the
/// sent areas when nobody listens any more.
pub fn subs_changed(app: &mut App) {
    if !crate::ipc::wants(app, "state.") {
        app.core.state.sent.clear();
    } else if app.core.state.sent.is_empty() {
        // First listener: what it got from `state` is the baseline.
        for a in AREAS {
            let v = area(app, a);
            app.core.state.sent.insert(a, v);
        }
    }
    let load = wanted(app, "load");
    match (load, app.core.state.load_timer.is_some()) {
        (true, false) => {
            app.core.state.load.reset();
            app.core.state.load.sample();
            let t = app.handle().insert_source(Timer::from_duration(LOAD_EVERY), |_, _, app: &mut App| {
                if !wanted(app, "load") {
                    app.core.state.load_timer = None;
                    return TimeoutAction::Drop;
                }
                app.core.state.load.sample();
                flush(app);
                TimeoutAction::ToDuration(LOAD_EVERY)
            });
            app.core.state.load_timer = t.ok();
        }
        (false, true) => {
            if let Some(t) = app.core.state.load_timer.take() {
                app.handle().remove(t);
            }
        }
        _ => {}
    }
}

/// Longest side of a cover sent by `media.art`.
const ART_MAX: u32 = 512;

/// `media.art {art_id}` → `{art_id, mime, width, height, data}` (JPEG, base64), on a thread;
/// the reply comes later through [`crate::ipc::reply`].
pub fn art(app: &mut App, client: u64, req: u64, params: Json) {
    use luneo_proto::{Error, code};
    let Some(id) = params["art_id"].as_str().map(str::to_string) else {
        return crate::ipc::reply(app, client, req, Err(Error::new(code::INVALID_PARAMS, "art_id: missing")));
    };
    let Some(file) = crate::media::art_by_id(app, &id) else {
        return crate::ipc::reply(app, client, req, Err(Error::new(code::UNAVAILABLE, format!("no cover {id}"))));
    };
    crate::capture::out::background(
        app,
        "luneo-art",
        move || -> Result<Json, String> {
            let data = crate::images::read_limited(&file)?;
            let raw = crate::images::decode(&data)?;
            let shot = crate::capture::wl::Shot { w: raw.w, h: raw.h, px: raw.px };
            let k = (ART_MAX as f64 / shot.w.max(shot.h) as f64).min(1.0);
            let (w, h) = (((shot.w as f64 * k).round() as u32).max(1), ((shot.h as f64 * k).round() as u32).max(1));
            let small = crate::capture::agent::resample(&shot, w, h);
            let jpeg = crate::capture::agent::jpeg(&small)?;
            Ok(json!({ "art_id": id, "mime": "image/jpeg", "width": w, "height": h, "data": crate::capture::agent::base64(&jpeg) }))
        },
        move |app, r| crate::ipc::reply(app, client, req, r.map_err(|e| Error::new(code::FAILED, e))),
    );
}

pub fn introspect(app: &App) -> Json {
    let s = &app.core.state;
    json!({ "listening": crate::ipc::wants(app, "state."), "load_sampling": s.load_timer.is_some(), "sent": s.sent.keys().collect::<Vec<_>>() })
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

    #[test]
    fn items_lose_targets() {
        let i = json!({ "id": "n1", "kind": "notice", "source": "kitty", "title": "T", "body": "B", "target": { "command": "rm x" },
            "notif": { "app": "kitty", "nid": 1 }, "read": false });
        let v = item(&i);
        assert!(v.get("target").is_none() && v.get("notif").is_none());
        assert_eq!(v["app"], "kitty");
        assert_eq!(v["body"], "B");
    }
}
