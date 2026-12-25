//! The `app` actions of the stage (B-199 T10): every main window is an app with a fixed place in
//! one list; each monitor shows one app, or two side by side (dual view). These replace the
//! workspace actions: list, show (fetch to a monitor, or beside the focused one), dual, ratio,
//! swap, place, monitor, and the notes and checklist hung on an app's identity.

use luneo_proto::{Error, code};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::{Outcome, call, failed, params};
use crate::app::App;
use crate::wmc::{State, Window};

fn wm_of(app: &App) -> Result<crate::wmc::Wm, Error> {
    let wm = app.core.wm.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    if wayland_client::Proxy::version(&wm) < 28 {
        return Err(Error::new(code::UNAVAILABLE, "luneo-wm without the stage (luneo_wm_v1 < 28): restart luneo-wm"));
    }
    Ok(wm)
}

/// An app by address (0x…) or place (1…), else the focused one.
fn pick(st: &State, address: Option<&str>, place: Option<usize>) -> Result<u32, Error> {
    if let Some(n) = place {
        return st.apps.get(n.wrapping_sub(1)).copied().ok_or_else(|| failed(format!("no app in place {n} ({} apps)", st.apps.len())));
    }
    if let Some(a) = address {
        let hex = a.strip_prefix("0x").unwrap_or(a);
        let id = u32::from_str_radix(hex, 16).map_err(|_| Error::new(code::INVALID_PARAMS, format!("invalid address {a:?}")))?;
        return app_of(st, id).ok_or_else(|| failed(format!("no app {a}")));
    }
    let f = st.focus.0;
    app_of(st, f).ok_or_else(|| failed("no focused app"))
}

/// The app a window belongs to: itself when it is one, else (a dialog) the app shown where it is.
fn app_of(st: &State, id: u32) -> Option<u32> {
    if st.apps.contains(&id) {
        return Some(id);
    }
    let w = st.windows.iter().find(|w| w.id == id)?;
    st.apps.iter().copied().find(|a| st.windows.iter().any(|x| x.id == *a && x.workspace == w.workspace && w.workspace != 0))
}

fn win(st: &State, id: u32) -> Option<&Window> {
    crate::wmc::window(st, id)
}

/// The monitor showing an app ("" when hidden).
fn monitor_of(st: &State, id: u32) -> String {
    let Some(w) = win(st, id).filter(|w| !w.hidden && w.workspace != 0) else { return String::new() };
    st.workspaces.iter().find(|s| s.id == w.workspace).map(|s| s.output.clone()).unwrap_or_default()
}

use crate::wmc::tiles;

fn label(app: &mut App, id: u32) -> String {
    let st = &app.core.wm;
    let Some(w) = win(st, id).cloned() else { return format!("0x{id:x}") };
    let place = st.apps.iter().position(|a| *a == id).map_or(String::new(), |i| format!(" (place {})", i + 1));
    format!("{}{place}", crate::frame::name_of(app, &w))
}

fn active_output(app: &App) -> Result<String, Error> {
    crate::wmc::active_monitor(&app.core.wm).ok_or_else(|| failed("no active monitor"))
}

pub(super) fn app_list(app: &mut App, _: Json, _dry: bool) -> Result<Outcome, Error> {
    let st = &app.core.wm;
    let focused = app_of(st, st.focus.0);
    let rows: Vec<(usize, Window, String, &str)> = st
        .apps
        .iter()
        .enumerate()
        .filter_map(|(i, id)| {
            let w = win(st, *id)?.clone();
            let monitor = monitor_of(st, *id);
            let half = match tiles(st, &monitor).as_slice() {
                [l, _] if *l == *id => "left",
                [_, r] if *r == *id => "right",
                _ => "",
            };
            Some((i + 1, w, monitor, half))
        })
        .collect();
    let views: Vec<Json> = st
        .workspaces
        .iter()
        .filter(|s| s.shown)
        .map(|s| {
            let t = tiles(st, &s.output);
            let ratio = match t.as_slice() {
                [l, r] => {
                    let (a, b) = (win(st, *l).map_or(0, |w| w.place.2), win(st, *r).map_or(0, |w| w.place.2));
                    ((a as f64 / (a + b).max(1) as f64) * 100.0).round() / 100.0
                }
                _ => 1.0,
            };
            json!({ "monitor": s.output, "dual": t.len() == 2, "ratio": ratio, "apps": t.iter().map(|i| format!("0x{i:x}")).collect::<Vec<_>>(), "active": s.active })
        })
        .collect();
    let mut apps = Vec::new();
    for (place, w, monitor, half) in rows {
        let key = crate::frame::key(app, w.id).unwrap_or_default();
        let nk = crate::appinfo::notes::app_key(app, w.id);
        let notes = crate::appinfo::notes::notes_of(app, &nk);
        apps.push(json!({
            "place": place,
            "address": format!("0x{:x}", w.id),
            "name": crate::frame::name_of(app, &w),
            "app_id": w.app_id,
            "title": w.title,
            "identity": key,
            "monitor": monitor,
            "half": half,
            "hidden": monitor.is_empty(),
            "focused": focused == Some(w.id),
            "floating": w.floating,
            "fullscreen": w.fullscreen,
            "notes": notes.notes.iter().map(|n| json!({ "id": n.id, "title": n.title })).collect::<Vec<_>>(),
            "checklist": notes.list.as_ref().map(|l| json!({ "title": l.title, "items": l.items })),
        }));
    }
    let n = apps.len();
    Ok(Outcome { effect: format!("{n} apps"), inverse: None, key: None, state: json!({ "apps": apps, "views": views }) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ShowParams {
    /// The app's address (0x…, from app:list or desktop_state).
    address: Option<String>,
    /// Instead of address: the app in this place of the list (1 = first; Super+1–9).
    place: Option<usize>,
    /// Monitor name; default the active one.
    monitor: Option<String>,
    /// Beside the focused app (dual view).
    #[serde(default)]
    beside: bool,
    /// With beside: the side the app takes, left or right (default).
    side: Option<String>,
}

pub(super) fn app_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ShowParams = params(p)?;
    wm_of(app)?;
    let st = &app.core.wm;
    let output = match p.monitor.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) if st.workspaces.iter().any(|s| s.output == m) => m.to_string(),
        Some(m) => return Err(failed(format!("no monitor {m:?}"))),
        None => active_output(app)?,
    };
    let left = match p.side.as_deref().map(str::trim) {
        None | Some("" | "right") => false,
        Some("left") if p.beside => true,
        Some("left") => return Err(Error::new(code::INVALID_PARAMS, "side needs beside: true")),
        Some(s) => return Err(Error::new(code::INVALID_PARAMS, format!("side {s:?}: left or right"))),
    };
    let st = &app.core.wm;
    // A website app's hidden tab (B-217): luneo-wm shows its app with it.
    let tab = p.address.as_deref().and_then(|a| u32::from_str_radix(a.strip_prefix("0x").unwrap_or(a), 16).ok()).filter(|id| {
        !st.apps.contains(id) && crate::browser::tabs_of(app, *id).iter().any(|(_, w)| *w == Some(*id))
    });
    let id = match tab {
        Some(id) => id,
        None => pick(st, p.address.as_deref(), p.place)?,
    };
    let st = &app.core.wm;
    let was = tiles(st, &output);
    let focused = app_of(st, st.focus.0);
    // The undo shows again what the focused half (or the monitor) showed.
    let before = focused.filter(|f| was.contains(f)).or(was.first().copied()).filter(|b| *b != id);
    let effect = format!("show {} on {output}{}", label(app, id), if !p.beside { "" } else if left { " beside, left" } else { " beside" });
    if dry {
        return Ok(Outcome { effect: format!("would {effect}"), inverse: None, key: None, state: Json::Null });
    }
    crate::wmc::show_app(app, id, &output, p.beside);
    if left && let Some(wm) = &app.core.wm.wm {
        // It comes in on the right, focused: trade with the left half.
        wm.swap("l".into());
    }
    Ok(Outcome {
        effect,
        inverse: before.filter(|_| !p.beside).map(|b| call("app.show", json!({ "address": format!("0x{b:x}"), "monitor": output }))),
        key: Some(format!("app.show:{output}")),
        state: json!({ "address": format!("0x{id:x}"), "monitor": output }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DualParams {
    /// on, off or toggle (default).
    state: Option<String>,
    /// Monitor name; default the active one.
    monitor: Option<String>,
}

pub(super) fn app_dual(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: DualParams = params(p)?;
    wm_of(app)?;
    let active = active_output(app)?;
    let output = match p.monitor.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) if app.core.wm.workspaces.iter().any(|s| s.output == m) => m.to_string(),
        Some(m) => return Err(failed(format!("no monitor {m:?}"))),
        None => active.clone(),
    };
    let on = dual_on(app, &output);
    let want = match p.state.as_deref().unwrap_or("toggle") {
        "on" | "1" | "true" => true,
        "off" | "0" | "false" => false,
        "toggle" => !on,
        s => return Err(Error::new(code::INVALID_PARAMS, format!("state {s:?}: on, off or toggle"))),
    };
    let word = if want { "on" } else { "off" };
    let state = json!({ "monitor": output, "dual": want });
    if want == on {
        return Ok(Outcome { effect: format!("{output}: dual view already {word}"), inverse: None, key: None, state });
    }
    if dry {
        return Ok(Outcome { effect: format!("would turn {output}'s dual view {word}"), inverse: None, key: None, state });
    }
    // luneo-wm turns the active monitor's view: another monitor becomes active first (its focused app).
    if output != active {
        let Some(&t) = tiles(&app.core.wm, &output).first() else { return Err(failed(format!("{output} shows no app"))) };
        crate::wmc::focus_window_quiet(app, t);
    }
    wm_of(app)?.set_dual(want as u32);
    app.core.wm.dual_asked = Some((output.clone(), want, std::time::Instant::now()));
    Ok(Outcome {
        effect: format!("{output}: dual view {word}"),
        inverse: Some(call("app.dual", json!({ "state": if on { "on" } else { "off" }, "monitor": output }))),
        key: Some(format!("app.dual:{output}")),
        state,
    })
}

/// Whether `output` shows a dual view, or will (asked less than a second ago, not yet answered).
fn dual_on(app: &App, output: &str) -> bool {
    let now = tiles(&app.core.wm, output).len() == 2;
    match &app.core.wm.dual_asked {
        Some((o, want, at)) if o == output && at.elapsed() < std::time::Duration::from_secs(1) && *want != now => *want,
        _ => now,
    }
}

/// After a stage op: whether luneo-wm's views show what it asked for (MCP answers then, Take 9 #74).
pub fn stands(app: &App, name: &str, state: &Json) -> bool {
    let st = &app.core.wm;
    let out = state["monitor"].as_str().unwrap_or_default();
    match name {
        "app.dual" => state["dual"].as_bool().is_none_or(|d| if d { left_share(st, out).is_some() } else { tiles(st, out).len() != 2 }),
        // The halves have their new widths (the clients committed them).
        // Both halves at their new width: right after a change the half that hasn't committed yet
        // still has its old one, and the edges can meet all the same (B-210).
        "app.ratio" => state["ratio"].as_f64().is_none_or(|want| {
            left_share(st, out).is_some_and(|(s, total)| (s - want).abs() < 0.02 && state["total"].as_f64().is_none_or(|t| (total - t).abs() <= 2.0))
        }),
        "app.swap" => state["left"].as_u64().is_none_or(|id| {
            tiles(st, out).first() == Some(&(id as u32))
                && left_share(st, out).is_some()
                && widths(st, out).is_some_and(|(a, b)| {
                    state["widths"].as_array().is_none_or(|w| w.len() == 2 && [a, b].iter().zip(w).all(|(x, y)| y.as_i64().is_some_and(|y| (*x as i64 - y).abs() <= 2)))
                })
        }),
        "app.show" => {
            addressed(state).is_none_or(|id| tiles(st, out).contains(&id))
        }
        "app.place" => addressed(state).is_none_or(|id| st.apps.iter().position(|a| *a == id).map(|i| i as u64 + 1) == state["place"].as_u64()),
        "window.set" => addressed(state).and_then(|id| st.windows.iter().find(|w| w.id == id)).is_none_or(|w| {
            state["floating"].as_bool().is_none_or(|f| f == w.floating)
                && match state["fullscreen"].as_str() {
                    Some("fullscreen") => w.fullscreen,
                    Some("maximized") => w.maximized,
                    Some("pseudo") => w.pseudo,
                    Some(_) => !w.fullscreen && !w.maximized && !w.pseudo,
                    None => true,
                }
        }),
        _ => true,
    }
}

/// The window a result's `address` names.
fn addressed(state: &Json) -> Option<u32> {
    state["address"].as_str().and_then(|a| u32::from_str_radix(a.trim_start_matches("0x"), 16).ok())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RatioParams {
    /// The left half's share of the active monitor's dual view, 0.2–0.8 (0.5: halves).
    ratio: f64,
}

pub(super) fn app_ratio(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: RatioParams = params(p)?;
    let wm = wm_of(app)?;
    if !(0.2..=0.8).contains(&p.ratio) {
        return Err(Error::new(code::INVALID_PARAMS, "ratio: 0.2 to 0.8"));
    }
    let output = active_output(app)?;
    let st = &app.core.wm;
    let Some(&l) = tiles(st, &output).first().filter(|_| tiles(st, &output).len() == 2) else {
        return Err(failed(format!("{output} shows no dual view (app:dual)")));
    };
    let Some((cur, total)) = left_share(st, &output) else {
        return Err(failed(format!("{output}: the dual view is still moving, try again")));
    };
    let effect = format!("{output}: left half {:.0} % → {:.0} %", cur * 100.0, p.ratio * 100.0);
    if dry {
        return Ok(Outcome { effect: format!("would set {effect}"), inverse: None, key: None, state: Json::Null });
    }
    // luneo-wm moves the divider by pixels of the left half.
    wm.grow_window(l, ((p.ratio - cur) * total).round() as i32, 0);
    Ok(Outcome {
        effect,
        inverse: Some(call("app.ratio", json!({ "ratio": (cur * 100.0).round() / 100.0 }))),
        key: Some(format!("app.ratio:{output}")),
        state: json!({ "monitor": output, "ratio": p.ratio, "total": total }),
    })
}

/// The left half's share of `output`'s dual view and both halves' width. None while there is no
/// dual view or its geometry is between two states: luneo-wm reports new places at once and new
/// sizes only when the windows committed them (right after a swap the left half still has the
/// right one's width), so the left half has to end where the right one starts.
/// Both halves' widths, left first.
fn widths(st: &crate::wmc::State, output: &str) -> Option<(i32, i32)> {
    let [l, r] = tiles(st, output)[..] else { return None };
    Some((win(st, l)?.place.2, win(st, r)?.place.2))
}

fn left_share(st: &crate::wmc::State, output: &str) -> Option<(f64, f64)> {
    let [l, r] = tiles(st, output)[..] else { return None };
    let (a, b) = (win(st, l)?.place, win(st, r)?.place);
    if a.0 >= b.0 || (b.0 - (a.0 + a.2)).abs() > 48 {
        return None;
    }
    let total = (a.2 + b.2).max(1) as f64;
    Some((a.2 as f64 / total, total))
}

pub(super) fn app_swap(app: &mut App, _: Json, dry: bool) -> Result<Outcome, Error> {
    let wm = wm_of(app)?;
    let output = active_output(app)?;
    if tiles(&app.core.wm, &output).len() != 2 {
        return Err(failed(format!("{output} shows no dual view (app:dual)")));
    }
    let effect = format!("swap the halves on {output}");
    if dry {
        return Ok(Outcome { effect: format!("would {effect}"), inverse: None, key: None, state: Json::Null });
    }
    let right = tiles(&app.core.wm, &output)[1];
    // luneo-wm keeps the split: the halves keep their widths, the apps change sides.
    let widths = left_share(&app.core.wm, &output).and(widths(&app.core.wm, &output)).map(|(a, b)| json!([a, b]));
    wm.swap("l".into());
    Ok(Outcome {
        effect,
        inverse: Some(call("app.swap", json!({}))),
        key: None,
        state: json!({ "monitor": output, "left": right, "widths": widths }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PlaceParams {
    /// The app's address (0x…); default the focused app.
    address: Option<String>,
    /// Its new place in the list (1 = first); the others move up or down.
    place: usize,
}

pub(super) fn app_place(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PlaceParams = params(p)?;
    let wm = wm_of(app)?;
    let st = &app.core.wm;
    let id = pick(st, p.address.as_deref(), None)?;
    let n = st.apps.len();
    if p.place == 0 || p.place > n {
        return Err(Error::new(code::INVALID_PARAMS, format!("place: 1 to {n}")));
    }
    let from = st.apps.iter().position(|a| *a == id).map_or(0, |i| i + 1);
    let effect = format!("{} → place {}", label(app, id), p.place);
    if from == p.place {
        return Ok(Outcome { effect: format!("{effect} already"), inverse: None, key: None, state: Json::Null });
    }
    if dry {
        return Ok(Outcome { effect: format!("would move {effect}"), inverse: None, key: None, state: Json::Null });
    }
    wm.move_place(id, p.place as u32);
    app.flush_wayland();
    Ok(Outcome {
        effect,
        inverse: Some(call("app.place", json!({ "address": format!("0x{id:x}"), "place": from }))),
        key: Some(format!("app.place:0x{id:x}")),
        state: json!({ "address": format!("0x{id:x}"), "place": p.place }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct MonitorParams {
    /// The app's address (0x…); default the focused app.
    address: Option<String>,
    /// The monitor: its name, or left, right, up, down of the one showing the app.
    monitor: String,
}

pub(super) fn app_monitor(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MonitorParams = params(p)?;
    wm_of(app)?;
    let st = &app.core.wm;
    let id = pick(st, p.address.as_deref(), None)?;
    let here = monitor_of(st, id);
    let m = p.monitor.trim();
    let to = if st.workspaces.iter().any(|s| s.output == m) {
        m.to_string()
    } else {
        let from = if here.is_empty() { active_output(app)? } else { here.clone() };
        crate::wmc::neighbour_ws(app, &from, m)
            .and_then(|ws| app.core.wm.workspaces.iter().find(|s| s.id == ws).map(|s| s.output.clone()))
            .ok_or_else(|| failed(format!("no monitor {m:?} (a name from app:list, or left, right, up, down of {from})")))?
    };
    let effect = format!("{} → {to}", label(app, id));
    if to == here {
        return Ok(Outcome { effect: format!("{effect} already"), inverse: None, key: None, state: Json::Null });
    }
    if dry {
        return Ok(Outcome { effect: format!("would move {effect}"), inverse: None, key: None, state: Json::Null });
    }
    crate::wmc::show_app(app, id, &to, false);
    Ok(Outcome {
        effect,
        inverse: (!here.is_empty()).then(|| call("app.monitor", json!({ "address": format!("0x{id:x}"), "monitor": here }))),
        key: Some(format!("app.monitor:0x{id:x}")),
        state: Json::Null,
    })
}

/// Notes and the checklist hang on an app's identity (B-199 S4): a terminal's project folder
/// (~/…), else `app:<app id>`; `app` takes an address, a place, a folder or an identity.
fn note_key(app: &mut App, target: Option<&str>) -> Result<String, Error> {
    let Some(t) = target.map(str::trim).filter(|t| !t.is_empty()) else {
        let id = pick(&app.core.wm, None, None)?;
        return Ok(crate::appinfo::notes::app_key(app, id));
    };
    if t.starts_with("0x") {
        let id = pick(&app.core.wm, Some(t), None)?;
        return Ok(crate::appinfo::notes::app_key(app, id));
    }
    if let Ok(n) = t.parse::<usize>() {
        let id = pick(&app.core.wm, None, Some(n))?;
        return Ok(crate::appinfo::notes::app_key(app, id));
    }
    Ok(t.strip_prefix("dir:").unwrap_or(t).to_string())
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NoteParams {
    /// The note's text, Markdown; its first line is the title.
    text: String,
    /// The app: address (0x…), place (1…), project folder (~/…) or identity (app:<id>); default
    /// the focused app. A terminal's notes belong to its project folder.
    app: Option<String>,
    /// Replaces the text of this note (app:notes shows the ids) instead of adding one.
    id: Option<u64>,
}

pub(super) fn app_note(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NoteParams = params(p)?;
    let key = note_key(app, p.app.as_deref())?;
    if dry {
        return Ok(Outcome { effect: format!("would pin the note to {key}"), inverse: None, key: None, state: Json::Null });
    }
    if let Some(id) = p.id {
        let (id, old) = crate::appinfo::notes::edit_note(app, &key, id, &p.text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        return Ok(Outcome {
            effect: format!("note {id} on {key} changed"),
            inverse: Some(call("app.note", json!({ "text": old, "app": key, "id": id }))),
            key: None,
            state: json!({ "id": id, "app": key }),
        });
    }
    let id = crate::appinfo::notes::add_note(app, &key, &p.text).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome {
        effect: format!("note {id} on {key}"),
        inverse: Some(call("app.unnote", json!({ "id": id, "app": key }))),
        key: None,
        state: json!({ "id": id, "app": key }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotesParams {
    /// The app (as for app:note); default the focused app.
    app: Option<String>,
}

pub(super) fn app_notes(app: &mut App, p: Json, _: bool) -> Result<Outcome, Error> {
    let p: NotesParams = params(p)?;
    let key = note_key(app, p.app.as_deref())?;
    let n = crate::appinfo::notes::notes_of(app, &key);
    Ok(Outcome {
        effect: format!("{} notes on {key}", n.notes.len()),
        inverse: None,
        key: None,
        state: json!({
            "app": key,
            "notes": n.notes.iter().map(|n| json!({ "id": n.id, "title": n.title, "text": n.text })).collect::<Vec<_>>(),
            "checklist": n.list.map(|l| json!({ "id": l.id, "title": l.title, "items": l.items })),
        }),
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct UnnoteParams {
    /// The note's id (app:notes).
    id: u64,
    /// The app (as for app:note); default the focused app.
    app: Option<String>,
}

pub(super) fn app_unnote(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: UnnoteParams = params(p)?;
    let key = note_key(app, p.app.as_deref())?;
    if dry {
        return Ok(Outcome { effect: format!("would remove note {} from {key}", p.id), inverse: None, key: None, state: Json::Null });
    }
    let text = crate::appinfo::notes::remove_note(app, &key, p.id).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    Ok(Outcome {
        effect: format!("removed note {} from {key}", p.id),
        inverse: Some(call("app.note", json!({ "text": text, "app": key }))),
        key: None,
        state: Json::Null,
    })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ChecklistParams {
    /// Heading, e.g. "Backlog · luneo".
    #[serde(default)]
    title: String,
    /// Up to 12 short lines; [] removes the list (required: a call without it changes nothing).
    items: Option<Vec<String>>,
    /// The app (as for app:note); default the focused app.
    app: Option<String>,
}

pub(super) fn app_checklist(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ChecklistParams = params(p)?;
    let Some(items) = p.items else {
        return Err(Error::new(code::INVALID_PARAMS, "items: the lines to pin ([] removes the list)"));
    };
    let key = note_key(app, p.app.as_deref())?;
    let n = items.len();
    if dry {
        return Ok(Outcome { effect: format!("would pin {n} items to {key}"), inverse: None, key: None, state: Json::Null });
    }
    let old = crate::appinfo::notes::set_list(app, &key, &p.title, &items).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    let inverse = match old {
        Some(l) => json!({ "title": l.title, "items": l.items, "app": key }),
        None => json!({ "items": [], "app": key }),
    };
    Ok(Outcome {
        effect: if n == 0 { format!("checklist removed from {key}") } else { format!("checklist of {n} on {key}") },
        inverse: Some(call("app.checklist", inverse)),
        key: Some(format!("app.checklist:{key}")),
        state: Json::Null,
    })
}
