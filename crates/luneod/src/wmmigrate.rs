//! W8 (B-140): `[hypr]` → luneo-wm's own sections (`[[output]]`, `[input]`, `[look]`,
//! `[[window_rule]]`, crates/wmconf), docs/w8-luneo-wm.md "Config".
//!
//! Runs at every luneod start, on any compositor, before the config is parsed. Idempotent: an
//! entry the target already has (output by name, rule by name, a key of `[input]`/`[look]`) is
//! never touched, and an entry the user removed after it was migrated is not brought back while
//! its `[hypr]` source stays the same (the sources migrated last are kept per config file in
//! `$XDG_STATE_HOME/luneo/wm-migration.json`; a file with none of the four sections next to an
//! existing backup was restored and starts over). The first write backs the file up once as
//! `luneo.toml.pre-w8`. `[hypr]` itself stays untouched (the Hyprland session keeps using it
//! until W9). The report (what was taken over, what not and why) is in introspect `.wmconf` and
//! `luneo doctor` ("Config for luneo-wm").

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use toml::{Table, Value};
use toml_edit::{DocumentMut, Item};

/// What the last run found (introspect `.wmconf`).
#[derive(Default, Debug, Clone, Serialize)]
pub struct State {
    /// Everything taken over so far (all runs).
    pub migrated: Vec<String>,
    /// Taken over by this start.
    pub now: Vec<String>,
    /// Not taken over: (item, reason).
    pub skipped: Vec<(String, String)>,
    /// Taken over with something left out or changed.
    pub notes: Vec<String>,
    pub backup: Option<String>,
    pub error: Option<String>,
}

impl State {
    pub fn json(&self) -> Json {
        json!({
            "migrated": self.migrated,
            "now": self.now,
            "skipped": self.skipped.iter().map(|(i, r)| json!({ "item": i, "reason": r })).collect::<Vec<_>>(),
            "notes": self.notes,
            "backup": self.backup,
            "error": self.error,
        })
    }
}

/// What was migrated from which source value (kept between starts).
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Item key ("output:eDP-1", "input.kb_layout", "look.gap", "window_rule:wow") → the `[hypr]`
    /// value it came from when it was last migrated (or found already set).
    #[serde(default)]
    pub sources: BTreeMap<String, Json>,
    /// Items migrated so far, in order.
    #[serde(default)]
    pub migrated: Vec<String>,
}

/// `wm-migration.json`: one record per config file (canonical path), so isolated configs
/// (`LUNEO_CONFIG`) never touch each other's entries.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Records {
    #[serde(default)]
    pub files: BTreeMap<String, Record>,
}

/// The config path as the record's key: canonical when it can be resolved (the file or at least
/// its directory exists).
fn record_key(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).ok().or_else(|| {
        let dir = std::fs::canonicalize(path.parent()?).ok()?;
        Some(dir.join(path.file_name()?))
    });
    canon.unwrap_or_else(|| path.to_path_buf()).display().to_string()
}

/// Whether the text has any of luneo-wm's sections (a file without them next to an existing
/// backup was restored from it, or the user removed everything: both start over).
fn has_targets(text: &str) -> bool {
    toml::from_str::<Table>(text).is_ok_and(|t| ["output", "input", "look", "window_rule"].iter().any(|k| t.contains_key(*k)))
}

/// One candidate: target key, its `[hypr]` source and what to write.
struct Item_ {
    key: String,
    label: String,
    source: Json,
    write: Write,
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
    pub now: Vec<String>,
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
        let mut source = tj(&Value::Table(m.clone()));
        if m.get("vrr").is_none()
            && let Some(v) = misc_vrr
        {
            source["misc.vrr"] = tj(v);
        }
        items.push(Item_ { key: format!("output:{name}"), label, source, write: Write::Output(t) });
    }
}

const INPUT_STR: [&str; 4] = ["kb_layout", "kb_variant", "kb_options", "kb_model"];
const INPUT_NUM: [&str; 2] = ["repeat_rate", "repeat_delay"];

fn input(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>) {
    let Some(inp) = hypr.get("input").and_then(Value::as_table) else { return };
    for (k, v) in inp {
        let label = format!("input.{k}");
        if let Some(&key) = INPUT_STR.iter().find(|x| **x == k) {
            match v.as_str() {
                Some(s) => items.push(Item_ { key: label.clone(), label, source: tj(v), write: Write::Key { section: "input", key, value: s.into() } }),
                None => skipped.push((label, "not a string".into())),
            }
        } else if let Some(&key) = INPUT_NUM.iter().find(|x| **x == k) {
            match v.as_integer().filter(|i| *i >= 0) {
                Some(i) => items.push(Item_ { key: label.clone(), label, source: tj(v), write: Write::Key { section: "input", key, value: i.into() } }),
                None => skipped.push((label, "not a whole number".into())),
            }
        } else {
            skipped.push((format!("hypr.{label}"), "no luneo-wm setting yet".into()));
        }
    }
}

fn look(hypr: &Table, items: &mut Vec<Item_>, skipped: &mut Vec<(String, String)>, notes: &mut Vec<String>) {
    let get = |sec: &str, k: &str| hypr.get(sec).and_then(|s| s.get(k));
    let mut push = |key: &'static str, from: &str, source: Json, value: toml_edit::Value| {
        let label = format!("look.{key} (from {from})");
        items.push(Item_ { key: format!("look.{key}"), label, source, write: Write::Key { section: "look", key, value } });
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
                push("gap", "general.gaps_in", tj(v), (h.max(w).round() as i64).into());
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
                push("gap_out", "general.gaps_out", tj(v), (max.round() as i64).into());
            }
            None => skipped.push(("hypr.general.gaps_out".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "rounding") {
        match v.as_integer().filter(|i| *i >= 0) {
            Some(i) => push("rounding", "decoration.rounding", tj(v), i.into()),
            None => skipped.push(("hypr.decoration.rounding".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "dim_modal") {
        match v.as_bool() {
            Some(b) => push("dim_modal", "decoration.dim_modal", tj(v), b.into()),
            None => skipped.push(("hypr.decoration.dim_modal".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    if let Some(v) = get("decoration", "dim_strength") {
        match num(v).filter(|x| (0.0..=1.0).contains(x)) {
            Some(x) => push("dim_strength", "decoration.dim_strength", tj(v), x.into()),
            None => skipped.push(("hypr.decoration.dim_strength".into(), format!("unreadable value {}", tj(v)))),
        }
    }
    // Fading: luneo's motion settings ([hypr.motion], setup → Animations) and animations.enabled.
    let motion = hypr.get("motion");
    let enabled = get("animations", "enabled");
    if motion.is_some() || enabled.is_some() {
        let m = crate::hyprconf::Motion::from(motion);
        let fade = enabled.and_then(Value::as_bool) != Some(false) && m.style != "off" && m.fade;
        let source = json!({ "motion": motion.map(tj), "animations.enabled": enabled.map(tj) });
        push("fade", "motion", source.clone(), fade.into());
        if fade && motion.is_some() {
            let ms = (173.0 * m.factor()).round() as i64;
            push("fade_ms", "motion", source, ms.into());
        }
    }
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
        items.push(Item_ { key: format!("window_rule:{name}"), label, source: tj(&Value::Table(r.clone())), write: Write::Rule(t) });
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
fn last_position(t: &toml_edit::Table) -> isize {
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

/// Migrates `[hypr]` in `text` into the luneo-wm sections. `rec` is updated (sources seen,
/// items migrated); `today` goes into the comment above the first migrated section.
pub fn migrate(text: &str, rec: &mut Record, today: &str) -> Result<Outcome, String> {
    let mut out = Outcome::default();
    let table: Table = toml::from_str(text).map_err(|e| format!("luneo.toml: {}", e.to_string().trim()))?;
    let Some(hypr) = table.get("hypr").and_then(Value::as_table) else { return Ok(out) };
    // The target sections must be valid before anything is added to them.
    luneo_wmconf::parse(text).map_err(|e| e.0)?;
    let mut items = Vec::new();
    outputs(hypr, &mut items, &mut out.skipped, &mut out.notes);
    input(hypr, &mut items, &mut out.skipped);
    look(hypr, &mut items, &mut out.skipped, &mut out.notes);
    rules(hypr, &mut items, &mut out.skipped, &mut out.notes);
    if hypr.contains_key("workspace_rule") {
        out.skipped.push(("hypr.workspace_rule".into(), "luneo-wm has islands, not numbered workspaces".into()));
    }

    let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
    // New tables get positions after every existing one: without them toml_edit renders them
    // between the elements of an array of tables that is split over the file.
    let mut pos = last_position(doc.as_table()) + 1;
    let mut first = true;
    for it in items {
        if present(&doc, &it.key) {
            rec.sources.insert(it.key, it.source);
            continue;
        }
        if rec.sources.get(&it.key) == Some(&it.source) {
            out.skipped.push((it.label, "removed after it was migrated; [hypr] didn't change since".into()));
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
        rec.sources.insert(it.key.clone(), it.source);
        if !rec.migrated.contains(&it.key) {
            rec.migrated.push(it.key.clone());
        }
        out.now.push(it.label);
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

fn record_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo").join("wm-migration.json")
}

pub fn backup_path(config: &Path) -> PathBuf {
    let mut s = config.as_os_str().to_os_string();
    s.push(".pre-w8");
    PathBuf::from(s)
}

/// Migrates the config file at `path` (luneod start, before it is parsed). Never fails: errors
/// end up in the state.
pub fn run(path: &Path) -> State {
    run_with(path, &record_path())
}

pub fn run_with(path: &Path, rec_path: &Path) -> State {
    let mut st = State::default();
    let backup = backup_path(path);
    let key = record_key(path);
    let mut all: Records = std::fs::read_to_string(rec_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let saved = all.files.get(&key).cloned();
    let res = (|| -> Result<(Outcome, Record), String> {
        let text = crate::config::read(path)?;
        // Restored from the backup (none of the target sections left): start over.
        let restored = backup.exists() && !has_targets(&text);
        let mut rec = if restored { Record::default() } else { saved.clone().unwrap_or_default() };
        let stamp = crate::hyprconf::stamp();
        let today = format!("{}-{}-{}", &stamp[..4], &stamp[4..6], &stamp[6..8]);
        let out = migrate(&text, &mut rec, &today)?;
        if let Some(new) = &out.text {
            if !backup.exists() {
                write_new(&backup, &text)?;
            }
            crate::config::write(path, new)?;
        }
        Ok((out, rec))
    })();
    // The record changes only after the file was written (a failed run must not count as done).
    let rec = match res {
        Ok((out, rec)) => {
            if !out.now.is_empty() {
                eprintln!("luneod: luneo-wm config: took over {} from [hypr]", out.now.join(", "));
            }
            st.now = out.now;
            st.skipped = out.skipped;
            st.notes = out.notes;
            if saved.as_ref() != Some(&rec) {
                all.files.insert(key, rec.clone());
                if let Some(dir) = rec_path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                if let Ok(s) = serde_json::to_string_pretty(&all)
                    && let Err(e) = crate::config::write(rec_path, &s)
                {
                    eprintln!("luneod: {}: {e}", rec_path.display());
                }
            }
            rec
        }
        Err(e) => {
            eprintln!("luneod: luneo-wm config not migrated: {e}");
            st.error = Some(e);
            saved.unwrap_or_default()
        }
    };
    st.migrated = rec.migrated;
    st.backup = backup.exists().then(|| backup.display().to_string());
    st
}

/// Writes a new file atomically (temp file + rename); a partial temp file is removed.
fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("luneo.toml.pre-w8");
    let tmp = path.with_file_name(format!(".{name}.tmp"));
    let res = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path));
    res.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests;
