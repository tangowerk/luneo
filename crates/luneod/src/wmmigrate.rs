//! W8 (B-140): `[hypr]` → luneo-wm's own sections (`[[output]]`, `[input]`, `[look]`,
//! `[[window_rule]]`, crates/wmconf), docs/w8-luneo-wm.md "Config".
//!
//! One-shot per config file: at every luneod start (any compositor, before the config is
//! parsed) it runs only when `luneo.toml.pre-w8` doesn't exist next to the config. It writes that
//! backup first, then adds the sections; an entry the target already has (output by name, rule by
//! name, a key of `[input]`/`[look]`) is never touched. With the backup present nothing happens:
//! entries removed later stay removed, `[hypr]` changes made afterwards are not carried over (to
//! redo it: delete the backup and restart luneod). `[hypr]` itself stays untouched. The report
//! (what was taken over, what not and why) is in introspect `.wmconf` and `luneo doctor`
//! ("Config for luneo-wm"). Touchpad/pointer keys take the value Hyprland ran with, luneo's
//! Hyprland default included (touchpad scroll_factor 0.4, C-11). Configs migrated before C-11 don't
//! get them: luneo-wm's defaults apply, Setup → luneo-wm → Input sets them.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value as Json, json};
use toml::{Table, Value};
use toml_edit::{DocumentMut, Item};

/// What the last run found (introspect `.wmconf`).
#[derive(Default, Debug, Clone, Serialize)]
pub struct State {
    /// What the migration took over and the file still has (this start, or recomputed from the
    /// backup and checked against the file).
    pub migrated: Vec<String>,
    /// When the migration ran (the backup's mtime, local time), None: not yet.
    pub done_at: Option<String>,
    /// The backup exists, but the file has none of the four sections while `[hypr]` has
    /// something for them (rolled back with cp, or removed by hand).
    pub missing: bool,
    /// Taken over by this start.
    pub now: Vec<String>,
    /// Not taken over: (item, reason).
    pub skipped: Vec<(String, String)>,
    /// Taken over with something left out or changed.
    pub notes: Vec<String>,
    pub backup: Option<String>,
    pub error: Option<String>,
    /// The pre-w9 step: `[[hypr.bind]]` → `[[bind]]` (w9.rs).
    pub w9: w9::State,
}

impl State {
    pub fn json(&self) -> Json {
        json!({
            "migrated": self.migrated,
            "done_at": self.done_at,
            "missing": self.missing,
            "now": self.now,
            "skipped": self.skipped.iter().map(|(i, r)| json!({ "item": i, "reason": r })).collect::<Vec<_>>(),
            "notes": self.notes,
            "backup": self.backup,
            "error": self.error,
            "w9": self.w9.json(),
        })
    }
}

/// One candidate: target key and what to write.
struct Item_ {
    key: String,
    label: String,
    write: Write,
    /// From luneo's Hyprland defaults, not the user's `[hypr]` (doesn't count for `missing`).
    by_default: bool,
}

enum Write {
    Output(toml_edit::Table),
    Key { section: &'static str, key: &'static str, value: toml_edit::Value },
    Rule(toml_edit::Table),
}

/// Result of one run over a text.
#[derive(Default, Debug)]
pub struct Outcome {
    /// The new text, None when nothing changed.
    pub text: Option<String>,
    /// How many entries `[hypr]` had to take over (also the ones the target already had).
    pub candidates: usize,
    /// Of those, the ones that make a file without the sections "missing": the user's own entries,
    /// not luneo's Hyprland defaults and not touchpad/pointer keys (the Input page unsets them when
    /// they are reset, which can empty `[input]`).
    pub own: usize,
    pub now: Vec<String>,
    /// The target keys of `now` ("input.tap", "output:eDP-1", …).
    pub now_keys: Vec<String>,
    pub skipped: Vec<(String, String)>,
    pub notes: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Mapping

fn tj(v: &Value) -> Json {
    serde_json::to_value(v).unwrap_or(Json::Null)
}

fn num(v: &Value) -> Option<f64> {
    v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
}

/// Hyprland gaps as (top, right, bottom, left): a number, a table of sides, or a CSS-like string
/// "t r b l" / "t,r,b,l" (1, 2 or 4 values).
fn sides(v: &Value) -> Option<[f64; 4]> {
    if let Some(n) = num(v) {
        return Some([n; 4]);
    }
    if let Some(t) = v.as_table() {
        let s = |k: &str| t.get(k).and_then(num).unwrap_or(0.0);
        return Some([s("top"), s("right"), s("bottom"), s("left")]);
    }
    let s = v.as_str()?;
    let n: Vec<f64> = s.split([',', ' ']).filter(|p| !p.is_empty()).map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    match n[..] {
        [a] => Some([a; 4]),
        [a, b] => Some([a, b, a, b]),
        [a, b, c] => Some([a, b, c, b]),
        [a, b, c, d] => Some([a, b, c, d]),
        _ => None,
    }
}

fn vrr_name(v: &Value) -> Option<&'static str> {
    match v.as_integer().or_else(|| v.as_bool().map(i64::from))? {
        0 => Some("off"),
        1 => Some("on"),
        2 | 3 => Some("fullscreen"),
        _ => None,
    }
}

/// A `[hypr]` list as hyprconf's keyed() reads it: a later entry with the same key replaces an
/// earlier one (in its place). Entries without the key are kept as they are.
fn resolve<'a>(list: &'a [Value], key: &str) -> Vec<&'a Table> {
    let mut out: Vec<&Table> = Vec::new();
    for t in list.iter().filter_map(Value::as_table) {
        let k = t.get(key).and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty());
        match k.and_then(|k| out.iter().position(|o| o.get(key).and_then(Value::as_str).map(str::trim) == Some(k))) {
            Some(i) => out[i] = t,
            None => out.push(t),
        }
    }
    out
}

fn outputs(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>, notes: &mut Vec<String>) {
    let misc_vrr = hypr.get("misc").and_then(|m| m.get("vrr"));
    let Some(list) = hypr.get("monitor").and_then(Value::as_array) else { return };
    for m in resolve(list, "output") {
        let name = m.get("output").and_then(Value::as_str).unwrap_or("").trim().to_string();
        let label = format!("output {name}");
        if name.is_empty() {
            skipped.push(("output (no name)".into(), "a rule for every monitor: luneo-wm uses each monitor's preferred mode".into()));
            continue;
        }
        if m.get("enabled").and_then(Value::as_bool) == Some(false) {
            skipped.push((label, "switched off in [hypr] (enabled = false): the rule isn't in effect".into()));
            continue;
        }
        let mut t = toml_edit::Table::new();
        t.insert("name", toml_edit::value(name.as_str()));
        let mut left = Vec::new();
        if m.get("disabled").and_then(Value::as_bool) == Some(true) {
            t.insert("enabled", toml_edit::value(false));
        }
        if let Some(v) = m.get("mode") {
            match v.as_str().map(str::trim) {
                Some("" | "preferred") => {}
                Some(s) if s.parse::<luneo_wmconf::Mode>().is_ok() => {
                    t.insert("mode", toml_edit::value(s));
                }
                _ => left.push(format!("mode {}", tj(v))),
            }
        }
        if let Some(v) = m.get("position") {
            match v.as_str().map(str::trim) {
                Some(s) if s.starts_with("auto") || s.is_empty() => {}
                Some(s) if s.parse::<luneo_wmconf::Position>().is_ok() => {
                    t.insert("position", toml_edit::value(s));
                }
                _ => left.push(format!("position {}", tj(v))),
            }
        }
        if let Some(v) = m.get("scale") {
            match num(v) {
                Some(s) if (0.25..=10.0).contains(&s) => {
                    t.insert("scale", if v.is_integer() { toml_edit::value(s as i64) } else { toml_edit::value(s) });
                }
                None if v.as_str() == Some("auto") => {}
                _ => left.push(format!("scale {}", tj(v))),
            }
        }
        match m.get("vrr").or(misc_vrr) {
            Some(v) => match vrr_name(v) {
                Some(n) => {
                    t.insert("vrr", toml_edit::value(n));
                }
                None => left.push(format!("vrr {}", tj(v))),
            },
            None => {}
        }
        for k in m.keys().filter(|k| !["output", "enabled", "disabled", "mode", "position", "scale", "vrr"].contains(&k.as_str())) {
            left.push(k.clone());
        }
        if !left.is_empty() {
            notes.push(format!("{label}: left out {} (no luneo-wm setting)", left.join(", ")));
        }
        items.push(Item_ { key: format!("output:{name}"), label, write: Write::Output(t), by_default: false });
    }
}

const INPUT_STR: [&str; 4] = ["kb_layout", "kb_variant", "kb_options", "kb_model"];
const INPUT_NUM: [&str; 2] = ["repeat_rate", "repeat_delay"];

/// The touchpad and pointer keys of `[input]` (a-06) and where Hyprland keeps each, in
/// priority order. `input.natural_scroll` (mice only in Hyprland) is not taken over: luneo-wm's one
/// natural_scroll follows the touchpad's.
const POINTER: [(&str, &[&str]); 8] = [
    ("tap", &["touchpad.tap-to-click"]),
    ("clickfinger", &["touchpad.clickfinger_behavior"]),
    ("natural_scroll", &["touchpad.natural_scroll"]),
    ("disable_while_typing", &["touchpad.disable_while_typing"]),
    ("scroll_factor", &["touchpad.scroll_factor"]),
    ("accel_profile", &["accel_profile"]),
    ("pointer_speed", &["sensitivity"]),
    ("left_handed", &["left_handed"]),
];

/// `[hypr.input]` keys without a luneo-wm counterpart, with the reason.
fn input_unmapped(path: &str) -> &'static str {
    match path {
        "scroll_factor" => "mouse wheels keep their notches in luneo-wm; [input] scroll_factor is for touchpads only",
        "touchpad" => "not a table",
        _ => "no luneo-wm setting yet",
    }
}

/// A written value as JSON (numbers as floats, like wmconf's serialized defaults).
fn ej(v: &toml_edit::Value) -> Json {
    match v {
        toml_edit::Value::Boolean(b) => json!(*b.value()),
        toml_edit::Value::Integer(i) => json!(*i.value() as f64),
        toml_edit::Value::Float(f) => json!(*f.value()),
        toml_edit::Value::String(s) => json!(s.value()),
        _ => Json::Null,
    }
}

/// A Hyprland bool: true/false or 0/1.
fn flag(v: &Value) -> Option<bool> {
    v.as_bool().or_else(|| match v.as_integer()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    })
}

/// The value at `path` ("touchpad.tap-to-click") below an `[input]` table.
fn at<'a>(t: Option<&'a Table>, path: &str) -> Option<&'a Value> {
    let (sec, k) = match path.split_once('.') {
        Some((s, k)) => (t?.get(s)?.as_table(), k),
        None => (t, path),
    };
    sec?.get(k)
}

/// One pointer key from its Hyprland value: the value, or why it is left out. Clamped values get
/// a note.
fn pointer_value(key: &str, from: &str, v: &Value, notes: &mut Vec<String>) -> Result<toml_edit::Value, String> {
    let unreadable = || format!("unreadable value {}", tj(v));
    let mut clamp = |lo: f64, hi: f64| -> Result<toml_edit::Value, String> {
        let x = num(v).filter(|x| x.is_finite()).ok_or_else(unreadable)?;
        let c = x.clamp(lo, hi);
        if c != x {
            notes.push(format!("input.{key}: Hyprland had {x} ({from}); luneo-wm allows {lo} … {hi}, taken over as {c}"));
        }
        Ok(if v.is_integer() && c == x { (x as i64).into() } else { c.into() })
    };
    match key {
        "scroll_factor" => clamp(0.1, 10.0),
        "pointer_speed" => clamp(-1.0, 1.0),
        "accel_profile" => match v.as_str().map(str::trim) {
            Some(p @ ("adaptive" | "flat")) => Ok(p.into()),
            Some("") => Err("empty: libinput's default, which is adaptive in luneo-wm too".into()),
            Some(p) if p.starts_with("custom") => Err("a custom curve, which luneo-wm doesn't have (adaptive or flat)".into()),
            _ => Err(unreadable()),
        },
        _ => flag(v).map(Into::into).ok_or_else(unreadable),
    }
}

/// luneo's Hyprland defaults' `[hypr.input]`.
fn hypr_defaults_input() -> Option<&'static Table> {
    crate::hyprconf::defaults().ok().and_then(|d| d.get("input")).and_then(Value::as_table)
}

fn input(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>, notes: &mut Vec<String>) {
    let inp = hypr.get("input").and_then(Value::as_table);
    for (k, v) in inp.into_iter().flatten() {
        let label = format!("input.{k}");
        if let Some(&key) = INPUT_STR.iter().find(|x| **x == k) {
            match v.as_str() {
                Some(s) => items.push(Item_ { key: label.clone(), label, write: Write::Key { section: "input", key, value: s.into() }, by_default: false }),
                None => skipped.push((label, "not a string".into())),
            }
        } else if let Some(&key) = INPUT_NUM.iter().find(|x| **x == k) {
            match v.as_integer().filter(|i| *i >= 0) {
                Some(i) => items.push(Item_ { key: label.clone(), label, write: Write::Key { section: "input", key, value: i.into() }, by_default: false }),
                None => skipped.push((label, "not a whole number".into())),
            }
        } else if k == "touchpad" && v.is_table() {
            for tk in v.as_table().into_iter().flat_map(|t| t.keys()) {
                let path = format!("touchpad.{tk}");
                if !POINTER.iter().any(|(_, from)| from.contains(&path.as_str())) {
                    skipped.push((format!("hypr.input.{path}"), "no luneo-wm setting yet".into()));
                }
            }
        } else if k == "natural_scroll" {
            // Mice only in Hyprland; luneo-wm has one value for touchpads and mice, the touchpad's
            // (the user's, luneo's Hyprland default, or Hyprland's off).
            let p = "touchpad.natural_scroll";
            let pad = at(inp, p).or_else(|| at(hypr_defaults_input(), p)).and_then(flag).unwrap_or(false);
            match flag(v) {
                Some(m) if m != pad => notes.push(format!(
                    "input.natural_scroll: Hyprland had {m} for mice and {pad} for touchpads; luneo-wm uses one value for both, the touchpad's"
                )),
                Some(_) => {}
                None => skipped.push((format!("hypr.{label}"), format!("unreadable value {}", tj(v)))),
            }
        } else if !POINTER.iter().any(|(_, from)| from.contains(&k.as_str())) {
            skipped.push((format!("hypr.{label}"), input_unmapped(k).into()));
        }
    }
    // The value Hyprland ran with: the user's, else luneo's Hyprland default (defaults.toml)
    // where that differs from luneo-wm's own default (touchpad scroll_factor 0.4), so both
    // sessions behave the same.
    let defaults = hypr_defaults_input();
    let wm_default = serde_json::to_value(luneo_wmconf::Input::default()).unwrap_or(Json::Null);
    for (key, from) in POINTER {
        let user = from.iter().find_map(|f| at(inp, f).map(|v| (*f, v)));
        let (path, v, by_default) = match user {
            Some((f, v)) => (f, v, false),
            None => match from.iter().find_map(|f| at(defaults, f).map(|v| (*f, v))) {
                Some((f, v)) => (f, v, true),
                None => continue,
            },
        };
        let hk = format!("hypr.input.{path}");
        let value = match pointer_value(key, path, v, notes) {
            Ok(value) => value,
            Err(why) => {
                if !by_default {
                    skipped.push((hk, why));
                }
                continue;
            }
        };
        if by_default && ej(&value) == wm_default[key] {
            continue;
        }
        let label = if by_default {
            format!("input.{key} (from input.{path}, luneo's Hyprland default)")
        } else {
            format!("input.{key} (from input.{path})")
        };
        items.push(Item_ { key: format!("input.{key}"), label, write: Write::Key { section: "input", key, value }, by_default });
    }
}

fn look(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>, notes: &mut Vec<String>) {
    let get = |sec: &str, k: &str| hypr.get(sec).and_then(|s| s.get(k));
    let mut push = |key: &'static str, from: &str, value: toml_edit::Value| {
        let label = format!("look.{key} (from {from})");
        items.push(Item_ { key: format!("look.{key}"), label, write: Write::Key { section: "look", key, value }, by_default: false });
    };
    if let Some(v) = get("general", "gaps_in") {
        match sides(v) {
            // Hyprland's gaps_in is each window's own margin: two neighbours are right + left
            // (or bottom + top) apart.
            Some([t, r, b, l]) => {
                let (h, w) = (l + r, t + b);
                if (h - w).abs() > 0.01 {
                    notes.push(format!("look.gap: Hyprland had {h} px across and {w} px down between windows; luneo-wm uses one gap, {}", h.max(w)));
                }
                push("gap", "general.gaps_in", gap_px("gap", h.max(w), notes).into());
            }
            None => skipped.push(("hypr.general.gaps_in".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("general", "gaps_out") {
        match sides(v) {
            Some(s) => {
                let max = s.iter().copied().fold(0.0, f64::max);
                if s.iter().any(|x| (x - max).abs() > 0.01) {
                    notes.push(format!("look.gap_out: Hyprland had {s:?} (top, right, bottom, left); luneo-wm uses one value, {max}"));
                }
                push("gap_out", "general.gaps_out", gap_px("gap_out", max, notes).into());
            }
            None => skipped.push(("hypr.general.gaps_out".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "rounding") {
        match v.as_integer().filter(|i| *i >= 0) {
            Some(i) => push("rounding", "decoration.rounding", i.into()),
            None => skipped.push(("hypr.decoration.rounding".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "dim_modal") {
        match v.as_bool() {
            Some(b) => push("dim_modal", "decoration.dim_modal", b.into()),
            None => skipped.push(("hypr.decoration.dim_modal".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "dim_strength") {
        match num(v).filter(|x| (0.0..=1.0).contains(x)) {
            Some(x) => push("dim_strength", "decoration.dim_strength", x.into()),
            None => skipped.push(("hypr.decoration.dim_strength".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    // Fading: luneo's motion settings ([hypr.motion], setup → Animations) and animations.enabled.
    let motion = hypr.get("motion");
    let enabled = get("animations", "enabled");
    if motion.is_some() || enabled.is_some() {
        let m = crate::hyprconf::Motion::from(motion);
        let fade = enabled.and_then(Value::as_bool) != Some(false) && m.style != "off" && m.fade;
        push("fade", "motion", fade.into());
        if fade && motion.is_some() {
            let ms = (173.0 * m.factor()).round() as i64;
            push("fade_ms", "motion", ms.into());
        }
    }
}

/// A gap in luneo-wm's range (0 … wmconf::MAX_GAP): a larger or negative Hyprland value would
/// fail the whole migration's check, so it is clamped with a note.
fn gap_px(key: &str, v: f64, notes: &mut Vec<String>) -> i64 {
    let max = i64::from(luneo_wmconf::MAX_GAP);
    let px = v.round() as i64;
    let c = px.clamp(0, max);
    if c != px {
        notes.push(format!("look.{key}: Hyprland had {px} px; luneo-wm allows 0 … {max}, taken over as {c}"));
    }
    c
}

const MATCH_OK: [&str; 2] = ["class", "title"];
const EFFECTS: [&str; 4] = ["monitor", "fullscreen", "float", "size"];

fn rules(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>, notes: &mut Vec<String>) {
    let Some(list) = hypr.get("window_rule").and_then(Value::as_array) else { return };
    for r in resolve(list, "name") {
        let Some(name) = r.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) else {
            skipped.push(("window_rule (no name)".into(), "rules are kept by name".into()));
            continue;
        };
        let label = format!("window_rule {name}");
        let Some(m) = r.get("match").and_then(Value::as_table).filter(|m| !m.is_empty()) else {
            let why = if r.keys().all(|k| k == "name" || k == "enabled") {
                "no match of its own: it switches one of luneo's Hyprland default rules on or off"
            } else {
                "no match"
            };
            skipped.push((label, why.into()));
            continue;
        };
        if let Some(k) = m.keys().find(|k| !MATCH_OK.contains(&k.as_str())) {
            skipped.push((label, format!("matches on {k}, which luneo-wm rules don't know (app_id/class and title only)")));
            continue;
        }
        let mut mt = toml_edit::InlineTable::new();
        let mut bad = None;
        for (from, to) in [("class", "app_id"), ("title", "title")] {
            let Some(v) = m.get(from) else { continue };
            if let Some(neg) = v.as_str().filter(|s| s.trim_start().starts_with("negative:")) {
                bad = Some(format!("{from} {neg:?} is a negative match, which luneo-wm rules don't have"));
                break;
            }
            match v.as_str().map(|s| (s, luneo_wmconf::Pattern::new(s))) {
                Some((s, Ok(_))) => {
                    mt.insert(to, s.into());
                }
                Some((_, Err(e))) => bad = Some(e),
                None => bad = Some(format!("{from} is not a string")),
            }
        }
        if let Some(e) = bad {
            skipped.push((label, e));
            continue;
        }
        let mut t = toml_edit::Table::new();
        t.insert("name", toml_edit::value(name));
        if r.get("enabled").and_then(Value::as_bool) == Some(false) {
            t.insert("enabled", toml_edit::value(false));
        }
        t.insert("match", Item::Value(toml_edit::Value::InlineTable(mt)));
        let mut left = Vec::new();
        let mut effects = 0;
        if let Some(v) = r.get("monitor") {
            match v.as_str().filter(|s| !s.trim().is_empty()) {
                Some(s) => {
                    t.insert("output", toml_edit::value(s));
                    effects += 1;
                }
                None => left.push(format!("monitor {}", tj(v))),
            }
        }
        if let Some(v) = r.get("fullscreen") {
            match v.as_bool() {
                Some(b) => {
                    t.insert("fullscreen", toml_edit::value(b));
                    effects += 1;
                }
                None => left.push(format!("fullscreen {}", tj(v))),
            }
        }
        if let Some(v) = r.get("float") {
            match v.as_bool() {
                Some(b) => {
                    t.insert("floating", toml_edit::value(b));
                    effects += 1;
                }
                None => left.push(format!("float {}", tj(v))),
            }
        }
        if let Some(v) = r.get("size") {
            let wh = match v {
                Value::Array(a) if a.len() == 2 => a.iter().map(|x| x.as_integer().filter(|i| *i > 0)).collect::<Option<Vec<_>>>(),
                Value::String(s) => s.split_whitespace().map(|x| x.parse::<i64>().ok().filter(|i| *i > 0)).collect::<Option<Vec<_>>>().filter(|v| v.len() == 2),
                _ => None,
            };
            match wh {
                Some(wh) => {
                    t.insert("size", toml_edit::value(format!("{}x{}", wh[0], wh[1])));
                    effects += 1;
                }
                None => left.push(format!("size {} (only fixed pixel sizes)", tj(v))),
            }
        }
        for k in r.keys().filter(|k| !["name", "enabled", "match"].contains(&k.as_str()) && !EFFECTS.contains(&k.as_str())) {
            left.push(k.clone());
        }
        if effects == 0 {
            skipped.push((label, format!("no effect luneo-wm rules know ({})", left.join(", "))));
            continue;
        }
        if !left.is_empty() {
            notes.push(format!("{label}: left out {}", left.join(", ")));
        }
        items.push(Item_ { key: format!("window_rule:{name}"), label, write: Write::Rule(t), by_default: false });
    }
}

// ---------------------------------------------------------------------------------------------
// Run over a text

/// Whether the target already has the item.
fn present(doc: &DocumentMut, key: &str) -> bool {
    let named = |list: &str, name: &str| {
        doc.get(list).and_then(Item::as_array_of_tables).is_some_and(|a| a.iter().any(|t| t.get("name").and_then(Item::as_str) == Some(name)))
    };
    if let Some(n) = key.strip_prefix("output:") {
        named("output", n)
    } else if let Some(n) = key.strip_prefix("window_rule:") {
        named("window_rule", n)
    } else {
        let (sec, k) = key.split_once('.').expect("section.key");
        doc.get(sec).and_then(|s| s.get(k)).is_some()
    }
}

/// The highest document position of any table in `t` (-1: none).
pub(crate) fn last_position(t: &toml_edit::Table) -> isize {
    let mut max = t.position().unwrap_or(-1);
    for (_, it) in t.iter() {
        match it {
            Item::Table(s) => max = max.max(last_position(s)),
            Item::ArrayOfTables(a) => {
                for s in a.iter() {
                    max = max.max(last_position(s));
                }
            }
            _ => {}
        }
    }
    max
}

/// Migrates `[hypr]` in `text` into the luneo-wm sections; `today` goes into the comment above
/// the first migrated section.
pub fn migrate(text: &str, today: &str) -> Result<Outcome, String> {
    let mut out = Outcome::default();
    let table: Table = toml::from_str(text).map_err(|e| format!("luneo.toml: {}", e.to_string().trim()))?;
    let Some(hypr) = table.get("hypr").and_then(Value::as_table) else { return Ok(out) };
    // The target sections must be valid before anything is added to them.
    luneo_wmconf::parse(text).map_err(|e| e.0)?;
    let mut items = Vec::new();
    outputs(hypr, &mut items, &mut out.skipped, &mut out.notes);
    input(hypr, &mut items, &mut out.skipped, &mut out.notes);
    look(hypr, &mut items, &mut out.skipped, &mut out.notes);
    rules(hypr, &mut items, &mut out.skipped, &mut out.notes);
    if hypr.contains_key("workspace_rule") {
        out.skipped.push(("hypr.workspace_rule".into(), "luneo-wm has islands, not numbered workspaces".into()));
    }

    out.candidates = items.len();
    let pointer = |k: &str| k.strip_prefix("input.").is_some_and(|k| POINTER.iter().any(|(p, _)| *p == k));
    out.own = items.iter().filter(|i| !i.by_default && !pointer(&i.key)).count();
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    // New tables get positions after every existing one: without them toml_edit renders them
    // between the elements of an array of tables that is split over the file.
    let mut pos = last_position(doc.as_table()) + 1;
    let mut first = true;
    for it in items {
        if present(&doc, &it.key) {
            continue;
        }
        let comment = first.then(|| format!("\n# luneo-wm: taken over from [hypr] on {today} (backup: luneo.toml.pre-w8)\n"));
        first = false;
        match it.write {
            Write::Output(t) | Write::Rule(t) => {
                let list = if it.key.starts_with("output:") { "output" } else { "window_rule" };
                let arr = doc.entry(list).or_insert(Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
                let arr = arr.as_array_of_tables_mut().ok_or_else(|| format!("{list} is not [[{list}]]"))?;
                let mut t = t;
                if let Some(c) = comment {
                    t.decor_mut().set_prefix(c);
                }
                t.set_position(Some(pos));
                pos += 1;
                arr.push(t);
            }
            Write::Key { section, key, value } => {
                let sec = doc.entry(section).or_insert_with(|| {
                    let mut t = toml_edit::Table::new();
                    if let Some(c) = &comment {
                        t.decor_mut().set_prefix(c.clone());
                    }
                    t.set_position(Some(pos));
                    pos += 1;
                    Item::Table(t)
                });
                let sec = sec.as_table_like_mut().ok_or_else(|| format!("{section} is not a table"))?;
                sec.insert(key, Item::Value(value));
            }
        }
        out.now.push(it.label);
        out.now_keys.push(it.key);
    }
    if out.now.is_empty() {
        return Ok(out);
    }
    let new = doc.to_string();
    luneo_wmconf::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    crate::config::Config::parse(&new).map_err(|e| format!("the migrated config would not be valid, nothing written: {e}"))?;
    out.text = Some(new);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// At luneod start

pub fn backup_path(config: &Path) -> PathBuf {
    let mut s = config.as_os_str().to_os_string();
    s.push(".pre-w8");
    PathBuf::from(s)
}

fn today() -> String {
    let stamp = crate::hyprconf::stamp();
    format!("{}-{}-{}", &stamp[..4], &stamp[4..6], &stamp[6..8])
}

/// A file's mtime as local "YYYY-MM-DD HH:MM".
fn mtime(path: &Path) -> Option<String> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    let secs = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as libc::time_t;
    // SAFETY: localtime_r writes into the local struct.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    Some(format!("{:04}-{:02}-{:02} {:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min))
}

/// Migrates the config file at `path` once (luneod start, before it is parsed). Never fails:
/// errors end up in the state.
pub fn run(path: &Path) -> State {
    let mut st = State::default();
    let backup = backup_path(path);
    if !backup.exists() {
        let res = (|| -> Result<Outcome, String> {
            let text = crate::config::read(path)?;
            if text.trim().is_empty() {
                return Ok(Outcome::default());
            }
            let out = migrate(&text, &today())?;
            // The backup closes the gate whenever [hypr] had something to take over, also when the
            // file already had all of it.
            if out.candidates > 0 {
                write_new(&backup, &pre_w8(&text)?)?;
            }
            if let Some(new) = &out.text
                && let Err(e) = crate::config::write(path, new)
            {
                // Not migrated after all: the next start tries again.
                return Err(match std::fs::remove_file(&backup) {
                    Ok(()) => e,
                    Err(r) => format!("{e}; the backup {} could not be removed ({r}): delete it and restart luneod", backup.display()),
                });
            }
            Ok(out)
        })();
        match res {
            Ok(out) => {
                if !out.now.is_empty() {
                    eprintln!("luneod: luneo-wm config: took over {} from [hypr]", out.now.join(", "));
                }
                st.now = out.now;
            }
            Err(e) => {
                eprintln!("luneod: luneo-wm config not migrated: {e}");
                st.error = Some(e);
            }
        }
    }
    if backup.exists() {
        // Done (now or before): what the migration takes over from the backup's [hypr], and
        // whether the file still has it.
        st.done_at = mtime(&backup).or_else(|| Some("?".into()));
        st.backup = Some(backup.display().to_string());
        let text = crate::config::read(path).ok();
        if let Ok(out) = std::fs::read_to_string(&backup).map_err(|e| e.to_string()).and_then(|t| migrate(&t, "")) {
            // Only what the file still has: entries removed since, and keys the mapping gained
            // after the migration ran (C-11), aren't counted.
            let doc = text.as_deref().and_then(|t| t.parse::<DocumentMut>().ok());
            st.migrated = out.now_keys.iter().zip(out.now).filter(|(k, _)| doc.as_ref().is_some_and(|d| present(d, k))).map(|(_, l)| l).collect();
            (st.skipped, st.notes) = (out.skipped, out.notes);
        }
        if let Some(text) = &text
            && let Ok(o) = migrate(text, "")
        {
            // luneo's Hyprland defaults alone (scroll_factor 0.4) don't make a file "missing".
            st.missing = !has_targets(text) && o.own > 0;
        }
    }
    st.w9 = w9::run(path, &today());
    st
}

/// Whether the text has any of luneo-wm's four sections.
fn has_targets(text: &str) -> bool {
    toml::from_str::<Table>(text).is_ok_and(|t| ["output", "input", "look", "window_rule"].iter().any(|k| t.contains_key(*k)))
}

/// The backup's text: the file without luneo-wm's four sections, so it is a valid pre-W8 config
/// for an older luneod also when the file already had some of them (comments and the rest kept).
pub fn pre_w8(text: &str) -> Result<String, String> {
    if !has_targets(text) {
        return Ok(text.to_string());
    }
    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    for k in ["output", "input", "look", "window_rule"] {
        doc.remove(k);
    }
    Ok(doc.to_string())
}

/// Writes a new file atomically (temp file + rename); a partial temp file is removed.
fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let tmp = crate::config::tmp_path(path);
    let res = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    res.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

pub mod w9;

#[cfg(test)]
mod tests;
