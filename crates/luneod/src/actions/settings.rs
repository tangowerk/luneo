//! luneo.toml: settings, key binds, autostart, luneo-wm's rules and monitors: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "keyboard.binds",
        class: Class::ReadOnly,
        summary: "The key binds (the same list as the panel's keys mode): group, what it does, keys, and the combo for keyboard:press; `query` filters by words",
        schema: schema::<KeysListParams>,
        run: keys_list,
        guest: true,
    },
    Def {
        name: "config.set",
        class: Class::Reversible,
        summary: "Set a config key in luneo.toml (dotted, e.g. osd.timeout_ms), keeping comments",
        schema: schema::<ConfigSetParams>,
        run: config_set,
        guest: true,
    },
    Def {
        name: "config.unset",
        class: Class::Reversible,
        summary: "Remove a config key from luneo.toml (back to the default)",
        schema: schema::<ConfigKeyParams>,
        run: config_unset,
        guest: true,
    },
    Def {
        name: "keyboard.layout",
        class: Class::Reversible,
        summary: "Set the keyboard layouts in one step: layout (xkb codes, comma separated, e.g. \"de,us\"), variant (per layout, comma separated), options (xkb options incl. the grp: switch key); null or empty goes back to the default",
        schema: schema::<KeyboardLayoutParams>,
        run: keyboard_layout,
        guest: true,
    },
    Def {
        name: "autostart.set",
        class: Class::Reversible,
        summary: "Set or remove autostart commands ([[autostart]] in luneo.toml, run once per login): cmd = the command, entry = { enabled } (enabled = false keeps it without running it), null removes it",
        schema: schema::<AutostartParams>,
        run: autostart_set,
        guest: true,
    },
    Def {
        name: "window.rules",
        class: Class::Reversible,
        summary: "Set or remove luneo-wm's window rules ([[window_rule]] in luneo.toml, kept by name): rule = { enabled, match: { app_id, title } (regexes over the whole text, at least one), output (an [[output]] name or connector), fullscreen, floating, size \"WxH\" }, null removes it; at = list index for a new rule (rules apply in order; default: the end). luneo-wm reloads the file itself",
        schema: schema::<WmRulesParams>,
        run: wm_rules,
        guest: true,
    },
    Def {
        name: "monitor.beam",
        class: Class::Reversible,
        summary: "The flicker filter of a TV set ([[beam]] in luneo.toml, by its name): \"off\", \"light\" or \"strong\", null: the default (off). It mixes neighbouring lines in interlaced modes, never in fullscreen games. Changes at once",
        schema: schema::<WmBeamParams>,
        run: wm_beam,
        guest: true, // luneod's own surfaces and state (XDG_STATE_HOME of the guest).
    },
    Def {
        name: "monitor.set",
        class: Class::Reversible,
        summary: "Set or remove luneo-wm's monitor entries ([[output]] in luneo.toml, kept by name: a connector like \"DP-2\" or \"desc:<make model serial>\"): output = { mode \"WxH\" or \"WxH@Hz\", position \"XxY\" (logical px), scale, transform normal|90|180|270|flipped|flipped-90|flipped-180|flipped-270, vrr off|on|fullscreen, enabled }, null removes the entry. luneo-wm reloads the file itself",
        schema: schema::<WmOutputsParams>,
        run: wm_outputs,
        guest: true,
    },
    Def {
        name: "keyboard.bind",
        class: Class::Reversible,
        summary: "Set the user's key binds on key combinations ([[bind]] in luneo.toml; keys like \"SUPER + SHIFT + W\" or \"SUPER + code:20\"; each entry: desc plus one of luneo (luneo CLI command), exec (shell command) or dsp (+ args, a window action: window.close, window.fullscreen with mode fullscreen|maximized|pseudo, window.float, window.swap, window.resize relative), options repeating/locked/release; {unbind: true} switches luneo's default off; entries null goes back to luneo's defaults); the compositor picks them up at once",
        schema: schema::<KeysBindParams>,
        run: keys_bind,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AutostartParams {
    changes: Vec<AutostartChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AutostartChange {
    /// The command (the entry's key).
    cmd: String,
    /// The whole entry without `cmd`; null removes it.
    entry: Option<Json>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WmRulesParams {
    rules: Vec<WmRuleChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WmRuleChange {
    /// The rule's name.
    name: String,
    /// The whole rule (its name is `name`); null removes it.
    #[serde(default)]
    rule: Option<Json>,
    /// Index in the list for a rule that doesn't exist yet; absent: at the end.
    #[serde(default)]
    at: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WmBeamParams {
    /// The `[[beam]]` entry's name.
    name: String,
    /// "off", "light" or "strong"; null: the default.
    #[serde(default)]
    flicker_filter: Option<luneo_wmconf::Flicker>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WmOutputsParams {
    outputs: Vec<WmOutputChange>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct WmOutputChange {
    /// The entry's name: connector or "desc:…".
    name: String,
    /// The whole entry without its name; null removes it.
    #[serde(default)]
    output: Option<Json>,
    /// Index in the list for an entry that doesn't exist yet; absent: at the end.
    #[serde(default)]
    at: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct KeysBindParams {
    binds: Vec<KeysBindParam>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct KeysBindParam {
    /// Key combination: modifiers and key joined by "+" ("SUPER + SHIFT + W", "XF86AudioMute", "SUPER + code:20").
    keys: String,
    /// The user's binds on these keys; null removes them (luneo's defaults apply again).
    entries: Option<Vec<Json>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigSetParams {
    /// Dotted key, e.g. `theme.name` or `osd.timeout_ms`.
    key: String,
    /// Bool, number, string or array.
    value: Json,
    /// Set by undo only (hidden from tools, ignored outside `undo`): where the old entry was
    /// (position, comments), to restore it exactly.
    #[serde(default)]
    #[schemars(skip)]
    slot: Option<Json>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigKeyParams {
    key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct KeysListParams {
    /// Words that must all appear in the group, description or keys (case-insensitive).
    query: Option<String>,
}

pub(super) fn keys_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: KeysListParams = params(p)?;
    crate::panel::load_lookup(app);
    let words: Vec<String> = p.query.unwrap_or_default().to_lowercase().split_whitespace().map(String::from).collect();
    let mut rows = Vec::new();
    for g in &app.ui.panel.lookup {
        for r in &g.rows {
            let keys = r.keys.join(" ");
            let mut hay = format!("{} {} {keys} {}", g.name, r.name, r.combo.as_deref().unwrap_or("")).to_lowercase();
            // Mouse binds are named after the gesture (Super Drag L): find them as "mouse" too.
            if ["drag", "click", "scroll", "wheel", "mouse"].iter().any(|w| hay.contains(w)) {
                hay.push_str(" mouse pointer button drag click");
            }
            if words.iter().all(|w| hay.contains(w.as_str())) {
                rows.push(json!({ "group": g.name, "does": r.name, "keys": keys, "combo": r.combo }));
            }
        }
    }
    Ok(Outcome { effect: format!("{} key binds", rows.len()), inverse: None, key: None, state: json!(rows) })
}

/// Checks one bind entry: an object with exactly one of luneo / exec / dsp, or `unbind = true`.
pub(super) fn check_bind(keys: &str, e: &Json) -> Result<(), String> {
    let Json::Object(m) = e else { return Err(format!("{keys}: an entry must be an object")) };
    const KNOWN: [&str; 18] = [
        "desc", "luneo", "exec", "dsp", "args", "unbind", "repeating", "locked", "release", "non_consuming", "transparent", "ignore_mods",
        "dont_inhibit", "long_press", "click", "drag", "allow_input_capture", "mouse",
    ];
    if let Some(k) = m.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(format!("{keys}: unknown field {k:?}"));
    }
    if m.get("unbind").and_then(Json::as_bool) == Some(true) {
        return Ok(());
    }
    let actions = ["luneo", "exec", "dsp"].iter().filter(|k| m.get(**k).and_then(Json::as_str).is_some_and(|s| !s.trim().is_empty())).count();
    if actions != 1 {
        return Err(format!("{keys}: needs exactly one of luneo, exec or dsp"));
    }
    if let Some(d) = m.get("dsp").and_then(Json::as_str)
        && !d.split('.').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return Err(format!("{keys}: dsp {d:?} is not a dispatcher name like window.close"));
    }
    Ok(())
}

/// Writes `new_text` (checked first) and applies it.
pub(super) fn write_config(app: &mut App, path: &std::path::Path, _text: &str, new_text: String) -> Result<(), Error> {
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::write(path, &new_text).map_err(failed)?;
    daemon::apply_config(app, cfg, new_text);
    Ok(())
}

pub(super) fn autostart_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AutostartParams = params(p)?;
    if p.changes.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "changes is empty"));
    }
    if p.changes.iter().any(|c| c.cmd.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "cmd is empty"));
    }
    let changes: Vec<(String, Option<Json>)> = p.changes.into_iter().map(|c| (c.cmd, c.entry)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = config::set_keyed(&text, "autostart", "cmd", &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        write_config(app, &path, &text, new_text)?;
    }
    let keys: Vec<&str> = changes.iter().map(|(k, _)| k.as_str()).collect();
    let inverse = changed.then(|| {
        let ch: Vec<Json> = changes
            .iter()
            .zip(&olds)
            .map(|((k, _), old)| {
                let old = old.clone().map(|mut o| {
                    if let Json::Object(m) = &mut o {
                        m.remove("cmd");
                    }
                    o
                });
                json!({ "cmd": k, "entry": old })
            })
            .collect();
        call("autostart.set", json!({ "changes": ch }))
    });
    Ok(Outcome {
        effect: format!("autostart: {}", keys.join(", ")),
        inverse,
        key: Some(format!("autostart:{}", keys.join(","))),
        state: json!({ "commands": keys }),
    })
}

/// The flicker filter of a TV set (Setup → Monitors).
pub(super) fn wm_beam(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WmBeamParams = params(p)?;
    if !crate::optional::is_on("beam") {
        return Err(Error::new(code::UNAVAILABLE, "Beam is switched off (Setup → Features)"));
    }
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, old) = config::set_flicker_filter(&text, &p.name, p.flicker_filter).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        if crate::wmc::outdated() {
            return Err(failed("luneo was updated: run `luneo restart-wm` first".to_string()));
        }
        write_config(app, &path, &text, new_text)?;
    }
    let shown = json!(p.flicker_filter.unwrap_or_default());
    Ok(Outcome {
        effect: format!("{}: flicker filter {}", p.name, shown.as_str().unwrap_or_default()),
        inverse: changed.then(|| call("monitor.beam", json!({ "name": p.name, "flicker_filter": old }))),
        key: Some(format!("monitor.beam:{}", p.name)),
        state: json!({ "flicker_filter": shown }),
    })
}

/// luneo-wm's `[[output]]` entries by name (Setup → Monitors on luneo-wm). The inverse puts a
/// removed entry back at its old index.
pub(super) fn wm_outputs(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WmOutputsParams = params(p)?;
    if p.outputs.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "outputs is empty"));
    }
    if p.outputs.iter().any(|c| c.name.trim().is_empty() || c.name.trim() == "desc:") {
        return Err(Error::new(code::INVALID_PARAMS, "name is empty"));
    }
    let changes: Vec<crate::setup_wmrules::Change> = p.outputs.into_iter().map(|c| (c.name, c.output, c.at)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = crate::wmout::set_outputs(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let names: Vec<&str> = changes.iter().map(|(n, _, _)| n.as_str()).collect();
    let inverse = changed.then(|| {
        let outs: Vec<Json> = changes
            .iter()
            .zip(&olds)
            .rev()
            .map(|((n, _, _), (old, at))| {
                let old = old.clone().map(|mut o| {
                    if let Json::Object(m) = &mut o {
                        m.remove("name");
                    }
                    o
                });
                json!({ "name": n, "output": old, "at": at })
            })
            .collect();
        call("monitor.set", json!({ "outputs": outs }))
    });
    Ok(Outcome {
        effect: format!("luneo-wm monitors: {}", names.join(", ")),
        inverse,
        key: Some(format!("monitor.set:{}", names.join(","))),
        state: json!({ "outputs": names }),
    })
}

/// luneo-wm's `[[window_rule]]` entries by name (Setup → Window rules). The inverse puts a removed
/// rule back at its old index.
pub(super) fn wm_rules(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WmRulesParams = params(p)?;
    if p.rules.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "rules is empty"));
    }
    // Names are matched exactly (a rule may be named " x "); only an empty one is refused.
    if p.rules.iter().any(|c| c.name.trim().is_empty()) {
        return Err(Error::new(code::INVALID_PARAMS, "name is empty"));
    }
    let changes: Vec<crate::setup_wmrules::Change> = p.rules.into_iter().map(|c| (c.name, c.rule, c.at)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = crate::setup_wmrules::set_rules(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let names: Vec<&str> = changes.iter().map(|(n, _, _)| n.as_str()).collect();
    let inverse = changed.then(|| {
        // Backwards, so a rename (remove + insert at the old index) is undone in the right order.
        let rules: Vec<Json> = changes.iter().zip(&olds).rev().map(|((n, _, _), (old, at))| json!({ "name": n, "rule": old, "at": at })).collect();
        call("window.rules", json!({ "rules": rules }))
    });
    Ok(Outcome {
        effect: format!("luneo-wm window rules: {}", names.join(", ")),
        inverse,
        // Edits of the same rules coalesce; adding or removing one is a step of its own (a delete
        // and a re-add of the same name must not merge into one undo).
        key: Some(format!(
            "window.rules:{}",
            changes
                .iter()
                .zip(&olds)
                .map(|((n, r, _), (old, _))| match (r.is_some(), old.is_some()) {
                    (true, true) => format!("={n}"),
                    (true, false) => format!("+{n}"),
                    _ => format!("-{n}"),
                })
                .collect::<Vec<_>>()
                .join(",")
        )),
        state: json!({ "rules": names }),
    })
}

pub(super) fn keys_bind(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: KeysBindParams = params(p)?;
    if p.binds.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "binds is empty"));
    }
    for b in &p.binds {
        for e in b.entries.iter().flatten() {
            check_bind(&b.keys, e).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        }
    }
    let changes: Vec<(String, Option<Vec<Json>>)> = p.binds.into_iter().map(|b| (b.keys, b.entries)).collect();
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, olds) = config::set_binds(&text, &changes).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        write_config(app, &path, &text, new_text)?;
    }
    let keys: Vec<&str> = changes.iter().map(|(k, _)| k.as_str()).collect();
    let inverse = changed.then(|| {
        let binds: Vec<Json> = changes.iter().zip(&olds).map(|((k, _), old)| json!({ "keys": k, "entries": old })).collect();
        call("keyboard.bind", json!({ "binds": binds }))
    });
    Ok(Outcome {
        effect: format!("key binds: {}", keys.join(", ")),
        inverse,
        key: Some(format!("keys:{}", keys.join(","))),
        state: json!({ "keys": keys }),
    })
}

pub(super) fn config_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigSetParams = params(p)?;
    // Slots come only from the journal: a tool, the search or IPC can't place entries with one.
    let slot = p.slot.filter(|_| undoing());
    // An undo's value is the file's own: never unquoted.
    let value = if slot.is_some() { p.value } else { unquote(p.value) };
    if slot.is_none() {
        config::check_choice(&p.key, &value).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    }
    config_change(app, &p.key, Some(&value), slot.as_ref(), dry)
}

/// Models sometimes send a string with its JSON quotes kept (`"\"ember\""`, `"'ember'"`):
/// one such layer is removed.
pub(super) fn unquote(v: Json) -> Json {
    let Json::String(s) = &v else { return v };
    let t = s.trim();
    if t.len() >= 2
        && t.starts_with('"')
        && t.ends_with('"')
        && let Ok(Json::String(inner)) = serde_json::from_str::<Json>(t)
    {
        return Json::String(inner);
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Json::String(t[1..t.len() - 1].to_string());
    }
    v
}

pub(super) fn config_unset(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigKeyParams = params(p)?;
    config_change(app, &p.key, None, None, dry)
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardLayoutParams {
    /// Required (an empty string goes back to the default), so the panel never runs this
    /// without values.
    layout: String,
    #[serde(default)]
    variant: Option<String>,
    #[serde(default)]
    options: Option<String>,
    /// Set by undo only (hidden from tools, ignored outside `undo`): where each old entry
    /// (layout, variant, options) was, as `[field, slot]` pairs in the order they are applied.
    #[serde(default)]
    #[schemars(skip)]
    slots: Option<Vec<(String, Json)>>,
}

/// The fields keyboard.layout writes (`kb_<field>`): config::KEYBOARD_LAYOUT_KEYS, which the AI
/// check reviews as XKB names only.
pub(super) const KB_FIELDS: [&str; 3] = ["layout", "variant", "options"];

/// Refuses a keyboard layout, variant or model that doesn't exist (an undo may go back to anything).
pub(super) fn known_keymap(app: &App, cfg: &config::Config) -> Result<(), Error> {
    let names = |i: &luneo_wmconf::Input| [&i.kb_layout, &i.kb_variant, &i.kb_options, &i.kb_model].map(String::clone);
    if undoing() || names(&cfg.input) == names(&app.core.config.input) || crate::keymap::known(&cfg.input) {
        return Ok(());
    }
    let i = &cfg.input;
    Err(Error::new(code::INVALID_PARAMS, format!("no such keyboard layout: {:?}, variant {:?}, model {:?} (XKB names, e.g. de, us)", i.kb_layout, i.kb_variant, i.kb_model)))
}

pub(super) fn keyboard_layout(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: KeyboardLayoutParams = params(p)?;
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let mut new_text = text.clone();
    let mut old = serde_json::Map::new();
    let mut slots: Vec<(String, Json)> = Vec::new();
    let layout = Some(p.layout.clone());
    // luneo-wm reads its own [input] (W8).
    let section = "input";
    let [fl, fv, fo] = KB_FIELDS;
    let mut fields = vec![(fl, &layout), (fv, &p.variant), (fo, &p.options)];
    // An undo goes in its slots' order: each slot was taken after the fields before it were
    // written, so they come back last first.
    let given = p.slots.as_deref().filter(|_| undoing()).unwrap_or_default();
    fields.sort_by_key(|(f, _)| given.iter().position(|(g, _)| g == f).unwrap_or(usize::MAX));
    for (field, v) in fields {
        let key = format!("{section}.kb_{field}");
        let v = v.as_ref().filter(|s| !s.trim().is_empty()).map(|s| json!(s.trim()));
        let slot = given.iter().find(|(g, _)| g == field).map(|(_, s)| s);
        let e = config::edit_slot(&new_text, &key, v.as_ref(), slot).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
        let (t, o) = (e.text, e.old);
        if let Some(s) = e.slot {
            slots.insert(0, (field.to_string(), s));
        }
        new_text = t;
        // The inverse's layout must be a string (it is required): "" = the default.
        old.insert(field.to_string(), o.unwrap_or(if field == "layout" { json!("") } else { Json::Null }));
    }
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    known_keymap(app, &cfg)?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let shown = |s: &Option<String>| s.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "default".into());
    Ok(Outcome {
        effect: format!("keyboard: {} {} {}", shown(&layout), shown(&p.variant), shown(&p.options)),
        inverse: changed.then(|| {
            if !slots.is_empty() {
                old.insert("slots".into(), json!(slots));
            }
            call("keyboard.layout", Json::Object(old))
        }),
        key: Some("keyboard.layout".into()),
        state: Json::Null,
    })
}
