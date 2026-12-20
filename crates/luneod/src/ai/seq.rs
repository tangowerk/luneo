//! `sequence`: an external agent's list of tool calls run one after another inside luneod, with
//! pauses, so a demo or a flow has no model round trip (1–3 s of nothing on screen) between steps.
//! Every step goes through the normal MCP call path (grant, guest policy, journal origin); its
//! deferred reply is caught by a hook on the request id instead of going to the client.

use std::collections::{HashMap, HashSet};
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
        "description": "Run several tool calls one after another inside luneo, with pauses, without a model round trip between them (smooth demos and flows: move, click, type, zoom, wait). steps: [{\"do\": \"group:op\" (e.g. \"mouse:move\", \"keyboard:type\", \"desktop:zoom\", \"panel:show\") plus that op's parameters, \"pause_ms\": wait after it}]; a step with only pause_ms (no do) just waits. Any step may take screenshot: true (a picture of the monitor ~0.4 s after it, after its glide when it has duration_ms; `output` to pick one) whether or not its op has that field. Each step's line says how long it took. Input steps wait for the user's input pause (wait_idle) unless the sequence or the step says wait_idle: false. A step with \"as\": \"name\" keeps the first window address its result names (app:exec, window:wait, window:find …); later steps use it as \"$name\" in any string parameter (e.g. \"window\": \"$term\"). Stops at the first failing step. Returns every step's whole result (each capped at 80 lines, the last step complete) and the images of the last step that returned some. At most 60 steps, pause_ms ≤ 15000.",
        "inputSchema": { "type": "object", "properties": {
            "steps": { "type": "array", "items": { "type": "object", "properties": {
                "do": { "type": "string", "description": "group:op, e.g. mouse:click" },
                "pause_ms": { "type": "number" },
                "screenshot": { "type": "boolean", "description": "a screenshot after this step, for any op" },
                "as": { "type": "string", "description": "keep the first window address of this step's result as $<as> for later steps and later sequences of this connection" }
            } } },
            "wait_idle": { "type": "boolean", "description": "default true: input steps wait (≤ 30 s each) while the user is using mouse or keyboard instead of failing" }
        }, "required": ["steps"] }
    })
}

struct Run {
    client: u64,
    /// Input steps wait for the user's input pause unless they say otherwise.
    wait_idle: bool,
    /// Parameter names of every internal tool (generic step fields go only where they fit).
    params: HashMap<String, HashSet<String>>,
    req: u64,
    agent: Option<String>,
    steps: Vec<Json>,
    next: usize,
    lines: Vec<String>,
    images: Json,
    start: std::time::Instant,
    /// When the running step began (its duration goes into its line, Take 9 #65).
    step_at: std::time::Instant,
    /// Window addresses kept by steps with `as`: name → address.
    vars: HashMap<String, String>,
    /// A step resumed this connection's recording: a failure pauses it again (Take 10 #90).
    resumed: bool,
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
            Some(Some(d)) if !d.contains(':') && ["pause", "pause_ms", "wait", "sleep", "delay"].contains(&d) => {
                return finish_with(app, client, req, &format!("step {}: a pause step is {{\"pause_ms\": N}} without \"do\"", i + 1), true);
            }
            Some(Some(_)) | None => {}
            Some(None) => return finish_with(app, client, req, &format!("step {}: do must be a string", i + 1), true),
        }
        if o.get("as").is_some_and(|a| !a.as_str().is_some_and(|a| a.starts_with(|c: char| c.is_alphabetic() || c == '_') && a.chars().all(|c| c.is_alphanumeric() || c == '_'))) {
            return finish_with(app, client, req, &format!("step {}: as must be a name (a letter, then letters, digits, _)", i + 1), true);
        }
        if o.get("do").is_none() && o.keys().any(|k| !["pause_ms", "screenshot", "output"].contains(&k.as_str())) {
            return finish_with(app, client, req, &format!("step {}: parameters without \"do\"", i + 1), true);
        }
    }
    // A pause with a screenshot (Take 10 #81): the pause, then a picture.
    let steps: Vec<Json> = steps
        .into_iter()
        .flat_map(|s| {
            if s.get("do").is_none() && s.get("screenshot").and_then(Json::as_bool) == Some(true) {
                let mut shot = json!({ "do": "screen:capture" });
                if let Some(o) = s.get("output") {
                    shot["output"] = o.clone();
                }
                vec![json!({ "pause_ms": s.get("pause_ms").cloned().unwrap_or(json!(0)) }), shot]
            } else {
                vec![s]
            }
        })
        .collect();
    let agent = app.cap.agent.grants.get(&client).map(|g| g.agent.clone());
    let wait_idle = args.get("wait_idle").and_then(Json::as_bool).unwrap_or(true);
    let params = super::mcp::internal_tools()
        .into_iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?.to_string();
            let keys = t["inputSchema"]["properties"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
            Some((name, keys))
        })
        .collect();
    let run = Run { client, wait_idle, params, req, agent, steps, next: 0, lines: Vec::new(), images: json!([]), start: std::time::Instant::now(), step_at: std::time::Instant::now(), vars: app.cap.agent.seq_vars.get(&client).cloned().unwrap_or_default(), resumed: false };
    step(app, run);
}

fn finish_with(app: &mut App, client: u64, req: u64, text: &str, is_error: bool) {
    crate::ipc::reply(app, client, req, Ok(json!({ "text": text, "is_error": is_error })));
}

fn done(app: &mut App, run: Run, error: Option<String>) {
    let total = run.steps.len();
    let mut text = run.lines.join("\n");
    let is_error = error.is_some();
    app.cap.agent.seq_vars.insert(run.client, run.vars.clone());
    if let Some(e) = error {
        text.push_str(&format!("\nstopped: {e}"));
        // Not a recording of an empty screen while the agent thinks about the failure.
        let ours = app.cap.video.rec.as_ref().is_some_and(|r| r.agent == Some(run.client));
        if run.resumed && ours && crate::capture::video::set_paused(app, true).is_ok() {
            text.push_str("; your recording is paused again (it was resumed in this sequence)");
        }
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
    if app.cap.agent.cancelled.contains(&(run.client, run.req)) {
        return done(app, run, Some("cancelled by the client".into()));
    }
    let i = run.next;
    run.step_at = std::time::Instant::now();
    let mut s = run.steps[i].clone();
    let pause = s.get("pause_ms").and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, MAX_PAUSE_MS);
    let obj = s.as_object_mut().expect("checked in start");
    obj.remove("pause_ms");
    let keep_as = obj.remove("as").and_then(|a| a.as_str().map(String::from));
    if let Err(e) = substitute(obj, &run.vars) {
        run.next += 1;
        return done(app, run, Some(format!("step {}: {e}", i + 1)));
    }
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
    // Generic step fields: passed on where the op has them, handled here where it doesn't.
    let internal = super::surface::resolve(&tool, args.clone(), super::surface::Profile::Full).map(|(t, _)| t).ok();
    let has = |k: &str| internal.as_ref().and_then(|t| run.params.get(t)).is_some_and(|p| p.contains(k));
    let mut shot = None;
    // A gliding step (zoom, move with duration_ms) is photographed when it has arrived, not
    // in mid-glide (Take 9 #68): the sequence takes that picture even when the op has its own.
    let glide = args.get("duration_ms").and_then(Json::as_f64).unwrap_or(0.0).clamp(0.0, MAX_PAUSE_MS);
    if let Some(o) = args.as_object_mut() {
        if (!has("screenshot") || glide > 0.0) && o.remove("screenshot").and_then(|v| v.as_bool()) == Some(true) {
            let out = if has("output") { None } else { o.remove("output").and_then(|v| v.as_str().map(String::from)) };
            shot = Some(out);
        }
        if has("wait_idle") {
            o.entry("wait_idle").or_insert(json!(run.wait_idle));
        } else {
            o.remove("wait_idle");
        }
    }
    let id = HOOK_BASE + app.cap.agent.hook_seq;
    app.cap.agent.hook_seq += 1;
    let params = json!({ "tool": tool, "args": args, "agent": run.agent, "profile": "full" });
    let (client, run_req) = (run.client, run.req);
    let what = match keep_as {
        Some(name) => format!("{what} as ${name}"),
        None => what,
    };
    let shot = shot.map(|o| (o, glide));
    let slot = std::rc::Rc::new(std::cell::RefCell::new(Some((run, what.clone(), pause, shot))));
    let s2 = slot.clone();
    app.cap.agent.hooks.insert(
        id,
        Box::new(move |app: &mut App, r| {
            if let Some((run, what, pause, shot)) = s2.borrow_mut().take() {
                then_shot(app, run, what, pause, shot, r);
            }
        }),
    );
    app.cap.agent.hook_parent.insert(id, run_req);
    if let Some(r) = super::mcp::call(app, client, id, params) {
        app.cap.agent.hook_parent.remove(&id);
        app.cap.agent.hooks.remove(&id);
        if let Some((run, what, pause, shot)) = slot.borrow_mut().take() {
            then_shot(app, run, what, pause, shot, r);
        }
    }
}

/// Replaces `$name` in every string of a step's parameters by the kept window address.
fn substitute(o: &mut serde_json::Map<String, Json>, vars: &HashMap<String, String>) -> Result<(), String> {
    fn walk(v: &mut Json, vars: &HashMap<String, String>) -> Result<(), String> {
        match v {
            Json::String(s) if s.contains('$') => {
                let mut out = String::new();
                let mut rest = s.as_str();
                while let Some(i) = rest.find('$') {
                    out.push_str(&rest[..i]);
                    let after = &rest[i + 1..];
                    // A name starts with a letter: "$5" stays text.
                    let n = if after.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                        after.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(after.len())
                    } else {
                        0
                    };
                    let name = &after[..n];
                    if name.is_empty() {
                        out.push('$');
                    } else {
                        out.push_str(vars.get(name).ok_or_else(|| format!("${name} is not set (a step with \"as\": \"{name}\" before)"))?);
                    }
                    rest = &after[n..];
                }
                out.push_str(rest);
                *s = out;
            }
            Json::Array(a) => a.iter_mut().try_for_each(|x| walk(x, vars))?,
            Json::Object(m) => m.values_mut().try_for_each(|x| walk(x, vars))?,
            _ => {}
        }
        Ok(())
    }
    o.values_mut().try_for_each(|v| walk(v, vars))
}

/// The first window address (0x…) in a step's result.
fn first_address(text: &str) -> Option<String> {
    // luneo-wm's addresses are short (0x2, 0x28; Hyprland's had 6+ digits): a standalone 0x… word,
    // not part of a size or position ("1280x0", "0x360" after a digit).
    let b = text.as_bytes();
    let mut from = 0;
    while let Some(off) = text[from..].find("0x") {
        let i = from + off;
        from = i + 2;
        if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b',') {
            continue;
        }
        let hex: String = text[i + 2..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        let next = text[i + 2 + hex.len()..].chars().next();
        if !hex.is_empty() && hex != "0" && next.is_none_or(|c| !c.is_ascii_alphanumeric()) {
            return Some(format!("0x{hex}"));
        }
    }
    None
}

/// Wait before the screenshot a step asked for (like the input tools' own `screenshot`).
const SETTLE_SHOT: Duration = Duration::from_millis(400);

/// A step's screenshot, for ops that have no `screenshot` field of their own.
/// `shot`: the output (None: the active one) and the step's glide in ms (the picture waits for its
/// end; that wait counts against the step's pause).
fn then_shot(app: &mut App, run: Run, what: String, pause: f64, shot: Option<(Option<String>, f64)>, r: Result<Json, Error>) {
    let failed = !matches!(&r, Ok(v) if v["is_error"].as_bool() != Some(true));
    let Some((out, glide)) = shot.filter(|_| !failed) else { return stepped(app, run, &what, pause, r) };
    let Ok(mut v) = r else { unreachable!("checked above") };
    // The step's own time has passed already; the glide's rest plus a moment to settle.
    let wait = Duration::from_secs_f64((glide / 1000.0 - run.step_at.elapsed().as_secs_f64()).max(0.0)) + SETTLE_SHOT;
    let pause = (pause - wait.as_secs_f64() * 1000.0).max(0.0);
    crate::capture::control::later(app, wait, move |app| {
        let args = match out {
            Some(o) => json!({ "target": "monitor", "output": o }),
            None => json!({ "target": "monitor" }),
        };
        crate::capture::agent::call(
            app,
            crate::capture::agent::CAPTURE,
            args,
            Box::new(move |app: &mut App, s| {
                let t = v["text"].as_str().unwrap_or("").to_string();
                match s {
                    Ok((st, imgs)) => {
                        v["text"] = json!(format!("{t}\n{st}"));
                        v["images"] = json!(imgs);
                    }
                    Err(e) => v["text"] = json!(format!("{t}\n(screenshot failed: {e})")),
                }
                stepped(app, run, &what, pause, Ok(v));
            }),
        );
    });
}

/// The longest result a step that isn't the last one keeps in the sequence's reply.
const STEP_LINES: usize = 80;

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
    if !is_error && what.starts_with("screen_file:record") && run.steps.get(i).is_some_and(|s| s["action"] == "resume") {
        run.resumed = true;
    }
    let mut kept = String::new();
    if let Some((_, name)) = what.rsplit_once(" as $")
        && !is_error
    {
        match first_address(&text) {
            Some(a) => {
                kept = format!(" (${name} = {a})");
                run.vars.insert(name.to_string(), a);
            }
            None => {
                run.lines.push(format!("{}. {what}: {}", i + 1, text.lines().next().unwrap_or("")));
                return done(app, run, Some(format!("step {}: as ${name}: its result names no window address", i + 1)));
            }
        }
    }
    // The whole result (an agent reads rows, window addresses … from it), indented; long ones
    // capped except for the last step.
    let last = run.next == run.steps.len() || is_error;
    let all: Vec<&str> = text.lines().collect();
    let keep = if last { all.len() } else { all.len().min(STEP_LINES) };
    let took = run.step_at.elapsed().as_secs_f64();
    let mut line = format!("{}. {what}{kept} ({took:.1} s): {}", i + 1, all.first().copied().unwrap_or(""));
    for l in all.iter().take(keep).skip(1) {
        line.push_str("\n   ");
        line.push_str(l);
    }
    if keep < all.len() {
        line.push_str(&format!("\n   … {} more lines (call it on its own for all)", all.len() - keep));
    }
    run.lines.push(line);
    if is_error {
        return done(app, run, Some(format!("step {} failed", i + 1)));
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
    app.cap.agent.hook_parent.remove(&id);
    app.cap.agent.hooks.remove(&id)
}

#[cfg(test)]
mod tests {
    #[test]
    fn short_wm_addresses() {
        assert_eq!(super::first_address("started kitty; its windows on LUNEO-TEST-1:\n0x2 kitty"), Some("0x2".into()));
        assert_eq!(super::first_address("window 0x28 at 1280x0, size 0x360"), Some("0x28".into()));
        assert_eq!(super::first_address("moved to 1280x0"), None);
    }

    use super::*;

    #[test]
    fn variables() {
        let vars = HashMap::from([("term".to_string(), "0x55aa11".to_string())]);
        let mut o = json!({ "window": "$term", "keys": "ctrl+c", "text": "cost $5 in $term" }).as_object().unwrap().clone();
        substitute(&mut o, &vars).unwrap();
        assert_eq!(o["window"], "0x55aa11");
        assert_eq!(o["text"], "cost $5 in 0x55aa11");
        let mut bad = json!({ "window": "$nope" }).as_object().unwrap().clone();
        assert!(substitute(&mut bad, &vars).is_err());
        assert_eq!(first_address("window 0x5628543f7880 mpv on workspace 11").as_deref(), Some("0x5628543f7880"));
        assert_eq!(first_address("no window"), None);
    }
}
