//! A virtual test monitor for agents (M9c): a Hyprland headless output the user never sees.
//!
//! Agents start programs there (`exec` with its workspace), look at it (`screen_*` with
//! `output`) and type into its windows without taking the user's focus (`key_press` /
//! `type_text` with `window`; those are not paused while the user types). Hyprland has one
//! seat, so the pointer is shared: after a pointer action on the test monitor the pointer and the
//! keyboard focus go back to where the user had them.
//!
//! The output sits far right of the layout with a gap, so the user's pointer can't wander onto
//! it. luneo draws nothing of its own there. It is removed when the agent asks, when the last
//! grant ends (connection closed, kill switch, timeout) and at luneod's start (leftover after a
//! crash). Windows that `exec` started there are closed first; other windows on it move to a
//! hidden special workspace instead of landing on the user's screens.

use std::time::Duration;

use serde_json::{Value as Json, json};

use super::agent::Reply;
use crate::app::App;

pub const TOOL: &str = "test_monitor";
/// Name of the headless output.
pub const NAME: &str = "LUNEO-TEST";
/// Windows left on the test monitor when it goes.
const PARKING: &str = "special:luneo-test";
/// Gap between the user's layout and the test monitor (logical px).
const GAP: i64 = 2000;

#[derive(Default)]
pub struct TestMon {
    /// The test monitor exists (made by us).
    pub on: bool,
    /// Its geometry (logical): x, y, w, h, scale.
    pub geo: Option<(i64, i64, i64, i64, f64)>,
}

pub fn is_test(name: &str) -> bool {
    name == NAME
}

pub fn tools() -> Vec<Json> {
    vec![json!({
        "name": TOOL,
        "description": "A virtual monitor the user doesn't see, for testing apps without disturbing them. action \"create\" (width, height in pixels, default 1920x1080; scale default 1) returns its name, position and workspace: start programs there with exec workspace=<that id>, look with screen_capture/screen_wait output=\"LUNEO-TEST\", type with key_press/type_text and `window` (these don't take the user's focus and aren't paused while the user types). Mouse tools work there too, but share the one pointer: after each action pointer and focus go back to the user. action \"remove\" closes it (windows started there with exec are closed, others move to a hidden workspace); it also goes when your connection or permission ends. action \"status\" tells whether it exists.",
        "inputSchema": { "type": "object", "properties": {
            "action": { "type": "string", "enum": ["create", "remove", "status"] },
            "width": { "type": "integer" },
            "height": { "type": "integer" },
            "scale": { "type": "number" }
        } }
    })]
}

fn request(app: &App, cmd: &str) -> Result<String, String> {
    app.core.hypr.as_ref().ok_or("no Hyprland connection")?.request(cmd)
}

fn monitors(app: &App) -> Result<Json, String> {
    serde_json::from_str(&request(app, "j/monitors")?).map_err(|e| e.to_string())
}

fn cursor_pos(app: &App) -> Option<(i64, i64)> {
    let v: Json = serde_json::from_str(&request(app, "j/cursorpos").ok()?).ok()?;
    Some((v["x"].as_f64()?.round() as i64, v["y"].as_f64()?.round() as i64))
}

/// The test monitor's entry in `j/monitors`.
fn entry(app: &App) -> Option<Json> {
    monitors(app).ok()?.as_array()?.iter().find(|m| m["name"] == NAME).cloned()
}

fn describe(m: &Json) -> String {
    format!(
        "test monitor {NAME} at {},{} ({}x{} px, scale {}), workspace {} — exec with workspace \"{}\" starts programs there",
        m["x"],
        m["y"],
        m["width"],
        m["height"],
        m["scale"],
        m["activeWorkspace"]["id"],
        m["activeWorkspace"]["id"]
    )
}

pub fn call(app: &mut App, args: Json, reply: Reply) {
    match args["action"].as_str().unwrap_or("status") {
        "create" => create(app, &args, reply),
        "remove" => {
            let r = remove(app).map(|had| (if had { format!("{NAME} removed") } else { "no test monitor".into() }, Vec::new()));
            reply(app, r)
        }
        "status" => {
            let t = entry(app).map_or_else(|| "no test monitor".to_string(), |m| describe(&m));
            reply(app, Ok((t, Vec::new())))
        }
        a => reply(app, Err(format!("action {a:?}: create, remove or status"))),
    }
}

fn create(app: &mut App, args: &Json, reply: Reply) {
    let w = args["width"].as_i64().unwrap_or(1920).clamp(320, 7680);
    let h = args["height"].as_i64().unwrap_or(1080).clamp(240, 4320);
    let scale = args["scale"].as_f64().unwrap_or(1.0).clamp(0.5, 3.0);
    let mons = match monitors(app) {
        Ok(m) => m,
        Err(e) => return reply(app, Err(e)),
    };
    let exists = mons.as_array().is_some_and(|a| a.iter().any(|m| m["name"] == NAME));
    // Right of everything else, with a gap: the user's pointer can't cross into it.
    let right = mons
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["name"] != NAME)
        .map(|m| {
            let s = m["scale"].as_f64().unwrap_or(1.0).max(0.1);
            m["x"].as_i64().unwrap_or(0) + (m["width"].as_f64().unwrap_or(0.0) / s).round() as i64
        })
        .max()
        .unwrap_or(0);
    let x = right + GAP;
    // Hyprland centres the pointer on the focused monitor when one is added: put it back after.
    let cursor = cursor_pos(app);
    if !exists {
        match request(app, &format!("output create headless {NAME}")) {
            Ok(r) if r.trim() == "ok" => {}
            Ok(r) => return reply(app, Err(format!("hyprland: {}", r.trim()))),
            Err(e) => return reply(app, Err(e)),
        }
    }
    app.cap.testmon.on = true;
    let lua = format!(
        "hl.monitor({{ output = {}, mode = \"{w}x{h}@60\", position = \"{x}x0\", scale = {scale} }})",
        crate::hypr::lua_str(NAME)
    );
    if let Err(e) = request(app, &format!("eval {lua}")).and_then(|r| if r.trim() == "ok" { Ok(()) } else { Err(r) }) {
        return reply(app, Err(format!("hyprland: {}", e.trim())));
    }
    // The new mode applies asynchronously.
    wait_mode(app, (w, h, x), cursor, 0, reply);
}

/// Waits until Hyprland applied the mode and position (`want`: width, height in px, x).
fn wait_mode(app: &mut App, want: (i64, i64, i64), cursor: Option<(i64, i64)>, tries: u32, reply: Reply) {
    if let Some(m) = entry(app) {
        let ok = m["width"].as_i64() == Some(want.0) && m["height"].as_i64() == Some(want.1) && m["x"].as_i64() == Some(want.2);
        if ok || tries >= 20 {
            let s = m["scale"].as_f64().unwrap_or(1.0);
            app.cap.testmon.geo = Some((
                m["x"].as_i64().unwrap_or(0),
                m["y"].as_i64().unwrap_or(0),
                (want.0 as f64 / s).round() as i64,
                (want.1 as f64 / s).round() as i64,
                s,
            ));
            if let Some((cx, cy)) = cursor
                && cursor_pos(app) != cursor
            {
                let _ = request(app, &format!("eval hl.dispatch(hl.dsp.cursor.move({{ x = {cx}, y = {cy} }}))"));
            }
            let note = if ok { String::new() } else { " (the requested mode did not apply)".into() };
            return reply(app, Ok((format!("{}{note}", describe(&m)), Vec::new())));
        }
    } else if tries >= 20 {
        return reply(app, Err("the headless output did not appear".into()));
    }
    let mut f = Some(reply);
    let r = app.handle().insert_source(calloop::timer::Timer::from_duration(Duration::from_millis(50)), move |_, _, app: &mut App| {
        if let Some(reply) = f.take() {
            wait_mode(app, want, cursor, tries + 1, reply);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = r {
        eprintln!("luneod: test monitor timer: {e}");
    }
}

/// Removes the test monitor (windows on it go to a hidden special workspace first). Returns
/// whether there was one.
pub fn remove(app: &mut App) -> Result<bool, String> {
    let Some(m) = entry(app) else {
        app.cap.testmon = TestMon::default();
        return Ok(false);
    };
    let id = m["id"].as_i64().unwrap_or(-1);
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let mut lua = String::new();
    let placed = &app.cap.launch.placed;
    for c in h.clients()?.iter().filter(|c| c.monitor == id) {
        let w = crate::hypr::lua_str(&format!("address:{}", c.address));
        // Started there by `exec`: closed. Anything else (moved there): parked, not lost.
        if placed.iter().any(|&p| super::launch::descends(c.pid as u32, p)) {
            lua.push_str(&format!("hl.dispatch(hl.dsp.window.close({{ window = {w} }}))\n"));
        } else {
            lua.push_str(&format!(
                "hl.dispatch(hl.dsp.window.move({{ workspace = {}, follow = false, window = {w} }}))\n",
                crate::hypr::lua_str(PARKING)
            ));
        }
    }
    if !lua.is_empty() {
        let _ = h.request(&format!("eval {lua}"));
    }
    let cursor = cursor_pos(app);
    let r = h.request(&format!("output remove {NAME}"))?;
    app.cap.testmon = TestMon::default();
    if r.trim() != "ok" {
        return Err(format!("hyprland: {}", r.trim()));
    }
    // Hyprland centres the pointer when the workspace of a removed output moves (sometimes a
    // moment later): put it back unless it moved since.
    if let Some(c) = cursor {
        put_back(app, c, None);
        let mut warped = cursor_pos(app);
        let r = app.handle().insert_source(
            calloop::timer::Timer::from_duration(Duration::from_millis(250)),
            move |_, _, app: &mut App| {
                put_back(app, c, warped.take());
                calloop::timer::TimeoutAction::Drop
            },
        );
        if let Err(e) = r {
            eprintln!("luneod: test monitor timer: {e}");
        }
    }
    Ok(true)
}

/// Moves the pointer back to `to` if it is elsewhere (and, with `only_from`, still there).
fn put_back(app: &App, to: (i64, i64), only_from: Option<(i64, i64)>) {
    let now = cursor_pos(app);
    if now == Some(to) || only_from.is_some_and(|f| now != Some(f)) {
        return;
    }
    let _ = request(app, &format!("eval hl.dispatch(hl.dsp.cursor.move({{ x = {}, y = {} }}))", to.0, to.1));
}

/// Whether a global logical point lies on the test monitor.
pub fn contains(app: &App, x: f64, y: f64) -> bool {
    app.cap.testmon.geo.is_some_and(|(mx, my, w, h, _)| {
        x >= mx as f64 && y >= my as f64 && x < (mx + w) as f64 && y < (my + h) as f64
    })
}

/// Whether a window is on the test monitor.
pub fn has_window(app: &App, addr: &str) -> bool {
    if !app.cap.testmon.on {
        return false;
    }
    let Some(h) = app.core.hypr.as_ref() else { return false };
    let Some(mon) = h.model.monitors.iter().find(|m| m.name == NAME).map(|m| m.id) else { return false };
    h.clients().ok().is_some_and(|cs| cs.iter().any(|c| c.address == addr && c.monitor == mon))
}

/// A leftover test monitor from an earlier run (crash): removed at start.
pub fn clean(app: &mut App) {
    if entry(app).is_some() {
        match remove(app) {
            Ok(_) => eprintln!("luneod: removed a leftover {NAME}"),
            Err(e) => eprintln!("luneod: removing a leftover {NAME}: {e}"),
        }
    }
}

pub fn state(app: &App) -> Json {
    json!({ "on": app.cap.testmon.on, "geometry": app.cap.testmon.geo.map(|g| [g.0, g.1, g.2, g.3]) })
}
