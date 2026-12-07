//! `sequence`: an external agent's list of tool calls run one after another inside luneod, with
//! pauses, so a demo or a flow has no model round trip (1–3 s of nothing on screen) between steps.
//! Every step goes through the normal MCP call path (grant, guest policy, journal origin); its
//! deferred reply is caught by a hook on the request id instead of going to the client.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::Error;
use serde_json::{Value as Json, json};

use crate::app::App;

pub const TOOL: &str = "sequence";

const MAX_STEPS: usize = 60;
const MAX_PAUSE_MS: f64 = 15_000.0;

/// Request ids of steps: far above any client's own ids.
const HOOK_BASE: u64 = 1 << 60;

pub type Hook = Box<dyn FnOnce(&mut App, Result<Json, Error>)>;

pub fn tool() -> Json {
    json!({
        "name": TOOL,
        "description": "Run several tool calls one after another inside luneo, with pauses, without a model round trip between them (smooth demos and flows: move, click, type, zoom, wait). steps: [{\"do\": \"group:op\" (e.g. \"mouse:move\", \"keyboard:type\", \"desktop:zoom\", \"panel:show\") plus that op's parameters, \"pause_ms\": wait after it}]; a step with only pause_ms just waits. Stops at the first failing step. Returns every step's result and the images of the last step that returned some (pass screenshot: true on the last step to see the end state). At most 60 steps, pause_ms ≤ 15000.",
        "inputSchema": { "type": "object", "properties": {
            "steps": { "type": "array", "items": { "type": "object", "properties": {
                "do": { "type": "string", "description": "group:op, e.g. mouse:click" },
                "pause_ms": { "type": "number" }
            } } }
        }, "required": ["steps"] }
    })
}

struct Run {
    client: u64,
    req: u64,
    agent: Option<String>,
    steps: Vec<Json>,
    next: usize,
    lines: Vec<String>,
    images: Json,
    start: std::time::Instant,
}

/// Starts a sequence (the connection has the grant).
pub fn start(app: &mut App, client: u64, req: u64, args: Json) {
    let steps = match args.get("steps").and_then(Json::as_array) {
        Some(s) if !s.is_empty() => s.clone(),
        _ => return finish_with(app, client, req, "steps: give at least one step", true),
    };
    if steps.len() > MAX_STEPS {
        return finish_with(app, client, req, &format!("at most {MAX_STEPS} steps"), true);
    }
    for (i, s) in steps.iter().enumerate() {
        let Some(o) = s.as_object() else {
            return finish_with(app, client, req, &format!("step {}: not an object", i + 1), true);
        };
        match o.get("do").map(|d| d.as_str()) {
            Some(Some(d)) if d == TOOL || d.starts_with("sequence:") => {
                return finish_with(app, client, req, &format!("step {}: no sequence inside a sequence", i + 1), true);
            }
            Some(Some(_)) | None => {}
            Some(None) => return finish_with(app, client, req, &format!("step {}: do must be a string", i + 1), true),
        }
        if o.get("do").is_none() && o.keys().any(|k| k != "pause_ms") {
            return finish_with(app, client, req, &format!("step {}: parameters without \"do\"", i + 1), true);
        }
    }
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone());
    let run = Run { client, req, agent, steps, next: 0, lines: Vec::new(), images: json!([]), start: std::time::Instant::now() };
    step(app, run);
}

fn finish_with(app: &mut App, client: u64, req: u64, text: &str, is_error: bool) {
    crate::ipc::reply(app, client, req, Ok(json!({ "text": text, "is_error": is_error })));
}

fn done(app: &mut App, run: Run, error: Option<String>) {
    let total = run.steps.len();
    let mut text = run.lines.join("\n");
    let is_error = error.is_some();
    if let Some(e) = error {
        text.push_str(&format!("\nstopped: {e}"));
        match total - run.next {
            0 => {}
            1 => text.push_str(&format!(" (step {total} not run)")),
            _ => text.push_str(&format!(" (steps {}–{total} not run)", run.next + 1)),
        }
    }
    text.push_str(&format!("\n{} of {total} steps in {:.1} s", run.lines.len(), run.start.elapsed().as_secs_f64()));
    let v = json!({ "text": text, "is_error": is_error, "images": run.images });
    crate::ipc::reply(app, run.client, run.req, Ok(v));
}

fn step(app: &mut App, mut run: Run) {
    if run.next >= run.steps.len() {
        return done(app, run, None);
    }
    if !app.cap.agent.grants.contains_key(&run.client) {
        return done(app, run, Some("desktop control for this connection ended".into()));
    }
    let i = run.next;
    let mut s = run.steps[i].clone();
    let pause = s.get("pause_ms").and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, MAX_PAUSE_MS);
    let obj = s.as_object_mut().expect("checked in start");
    obj.remove("pause_ms");
    let Some(what) = obj.remove("do").and_then(|d| d.as_str().map(String::from)) else {
        run.lines.push(format!("{}. paused {pause:.0} ms", i + 1));
        run.next += 1;
        return after(app, run, pause);
    };
    let (tool, mut args) = match what.split_once(':') {
        Some((g, op)) => (g.to_string(), {
            let mut a = Json::Object(obj.clone());
            a["op"] = json!(op);
            a
        }),
        None => (what.clone(), Json::Object(obj.clone())),
    };
    if args.as_object().is_some_and(|o| o.is_empty()) {
        args = json!({});
    }
    let id = HOOK_BASE + app.cap.agent.hook_seq;
    app.cap.agent.hook_seq += 1;
    let params = json!({ "tool": tool, "args": args, "agent": run.agent, "profile": "full" });
    let client = run.client;
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some((run, what.clone(), pause))));
    let s2 = slot.clone();
    app.cap.agent.hooks.insert(
        id,
        Box::new(move |app: &mut App, r| {
            if let Some((run, what, pause)) = s2.borrow_mut().take() {
                stepped(app, run, &what, pause, r);
            }
        }),
    );
    if let Some(r) = super::mcp::call(app, client, id, params) {
        app.cap.agent.hooks.remove(&id);
        if let Some((run, what, pause)) = slot.borrow_mut().take() {
            stepped(app, run, &what, pause, r);
        }
    }
}

fn stepped(app: &mut App, mut run: Run, what: &str, pause: f64, r: Result<Json, Error>) {
    let i = run.next;
    run.next += 1;
    let (text, is_error, imgs) = match r {
        Ok(v) => (v["text"].as_str().unwrap_or("").to_string(), v["is_error"].as_bool().unwrap_or(false), v["images"].clone()),
        Err(e) => (e.message, true, Json::Null),
    };
    if imgs.as_array().is_some_and(|a| !a.is_empty()) {
        run.images = imgs;
    }
    run.lines.push(format!("{}. {what}: {}", i + 1, text.lines().next().unwrap_or("")));
    if is_error {
        // The whole text of the failing step: it may explain (pause, confirmation …).
        let rest: Vec<&str> = text.lines().skip(1).collect();
        let why = if rest.is_empty() { format!("step {} failed", i + 1) } else { format!("step {} failed: {}", i + 1, rest.join(" ")) };
        return done(app, run, Some(why));
    }
    after(app, run, pause);
}

fn after(app: &mut App, run: Run, pause: f64) {
    if pause <= 0.0 {
        return step(app, run);
    }
    let mut run = Some(run);
    let t = Timer::from_duration(Duration::from_secs_f64(pause / 1000.0));
    let r = app.handle().insert_source(t, move |_, _, app: &mut App| {
        if let Some(run) = run.take() {
            step(app, run);
        }
        TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: sequence timer: {e}");
    }
}

/// A late reply to a step's request id: goes to its sequence, not to a client.
pub fn take_hook(app: &mut App, id: u64) -> Option<Hook> {
    if id < HOOK_BASE {
        return None;
    }
    app.cap.agent.hooks.remove(&id)
}
