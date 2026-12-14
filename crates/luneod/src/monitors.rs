//! Monitors (M12c, SPEC 2026-12-05): live data, the `[[hypr.monitor]]` rule of each monitor, changes
//! with "Keep? 15 s", docking in the arrangement and the hint for a new monitor.
//!
//! External monitors are matched by `desc:<description>`, internal panels by name. Every change
//! writes the monitor's whole rule through `monitor.rules` (journalled); luneod then regenerates the
//! Hyprland config and reloads (M12a). Risky changes (mode, scale, rotation, bit depth, mirror,
//! disable) show a dialog on every monitor; without "Keep" within 15 s the change is reverted.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_proto::Call;
use luneo_render::Font;
use serde_json::{Map, Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, KeyIn, Role, Spec};
use crate::panel::{Hit, Hits};

const KEEP_FOR: Duration = Duration::from_secs(15);
const KEEP_W: f32 = 440.0;
const KEEP_H: f32 = 156.0;
/// Fields whose change asks "Keep?".
const RISKY: [&str; 6] = ["mode", "scale", "transform", "bitdepth", "mirror", "disabled"];

/// A monitor: connected (`name` set) or only remembered in luneo.toml.
#[derive(Clone, Debug, Default)]
pub struct Mon {
    pub name: Option<String>,
    /// The rule's `output`: name for internal panels, `desc:<description>` for the rest.
    pub key: String,
    pub label: String,
    pub desc: String,
    pub w: i64,
    pub h: i64,
    pub hz: f64,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: i64,
    pub vrr: bool,
    pub bitdepth: i64,
    pub mirror: String,
    pub disabled: bool,
    pub modes: Vec<String>,
    pub hdr: bool,
    pub cm: String,
    pub sdr_brightness: f64,
    pub sdr_saturation: f64,
    pub internal: bool,
    pub focused: bool,
    /// Its rule in luneo.toml, if any (the rule's own `output` may differ from `key`).
    pub rule: Option<(String, Map<String, Json>)>,
}

impl Mon {
    /// Logical size (scale and rotation applied).
    pub fn logical(&self) -> (i64, i64) {
        let s = if self.scale > 0.0 { self.scale } else { 1.0 };
        let (w, h) = ((self.w as f64 / s).round() as i64, (self.h as f64 / s).round() as i64);
        if self.transform % 2 == 1 { (h, w) } else { (w, h) }
    }
    pub fn connected(&self) -> bool {
        self.name.is_some()
    }
    /// Shown in the arrangement: connected, on, not mirroring.
    pub fn placed(&self) -> bool {
        self.connected() && !self.disabled && (self.mirror.is_empty() || self.mirror == "none")
    }
    /// The rule's value for `field`, if set.
    pub fn ruled(&self, field: &str) -> Option<&Json> {
        self.rule.as_ref().and_then(|(_, r)| r.get(field))
    }
}

pub fn is_internal(name: &str) -> bool {
    crate::system::is_internal(name)
}

fn match_key(name: &str, desc: &str) -> String {
    if is_internal(name) || desc.is_empty() { name.to_string() } else { format!("desc:{desc}") }
}

/// The user's monitor rules from luneo.toml.
fn rules(app: &App) -> Vec<Map<String, Json>> {
    let Some(toml::Value::Array(a)) = app.core.config.hypr.get("monitor") else { return Vec::new() };
    a.iter().filter_map(|v| match serde_json::to_value(v) {
        Ok(Json::Object(m)) => Some(m),
        _ => None,
    })
    .collect()
}

pub fn rule_matches(out: &str, name: &str, desc: &str) -> bool {
    out == name || out.strip_prefix("desc:").is_some_and(|d| !d.is_empty() && desc.starts_with(d.trim()))
}

fn bitdepth_of(format: &str) -> i64 {
    if format.contains("2101010") || format.contains("16161616") { 10 } else { 8 }
}

/// Connected monitors (Hyprland's `j/monitors all`, luneo-wm's outputs), then remembered ones that
/// aren't connected.
pub fn list(app: &App) -> Vec<Mon> {
    if crate::wmc::on(app) {
        return list_wm(app);
    }
    let rules = rules(app);
    let live: Vec<Json> = app
        .core
        .hypr
        .as_ref()
        .filter(|h| h.connected)
        .and_then(|h| h.request("j/monitors all").ok())
        .and_then(|r| serde_json::from_str::<Vec<Json>>(&r).ok())
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut used = HashSet::new();
    for m in &live {
        let name = m["name"].as_str().unwrap_or_default().to_string();
        if name.is_empty() || crate::capture::testmon::is_test(&name) {
            continue;
        }
        let desc = m["description"].as_str().unwrap_or_default().to_string();
        let rule = rules.iter().enumerate().find(|(_, r)| r.get("output").and_then(Json::as_str).is_some_and(|o| rule_matches(o, &name, &desc)));
        if let Some((i, _)) = rule {
            used.insert(i);
        }
        let make = m["make"].as_str().unwrap_or_default();
        let model = m["model"].as_str().unwrap_or_default();
        let label = if is_internal(&name) {
            "Internal display".to_string()
        } else {
            let mk = make.split_whitespace().next().unwrap_or(make);
            format!("{mk} {model}").trim().to_string()
        };
        let mut modes: Vec<String> = m["availableModes"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(|s| s.trim_end_matches("Hz").to_string())).collect();
        modes.dedup();
        out.push(Mon {
            key: match_key(&name, &desc),
            label,
            desc,
            w: m["width"].as_i64().unwrap_or(0),
            h: m["height"].as_i64().unwrap_or(0),
            hz: m["refreshRate"].as_f64().unwrap_or(0.0),
            x: m["x"].as_i64().unwrap_or(0),
            y: m["y"].as_i64().unwrap_or(0),
            scale: m["scale"].as_f64().unwrap_or(1.0),
            transform: m["transform"].as_i64().unwrap_or(0),
            vrr: m["vrr"].as_bool().unwrap_or(false),
            bitdepth: bitdepth_of(m["currentFormat"].as_str().unwrap_or("")),
            mirror: m["mirrorOf"].as_str().filter(|s| *s != "none").unwrap_or("").to_string(),
            disabled: m["disabled"].as_bool().unwrap_or(false),
            modes,
            hdr: m["hardwareDetails"]["hdr"].as_bool().unwrap_or(false),
            cm: m["colorManagementPreset"].as_str().unwrap_or("srgb").to_string(),
            sdr_brightness: m["sdrBrightness"].as_f64().unwrap_or(1.0),
            sdr_saturation: m["sdrSaturation"].as_f64().unwrap_or(1.0),
            internal: is_internal(&name),
            focused: m["focused"].as_bool().unwrap_or(false),
            rule: rule.map(|(_, r)| (r["output"].as_str().unwrap_or_default().to_string(), r.clone())),
            name: Some(name),
        });
    }
    for (i, r) in rules.iter().enumerate() {
        let o = r.get("output").and_then(Json::as_str).unwrap_or_default();
        if used.contains(&i) || o.is_empty() {
            continue;
        }
        let (w, h, hz) = parse_mode(r.get("mode").and_then(Json::as_str).unwrap_or(""));
        let (x, y) = r.get("position").and_then(Json::as_str).and_then(|p| p.split_once('x')).and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).unwrap_or((0, 0));
        out.push(Mon {
            name: None,
            key: o.to_string(),
            label: o.strip_prefix("desc:").map_or(o, |d| d).to_string(),
            w,
            h,
            hz,
            x,
            y,
            scale: r.get("scale").and_then(Json::as_f64).unwrap_or(1.0),
            transform: r.get("transform").and_then(Json::as_i64).unwrap_or(0),
            internal: is_internal(o),
            rule: Some((o.to_string(), r.clone())),
            ..Default::default()
        });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// luneo-wm (W8, b-06): the same Mon list from luneo-wm's outputs and its `[[output]]` entries.

fn mon_label(name: &str, desc: &str) -> String {
    if is_internal(name) {
        "Internal display".into()
    } else if desc.is_empty() {
        name.to_string()
    } else {
        desc.to_string()
    }
}

fn list_wm(app: &App) -> Vec<Mon> {
    let entries = &app.core.config.output;
    let active = crate::wmc::active_output(app);
    let mut used = HashSet::new();
    let mut out = Vec::new();
    for o in crate::wmout::outputs(app) {
        let e = crate::wmout::entry_for(entries, &o.name, &o.desc, o.full_desc);
        if let Some(e) = e {
            used.insert(e.name.clone());
        }
        let vrr = e.map_or(luneo_wmconf::Vrr::Fullscreen, |e| e.vrr);
        out.push(Mon {
            key: e.map_or_else(|| crate::wmout::new_key(&o), |e| e.name.clone()),
            label: mon_label(&o.name, &o.desc),
            desc: o.desc.clone(),
            w: o.w,
            h: o.h,
            hz: o.hz,
            x: o.x,
            y: o.y,
            scale: o.scale,
            vrr: vrr != luneo_wmconf::Vrr::Off,
            bitdepth: 8,
            disabled: !o.enabled,
            modes: o.modes.clone(),
            internal: is_internal(&o.name),
            focused: active.as_deref() == Some(o.name.as_str()),
            rule: e.map(|e| (e.name.clone(), crate::wmout::entry_json(e))),
            name: Some(o.name),
            ..Default::default()
        });
    }
    for e in entries.iter().filter(|e| !used.contains(&e.name)) {
        let (w, h, hz) = e.mode.map_or((0, 0, 0.0), |m| (m.width as i64, m.height as i64, m.refresh.unwrap_or(0.0)));
        let (x, y) = e.position.map_or((0, 0), |p| (p.x as i64, p.y as i64));
        out.push(Mon {
            name: None,
            key: e.name.clone(),
            label: e.name.strip_prefix("desc:").unwrap_or(&e.name).to_string(),
            w,
            h,
            hz,
            x,
            y,
            scale: e.scale.unwrap_or(1.0),
            internal: is_internal(&e.name),
            disabled: !e.enabled,
            rule: Some((e.name.clone(), crate::wmout::entry_json(e))),
            ..Default::default()
        });
    }
    out
}

/// A Setup field (Hyprland's names) as the `[[output]]` key and value; None: remove the key.
pub fn wm_field(field: &str, value: Option<&Json>) -> Result<(&'static str, Option<Json>), String> {
    let s = value.and_then(Json::as_str);
    Ok(match field {
        "mode" => ("mode", value.filter(|_| s != Some("preferred")).cloned()),
        "scale" => ("scale", value.filter(|_| s != Some("auto")).cloned()),
        "position" => ("position", value.filter(|_| s != Some("auto")).cloned()),
        "vrr" => (
            "vrr",
            match value {
                None => None,
                Some(Json::Number(n)) => Some(json!(match n.as_i64() {
                    Some(0) => "off",
                    Some(1) => "on",
                    _ => "fullscreen",
                })),
                Some(v) => Some(v.clone()),
            },
        ),
        "disabled" => ("enabled", (value == Some(&json!(true))).then(|| json!(false))),
        f => return Err(format!("{f} isn't available on luneo-wm")),
    })
}

/// The entry `m` would have after setting `fields` (None: the entry goes, nothing left in it).
fn wm_entry(m: &Mon, fields: &[(&str, Option<Json>)]) -> Option<Map<String, Json>> {
    let mut e = m.rule.as_ref().map(|(_, r)| r.clone()).unwrap_or_default();
    for (k, v) in fields {
        match v {
            Some(v) => {
                e.insert((*k).into(), v.clone());
            }
            None => {
                e.remove(*k);
            }
        }
    }
    (!e.is_empty()).then_some(e)
}

/// The `wm.outputs` call writing `m`'s entry (None when nothing changes).
fn wm_call(changes: &[(&Mon, Option<Map<String, Json>>)]) -> Option<Call> {
    let outs: Vec<Json> = changes
        .iter()
        .filter(|(m, e)| m.rule.is_some() || e.is_some())
        .map(|(m, e)| json!({ "name": m.rule.as_ref().map_or(&m.key, |r| &r.0), "output": e }))
        .collect();
    (!outs.is_empty()).then(|| Call { name: "wm.outputs".into(), params: json!({ "outputs": outs }) })
}

fn parse_mode(m: &str) -> (i64, i64, f64) {
    let (res, hz) = m.split_once('@').unwrap_or((m, "0"));
    let (w, h) = res.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).unwrap_or((0, 0));
    (w, h, hz.parse().unwrap_or(0.0))
}

/// The rule describing what `m` shows now (base for its first change).
fn live_rule(m: &Mon) -> Map<String, Json> {
    let mut r = Map::new();
    r.insert("mode".into(), json!(format!("{}x{}@{:.2}", m.w, m.h, m.hz)));
    r.insert("position".into(), json!(format!("{}x{}", m.x, m.y)));
    r.insert("scale".into(), json!(m.scale));
    r
}

/// Valid scales of a mode: "auto", then every k/120 between 0.5 and 3 with a whole-pixel logical size.
pub fn scales(w: i64, h: i64) -> Vec<f64> {
    (60..=360)
        .map(|k| k as f64 / 120.0)
        .filter(|s| {
            let (a, b) = (w as f64 / s, h as f64 / s);
            (a - a.round()).abs() < 1e-6 && (b - b.round()).abs() < 1e-6
        })
        .map(|s| (s * 10000.0).round() / 10000.0)
        .collect()
}

/// Modes for the list: "preferred" first, then by resolution (largest first), refresh rate highest first.
pub fn sorted_modes(m: &Mon) -> Vec<String> {
    let mut v: Vec<(i64, i64, f64, String)> = m.modes.iter().map(|s| {
        let (w, h, hz) = parse_mode(s);
        (w, h, hz, s.clone())
    })
    .collect();
    v.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)).then(b.0.cmp(&a.0)).then(b.2.total_cmp(&a.2)));
    v.dedup_by(|a, b| a.3 == b.3);
    v.into_iter().map(|e| e.3).collect()
}

/// Changes `field` of `m`'s rule (None or JSON null removes it). Risky fields ask "Keep?".
pub fn update(app: &mut App, m: &Mon, field: &str, value: Option<Json>) -> Result<(), String> {
    let value = value.filter(|v| !v.is_null());
    if field == "disabled" && value == Some(json!(true)) {
        let on = list(app).iter().filter(|o| o.connected() && !o.disabled && o.key != m.key).count();
        if on == 0 {
            return Err("the last monitor can't be turned off".into());
        }
    }
    let wm = crate::wmc::on(app);
    let call = if wm {
        let (k, v) = wm_field(field, value.as_ref())?;
        let Some(call) = wm_call(&[(m, wm_entry(m, &[(k, v)]))]) else { return Ok(()) };
        call
    } else {
        let (out, mut rule) = match &m.rule {
            Some((o, r)) => (o.clone(), r.clone()),
            None => (m.key.clone(), live_rule(m)),
        };
        rule.remove("output");
        match &value {
            Some(v) => {
                rule.insert(field.into(), v.clone());
            }
            None => {
                rule.remove(field);
            }
        }
        if field == "mirror" && value.is_none() && m.rule.is_none() {
            return Ok(());
        }
        Call { name: "monitor.rules".into(), params: json!({ "rules": [{ "output": out, "rule": rule }] }) }
    };
    // A risky change gets its own journal entry, and nothing merges into it later: a revert drops exactly it.
    let risky = RISKY.contains(&field);
    if risky {
        app.core.journal.break_coalesce();
    }
    let r = crate::actions::run(app, call, false, false, true).map_err(|e| e.message)?;
    if risky {
        app.core.journal.break_coalesce();
    }
    if !wm && let Some(e) = app.core.hyprconf.error.clone() {
        return Err(e);
    }
    if RISKY.contains(&field)
        && let Some(inv) = r.inverse
    {
        let what = format!("{}: {}", m.label, describe(field, value.as_ref()));
        keep_start(app, inv, what);
    }
    Ok(())
}

fn describe(field: &str, v: Option<&Json>) -> String {
    let v = v.map_or("default".to_string(), |v| v.as_str().map_or(v.to_string(), str::to_string));
    match field {
        "mode" => format!("mode {}", v.replace('x', "×").replace('@', " @ ")),
        "transform" => "rotation changed".into(),
        "disabled" => if v == "true" { "turned off".into() } else { "turned on".into() },
        "mirror" => format!("mirror {v}"),
        f => format!("{f} {v}"),
    }
}

/// Writes one field without asking "Keep?" (taking over an old setting).
pub fn adopt(app: &mut App, m: &Mon, field: &str, value: Json) -> Result<(), String> {
    if crate::wmc::on(app) {
        let (k, v) = wm_field(field, Some(&value))?;
        let Some(call) = wm_call(&[(m, wm_entry(m, &[(k, v)]))]) else { return Ok(()) };
        return crate::actions::run(app, call, false, false, false).map(|_| ()).map_err(|e| e.message);
    }
    let (out, mut rule) = match &m.rule {
        Some((o, r)) => (o.clone(), r.clone()),
        None => (m.key.clone(), live_rule(m)),
    };
    rule.remove("output");
    rule.insert(field.into(), value);
    let call = Call { name: "monitor.rules".into(), params: json!({ "rules": [{ "output": out, "rule": rule }] }) };
    crate::actions::run(app, call, false, false, false).map(|_| ()).map_err(|e| e.message)
}

/// Writes new positions (logical, already docked) for several monitors at once; no "Keep?".
pub fn set_positions(app: &mut App, moves: &[(Mon, i64, i64)]) -> Result<(), String> {
    if crate::wmc::on(app) {
        let changes: Vec<(&Mon, Option<Map<String, Json>>)> = moves
            .iter()
            .filter(|(m, x, y)| (m.x, m.y) != (*x, *y) || m.ruled("position").is_none())
            .map(|(m, x, y)| (m, wm_entry(m, &[("position", Some(json!(format!("{x}x{y}"))))])))
            .collect();
        let Some(call) = wm_call(&changes) else { return Ok(()) };
        return crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message);
    }
    let mut rules = Vec::new();
    for (m, x, y) in moves {
        if (m.x, m.y) == (*x, *y) && m.rule.is_some() {
            continue;
        }
        let (out, mut rule) = match &m.rule {
            Some((o, r)) => (o.clone(), r.clone()),
            None => (m.key.clone(), live_rule(m)),
        };
        rule.remove("output");
        rule.insert("position".into(), json!(format!("{x}x{y}")));
        rules.push(json!({ "output": out, "rule": rule }));
    }
    if rules.is_empty() {
        return Ok(());
    }
    let call = Call { name: "monitor.rules".into(), params: json!({ "rules": rules }) };
    crate::actions::run(app, call, false, false, true).map_err(|e| e.message)?;
    app.core.hyprconf.error.clone().map_or(Ok(()), Err)
}

/// Forgets a monitor's settings (its rule or `[[output]]` entry).
pub fn forget(app: &mut App, m: &Mon) -> Result<(), String> {
    let call = if crate::wmc::on(app) {
        let Some(call) = wm_call(&[(m, None)]) else { return Ok(()) };
        call
    } else {
        Call { name: "monitor.rules".into(), params: json!({ "rules": [{ "output": m.rule.as_ref().map_or(m.key.clone(), |r| r.0.clone()), "rule": null }] }) }
    };
    crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message)
}

// ---------------------------------------------------------------------------------------------
// Docking

pub type Rect = (i64, i64, i64, i64);

fn overlaps(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// Positions where a `w`×`h` monitor touches one of `others` flush (start/centre/end of each edge)
/// without overlapping any.
pub fn candidates(w: i64, h: i64, others: &[Rect]) -> Vec<(i64, i64)> {
    let mut v = Vec::new();
    for &(ox, oy, ow, oh) in others {
        let ys = [oy, oy + (oh - h) / 2, oy + oh - h];
        let xs = [ox, ox + (ow - w) / 2, ox + ow - w];
        for y in ys {
            v.push((ox + ow, y));
            v.push((ox - w, y));
        }
        for x in xs {
            v.push((x, oy - h));
            v.push((x, oy + oh));
        }
    }
    v.retain(|&(x, y)| !others.iter().any(|&o| overlaps((x, y, w, h), o)));
    v.dedup();
    v
}

/// The candidate nearest to (x, y).
pub fn nearest(c: &[(i64, i64)], x: i64, y: i64) -> Option<(i64, i64)> {
    c.iter().copied().min_by_key(|&(cx, cy)| (cx - x).pow(2) + (cy - y).pow(2))
}

/// Arrow key: the nearest candidate in direction (dx, dy) from `cur`.
pub fn step_dock(c: &[(i64, i64)], cur: (i64, i64), dx: i64, dy: i64) -> Option<(i64, i64)> {
    c.iter()
        .copied()
        .filter(|&(x, y)| (dx != 0 && (x - cur.0).signum() == dx) || (dy != 0 && (y - cur.1).signum() == dy))
        .min_by_key(|&(x, y)| {
            let along = if dx != 0 { (x - cur.0).abs() } else { (y - cur.1).abs() };
            let across = if dx != 0 { (y - cur.1).abs() } else { (x - cur.0).abs() };
            along + across * 3
        })
}

/// Shift+arrow: slide along the touched edge by `step`, stopping at flush alignments.
pub fn slide(sel: Rect, others: &[Rect], dx: i64, dy: i64, step: i64) -> Option<(i64, i64)> {
    let (x, y, w, h) = sel;
    for &(ox, oy, ow, oh) in others {
        let side = x == ox + ow || x + w == ox;
        let topbot = y == oy + oh || y + h == oy;
        if side && dy != 0 {
            let stops = [oy, oy + (oh - h) / 2, oy + oh - h];
            let mut ny = y + dy * step;
            if let Some(&s) = stops.iter().filter(|&&s| (s - y).signum() == dy && (s - y).abs() <= step).min_by_key(|&&s| (s - y).abs()) {
                ny = s;
            }
            ny = ny.clamp(oy - h + 1, oy + oh - 1);
            return (ny != y && !others.iter().any(|&o| overlaps((x, ny, w, h), o))).then_some((x, ny));
        }
        if topbot && dx != 0 {
            let stops = [ox, ox + (ow - w) / 2, ox + ow - w];
            let mut nx = x + dx * step;
            if let Some(&s) = stops.iter().filter(|&&s| (s - x).signum() == dx && (s - x).abs() <= step).min_by_key(|&&s| (s - x).abs()) {
                nx = s;
            }
            nx = nx.clamp(ox - w + 1, ox + ow - 1);
            return (nx != x && !others.iter().any(|&o| overlaps((nx, y, w, h), o))).then_some((nx, y));
        }
    }
    None
}

/// Moves monitor `sel` of `mons` to (x, y) and shifts everything so the layout starts at 0,0.
pub fn move_to(app: &mut App, mons: &[Mon], sel: usize, x: i64, y: i64) -> Result<(), String> {
    let placed: Vec<usize> = (0..mons.len()).filter(|&i| mons[i].placed()).collect();
    let pos = |i: usize| if i == sel { (x, y) } else { (mons[i].x, mons[i].y) };
    let minx = placed.iter().map(|&i| pos(i).0).min().unwrap_or(0);
    let miny = placed.iter().map(|&i| pos(i).1).min().unwrap_or(0);
    let moves: Vec<(Mon, i64, i64)> = placed.iter().map(|&i| (mons[i].clone(), pos(i).0 - minx, pos(i).1 - miny)).collect();
    set_positions(app, &moves)
}

// ---------------------------------------------------------------------------------------------
// Keep? dialog

pub struct Keep {
    inverse: Call,
    seq: Option<u64>,
    until: Instant,
    timer: Option<RegistrationToken>,
    what: String,
}

pub fn keep_active(app: &App) -> bool {
    app.ui.keep.is_some()
}

fn keep_start(app: &mut App, inverse: Call, what: String) {
    // A second risky change while one is open keeps the first.
    keep_done(app, true);
    let seq = app.core.journal.last().map(|e| e.seq);
    let timer = app
        .handle()
        .insert_source(Timer::from_duration(Duration::from_millis(250)), |_, _, app: &mut App| {
            let Some(k) = app.ui.keep.as_ref() else { return TimeoutAction::Drop };
            if Instant::now() >= k.until {
                keep_done(app, false);
                return TimeoutAction::Drop;
            }
            keep_place(app);
            TimeoutAction::ToDuration(Duration::from_secs(1))
        })
        .ok();
    app.ui.keep = Some(Keep { inverse, seq, until: Instant::now() + KEEP_FOR, timer, what });
}

/// Ends the question: `keep` leaves the change, else it is reverted (and its journal entry dropped).
pub fn keep_done(app: &mut App, keep: bool) {
    let Some(mut k) = app.ui.keep.take() else { return };
    if let Some(t) = k.timer.take() {
        app.handle().remove(t);
    }
    for r in app.roles() {
        if matches!(r, Role::Keep(_)) {
            app.unmap(&r);
        }
    }
    if keep {
        return;
    }
    if k.seq.is_some() && app.core.journal.last().map(|e| e.seq) == k.seq {
        app.core.journal.pop();
    }
    if let Err(e) = crate::actions::run(app, k.inverse, false, false, false) {
        eprintln!("luneod: revert monitor change: {}", e.message);
    }
    crate::setup::monitors_changed(app);
}

fn secs_left(k: &Keep) -> u64 {
    k.until.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u64
}

/// Places (and redraws) the dialog on every output; the focused one takes the keyboard.
fn keep_place(app: &mut App) {
    if app.ui.keep.is_none() || !app.ready() {
        return;
    }
    let focused = if crate::wmc::on(app) {
        crate::wmc::active_output(app)
    } else {
        app.core.hypr.as_ref().and_then(|h| h.model.focused_monitor.clone())
    };
    let outs = app.user_output_names();
    for r in app.roles() {
        if let Role::Keep(o) = &r
            && !outs.contains(o)
        {
            app.unmap(&r);
        }
    }
    for out in outs {
        let spec = Spec {
            layer: Layer::Overlay,
            anchor: Anchor::empty(),
            size: (KEEP_W as u32, KEEP_H as u32),
            margin: [0; 4],
            keyboard: if focused.as_deref() == Some(out.as_str()) { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None },
            input: true,
            namespace: "luneo-keep",
            output: Some(out.clone()),
            tiny: false,
        };
        let role = Role::Keep(out);
        app.place(role.clone(), spec);
        if app.is_mapped(&role) {
            draw_keep(app, &role);
        }
    }
}

pub fn draw_keep(app: &mut App, role: &Role) {
    let Some(k) = app.ui.keep.as_ref() else { return };
    let (what, left) = (k.what.clone(), secs_left(k));
    let t = app.theme;
    app.present(role, move |_, c, w, h| {
        let f = |size: f32, strong: bool| Font { family: t.font_ui, size, weight: if strong { t.weight_strong } else { 400 } };
        let r = t.radius.min(10.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), t.accent);
        let p = 20.0;
        c.text(p, 28.0, "Keep this display setting?", f(t.fs_large.min(16.0), true), t.text);
        c.text(p, 56.0, &what, f(t.fs_body, false), t.muted);
        c.text(p, 80.0, &format!("Reverting in {left} s unless you keep it."), f(t.fs_body, false), t.muted);
        let bw = w - 2.0 * p;
        c.rect(p, 96.0, bw, 4.0, t.surface_hi);
        c.rect(p, 96.0, bw * (left as f32 / KEEP_FOR.as_secs() as f32).clamp(0.0, 1.0), 4.0, t.accent);
        let mut hits = Hits::default();
        let bf = f(t.fs_small, false);
        let by = h - 30.0;
        let keep = "Keep · enter";
        let rev = "Revert · esc";
        let kw = c.measure(keep, bf) + 24.0;
        let rw = c.measure(rev, bf) + 24.0;
        let kx = w - p - kw;
        let rx = kx - 10.0 - rw;
        c.border(rx, by - 12.0, rw, 24.0, 0.0, 1.0, t.line_strong);
        c.text(rx + 12.0, by, rev, bf, t.muted);
        c.border(kx, by - 12.0, kw, 24.0, 0.0, 1.0, t.accent);
        c.text(kx + 12.0, by, keep, bf, t.text);
        hits.push(rx, by - 14.0, rw, 28.0, Hit::KeepRevert);
        hits.push(kx, by - 14.0, kw, 28.0, Hit::KeepYes);
        hits
    });
}

/// Keys while the dialog is up: Enter keeps, Esc reverts, everything else waits.
pub fn keep_key(app: &mut App, k: &KeyIn) -> bool {
    if !keep_active(app) {
        return false;
    }
    match k.sym {
        Keysym::Return | Keysym::KP_Enter => keep_done(app, true),
        Keysym::Escape => keep_done(app, false),
        _ => {}
    }
    true
}

pub fn keep_click(app: &mut App, role: &Role, x: f32, y: f32) {
    match app.hits(role).and_then(|h| h.at(x, y)).cloned() {
        Some(Hit::KeepYes) => keep_done(app, true),
        Some(Hit::KeepRevert) => keep_done(app, false),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Hotplug

/// Hyprland's monitors changed: re-place an open dialog, tell about a new unknown monitor.
pub fn changed(app: &mut App) {
    if keep_active(app) {
        keep_place(app);
    }
    let wm = crate::wmc::on(app);
    let names: Vec<(String, String, i64, i64, f64)> = if wm {
        crate::wmout::outputs(app).into_iter().map(|o| (o.name, o.desc, o.w, o.h, o.hz)).collect()
    } else {
        app.core
            .hypr
            .as_ref()
            .map(|h| h.model.monitors.iter().map(|m| (m.name.clone(), m.description.clone(), m.width, m.height, m.refresh)).collect())
            .unwrap_or_default()
    };
    let first = app.ui.seen_outputs.is_none();
    let seen = app.ui.seen_outputs.get_or_insert_with(HashSet::new);
    let mut new = Vec::new();
    for n in &names {
        if seen.insert(n.0.clone()) && !first && !crate::capture::testmon::is_test(&n.0) {
            new.push(n.clone());
        }
    }
    let rules = rules(app);
    for (name, desc, w, h, hz) in new {
        let known = if wm {
            crate::wmout::entry_for(&app.core.config.output, &name, &desc, app.core.wm.outputs.iter().any(|o| o.name == name)).is_some()
        } else {
            rules.iter().any(|r| r.get("output").and_then(Json::as_str).is_some_and(|o| rule_matches(o, &name, &desc)))
        };
        if known {
            continue;
        }
        let id = format!("monitor-new-{name}");
        let title = format!("New monitor: {}", if desc.is_empty() { name.clone() } else { desc.clone() });
        let body = format!("{name} · {w}×{h} @ {hz:.0} Hz · click to set it up");
        let mut it = crate::items::needs(&id, "display", title, body, crate::items::Urgency::Normal);
        it.kind = crate::items::Kind::Notice;
        it.dismissable = true;
        it.target = Some(crate::items::Target::Command(format!("{} panel setup", crate::hyprconf::luneo_bin())));
        let (id, _) = app.core.items.add(it);
        app.items_changed(Some(&id));
    }
    crate::setup::monitors_changed(app);
    crate::lid::outputs_changed(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_scales() {
        assert_eq!(scales(1920, 1200)[..6], [0.5, 0.5333, 0.6, 0.625, 0.6667, 0.75]);
        assert!(scales(3440, 1440).contains(&1.6) && !scales(3440, 1440).contains(&1.5));
    }

    #[test]
    fn docking() {
        // A 1280×800 panel and a 3440×1440 monitor to its right.
        let big = (1280, 0, 3440, 1440);
        let c = candidates(1280, 800, &[big]);
        assert!(c.contains(&(0, 0)) && c.contains(&(0, 640)) && c.contains(&(4720, 0)));
        assert_eq!(nearest(&c, 100, 30), Some((0, 0)));
        // From the left side, → goes round to the right side.
        assert_eq!(step_dock(&c, (0, 0), 1, 0).map(|p| p.0), Some(1280));
        // Slide down along the edge stops at centre alignment (y = 320).
        assert_eq!(slide((0, 0, 1280, 800), &[big], 0, 1, 400), Some((0, 320)));
    }

    #[test]
    fn modes_sorted() {
        let m = Mon { modes: vec!["1920x1080@60.00".into(), "3440x1440@59.97".into(), "3440x1440@99.98".into()], ..Default::default() };
        assert_eq!(sorted_modes(&m), vec!["3440x1440@99.98", "3440x1440@59.97", "1920x1080@60.00"]);
    }
}
