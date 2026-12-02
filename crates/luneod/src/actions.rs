//! Action registry: every user-visible change goes through here (CLI, keybinds, later palette,
//! AI and MCP). Each action declares its class; reversible ones return their inverse, which the
//! journal keeps for `undo`; irreversible ones need `confirm`. Every action supports `dry_run`.

use luneo_proto::{ActionInfo, Call, Class, Error, RunResult, code};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::audio::Target;
use crate::osd::{OsdKind, OsdState};
use crate::{config, daemon, ipc, items, status, ui};

pub struct Outcome {
    /// Human-readable effect, e.g. "volume 40 → 45".
    pub effect: String,
    /// None: nothing changed (or nothing to undo).
    pub inverse: Option<Call>,
    /// Coalescing key for the journal (default: the action name).
    pub key: Option<String>,
    pub state: Json,
}

type RunFn = fn(&mut App, Json, bool) -> Result<Outcome, Error>;

pub struct Def {
    pub name: &'static str,
    pub class: Class,
    pub summary: &'static str,
    schema: fn() -> Json,
    run: RunFn,
}

fn schema<T: JsonSchema>() -> Json {
    let mut s = serde_json::to_value(schemars::schema_for!(T)).unwrap_or(Json::Null);
    if let Some(o) = s.as_object_mut() {
        o.remove("$schema");
        o.remove("title");
    }
    s
}

fn params<T: DeserializeOwned>(v: Json) -> Result<T, Error> {
    let v = if v.is_null() { json!({}) } else { v };
    serde_json::from_value(v).map_err(|e| Error::new(code::INVALID_PARAMS, e.to_string()))
}

fn failed(e: impl Into<String>) -> Error {
    Error::new(code::FAILED, e)
}

fn call(name: &str, params: Json) -> Call {
    Call { name: name.into(), params }
}

pub const ACTIONS: &[Def] = &[
    Def {
        name: "audio.volume",
        class: Class::Reversible,
        summary: "Set or change the volume of the default output or input (percent, 0..100)",
        schema: schema::<VolumeParams>,
        run: audio_volume,
    },
    Def {
        name: "audio.mute",
        class: Class::Reversible,
        summary: "Mute, unmute or toggle the default output or input",
        schema: schema::<MuteParams>,
        run: audio_mute,
    },
    Def {
        name: "display.brightness",
        class: Class::Reversible,
        summary: "Set or change the display brightness (percent)",
        schema: schema::<LevelParams>,
        run: display_brightness,
    },
    Def {
        name: "config.set",
        class: Class::Reversible,
        summary: "Set a config key in luneo.toml (dotted, e.g. osd.timeout_ms), keeping comments",
        schema: schema::<ConfigSetParams>,
        run: config_set,
    },
    Def {
        name: "config.unset",
        class: Class::Reversible,
        summary: "Remove a config key from luneo.toml (back to the default)",
        schema: schema::<ConfigKeyParams>,
        run: config_unset,
    },
    Def {
        name: "workspace.focus",
        class: Class::Reversible,
        summary: "Switch to a workspace by id",
        schema: schema::<WorkspaceParams>,
        run: workspace_focus,
    },
    Def {
        name: "window.close",
        class: Class::Irreversible,
        summary: "Close a window (default: the active one); unsaved data may be lost",
        schema: schema::<WindowParams>,
        run: window_close,
    },
    Def {
        name: "osd.show",
        class: Class::ReadOnly,
        summary: "Show the OSD with a value (no system change)",
        schema: schema::<OsdParams>,
        run: osd_show,
    },
    Def {
        name: "osd.hide",
        class: Class::ReadOnly,
        summary: "Hide the OSD",
        schema: schema::<Empty>,
        run: osd_hide,
    },
    Def {
        name: "panel.toggle",
        class: Class::ReadOnly,
        summary: "Open or close the info panel (keyboard mode by default)",
        schema: schema::<PanelParams>,
        run: panel_toggle,
    },
    Def {
        name: "panel.show",
        class: Class::ReadOnly,
        summary: "Open the info panel",
        schema: schema::<PanelParams>,
        run: panel_show,
    },
    Def {
        name: "panel.hide",
        class: Class::ReadOnly,
        summary: "Close the info panel",
        schema: schema::<Empty>,
        run: panel_hide,
    },
    Def {
        name: "panel.snapshot",
        class: Class::ReadOnly,
        summary: "Render strip, column, toasts and marker offscreen into PAM files (visual checks)",
        schema: schema::<SnapshotParams>,
        run: panel_snapshot,
    },
    Def {
        name: "item.add",
        class: Class::ReadOnly,
        summary: "Add or replace (same id) an item in the info panel's column; new ones show as toast",
        schema: schema::<ItemParams>,
        run: item_add,
    },
    Def {
        name: "item.remove",
        class: Class::ReadOnly,
        summary: "Remove items by id or by source",
        schema: schema::<ItemRemoveParams>,
        run: item_remove,
    },
    Def {
        name: "item.clear",
        class: Class::ReadOnly,
        summary: "Dismiss all dismissable items (\"Clear all\")",
        schema: schema::<Empty>,
        run: item_clear,
    },
];

pub fn find(name: &str) -> Option<&'static Def> {
    ACTIONS.iter().find(|d| d.name == name)
}

pub fn list() -> Vec<ActionInfo> {
    ACTIONS
        .iter()
        .map(|d| ActionInfo { name: d.name.into(), class: d.class, summary: d.summary.into(), params: (d.schema)() })
        .collect()
}

/// Runs an action. `journal`: record reversible changes (false while undoing).
pub fn run(app: &mut App, c: Call, dry_run: bool, confirm: bool, journal: bool) -> Result<RunResult, Error> {
    let def = find(&c.name).ok_or_else(|| Error::new(code::UNKNOWN_ACTION, format!("unknown action {:?}", c.name)))?;
    if def.class == Class::Irreversible && !dry_run && !confirm {
        let o = (def.run)(app, c.params.clone(), true)?;
        return Err(Error::new(
            code::NEEDS_CONFIRMATION,
            format!("{} cannot be undone: {}. Repeat with confirm: true (CLI: --yes).", def.name, o.effect),
        ));
    }
    let o = (def.run)(app, c.params.clone(), dry_run)?;
    let inverse = if def.class == Class::Reversible { o.inverse } else { None };
    if !dry_run {
        if journal && let Some(inv) = &inverse {
            let key = o.key.unwrap_or_else(|| def.name.to_string());
            app.core.journal.record(c.clone(), inv.clone(), key);
        }
        if def.class != Class::ReadOnly {
            ipc::broadcast(app, "action", json!({ "action": c, "effect": o.effect, "undo": !journal }));
        }
    }
    Ok(RunResult { action: c, dry_run, effect: o.effect, inverse, state: o.state })
}

/// Runs the inverse of the newest journal entry and removes the entry.
pub fn undo(app: &mut App, dry_run: bool) -> Result<RunResult, Error> {
    let e = app
        .core
        .journal
        .last()
        .cloned()
        .ok_or_else(|| Error::new(code::NOTHING_TO_UNDO, "nothing to undo"))?;
    let r = run(app, e.inverse, dry_run, true, false)?;
    if !dry_run {
        app.core.journal.pop();
    }
    Ok(r)
}

// ---------------------------------------------------------------------------------------------
// Params

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct VolumeParams {
    /// output (default) or input.
    #[serde(default)]
    target: Target,
    /// Absolute volume in percent.
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in configured steps (osd.volume_step), e.g. 1 or -1.
    step: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct MuteParams {
    #[serde(default)]
    target: Target,
    /// true/false; absent toggles.
    mute: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LevelParams {
    /// Absolute value in percent.
    value: Option<u8>,
    /// Relative change in percent.
    delta: Option<i32>,
    /// Relative change in configured steps (osd.brightness_step).
    step: Option<i32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigSetParams {
    /// Dotted key, e.g. `theme.name` or `osd.timeout_ms`.
    key: String,
    /// Bool, number, string or array.
    value: Json,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ConfigKeyParams {
    key: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WorkspaceParams {
    id: i64,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WindowParams {
    /// Hyprland window address (0x…); default: the active window.
    address: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OsdParams {
    /// volume, brightness, mic or kbd.
    kind: String,
    value: u8,
    #[serde(default)]
    muted: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PanelParams {
    /// keyboard (default: takes the keyboard, click outside closes) or pointer (closes when
    /// the pointer leaves).
    #[serde(default)]
    mode: Option<String>,
    /// Output name; default: the focused monitor.
    output: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ItemParams {
    /// Stable id: the same id replaces the item (default: generated).
    #[serde(default)]
    id: String,
    /// needs (stays until removed) or notice (dismissable). Default notice.
    #[serde(default)]
    kind: items::Kind,
    /// Who adds it, e.g. "claude" or "build" (also used by item.remove).
    source: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    urgency: items::Urgency,
    /// {"window": "0x…"}, {"workspace": 3} or {"command": "…"}.
    target: Option<items::Target>,
    /// Button label for the target (default Jump / Open).
    action: Option<String>,
    /// Needs items: may the user dismiss it (notices always can).
    #[serde(default)]
    dismissable: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SnapshotParams {
    /// Directory for the files.
    dir: String,
    /// Scale (default 1.25).
    scale: Option<f32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ItemRemoveParams {
    id: Option<String>,
    source: Option<String>,
}

/// New percent from value / delta / step (exactly one).
fn level(cur: u8, value: Option<u8>, delta: Option<i32>, step: Option<i32>, step_size: u8) -> Result<u8, Error> {
    let new = match (value, delta, step) {
        (Some(v), None, None) => v as i32,
        (None, Some(d), None) => cur as i32 + d,
        (None, None, Some(s)) => {
            // Snap to the step grid, so 37 +5 → 40, not 42.
            let st = step_size.max(1) as i32;
            if s > 0 { (cur as i32 / st + s) * st } else { ((cur as i32 + st - 1) / st + s) * st }
        }
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of value, delta, step")),
    };
    Ok(new.clamp(0, 100) as u8)
}

// ---------------------------------------------------------------------------------------------
// Actions

fn audio_volume(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: VolumeParams = params(p)?;
    let step = app.core.config.osd.volume_step;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let cur = a.current(p.target).ok_or_else(|| failed("no default audio device"))?;
    let new = level(cur.percent.min(100), p.value, p.delta, p.step, step)?;
    let changed = new != cur.percent;
    if !dry && changed {
        a.set(p.target, Some(new), None).map_err(failed)?;
    }
    let kind = if p.target == Target::Output { OsdKind::Volume } else { OsdKind::Mic };
    if !dry {
        app.show_osd(OsdState { kind, value: new, muted: cur.muted });
    }
    Ok(Outcome {
        effect: format!("{} volume {} → {new}", p.target.as_str(), cur.percent),
        inverse: changed.then(|| call("audio.volume", json!({ "target": p.target, "value": cur.percent }))),
        key: Some(format!("audio.volume:{}", p.target.as_str())),
        state: json!({ "target": p.target, "value": new, "muted": cur.muted }),
    })
}

fn audio_mute(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: MuteParams = params(p)?;
    let a = app.core.audio.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no PipeWire connection"))?;
    let cur = a.current(p.target).ok_or_else(|| failed("no default audio device"))?;
    let new = p.mute.unwrap_or(!cur.muted);
    let changed = new != cur.muted;
    if !dry && changed {
        a.set(p.target, None, Some(new)).map_err(failed)?;
    }
    let kind = if p.target == Target::Output { OsdKind::Volume } else { OsdKind::Mic };
    if !dry {
        app.show_osd(OsdState { kind, value: cur.percent.min(100), muted: new });
    }
    let word = |m: bool| if m { "muted" } else { "unmuted" };
    Ok(Outcome {
        effect: format!("{} {} → {}", p.target.as_str(), word(cur.muted), word(new)),
        inverse: changed.then(|| call("audio.mute", json!({ "target": p.target, "mute": cur.muted }))),
        key: Some(format!("audio.mute:{}", p.target.as_str())),
        state: json!({ "target": p.target, "value": cur.percent, "muted": new }),
    })
}

fn display_brightness(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LevelParams = params(p)?;
    let step = app.core.config.osd.brightness_step;
    let b = app.core.backlight.as_mut().ok_or_else(|| Error::new(code::UNAVAILABLE, "no backlight device"))?;
    let cur = b.percent().ok_or_else(|| failed("cannot read brightness"))?;
    let new = level(cur, p.value, p.delta, p.step, step)?.max(1);
    let changed = new != cur;
    if !dry && changed {
        b.set(new).map_err(failed)?;
    }
    if !dry {
        app.show_osd(OsdState { kind: OsdKind::Brightness, value: new, muted: false });
    }
    Ok(Outcome {
        effect: format!("brightness {cur} → {new}"),
        inverse: changed.then(|| call("display.brightness", json!({ "value": cur }))),
        key: Some("display.brightness".into()),
        state: json!({ "value": new }),
    })
}

fn config_change(app: &mut App, key: &str, value: Option<&Json>, dry: bool) -> Result<Outcome, Error> {
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let (new_text, old) = config::edit(&text, key, value).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    let show = |v: Option<&Json>| v.map_or("default".to_string(), |v| v.to_string());
    let inverse = changed.then(|| match &old {
        Some(v) => call("config.set", json!({ "key": key, "value": v })),
        None => call("config.unset", json!({ "key": key })),
    });
    Ok(Outcome {
        effect: format!("{key}: {} → {}", show(old.as_ref()), show(value)),
        inverse,
        key: Some(format!("config:{key}")),
        state: json!({ "key": key, "value": value }),
    })
}

fn config_set(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigSetParams = params(p)?;
    config_change(app, &p.key, Some(&p.value), dry)
}

fn config_unset(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ConfigKeyParams = params(p)?;
    config_change(app, &p.key, None, dry)
}

fn workspace_focus(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WorkspaceParams = params(p)?;
    let h = app.core.hypr.as_ref().ok_or_else(|| Error::new(code::UNAVAILABLE, "no Hyprland connection"))?;
    let cur = h.active_workspace();
    let changed = cur != Some(p.id);
    if !dry && changed {
        h.dispatch(&format!("hl.dsp.focus({{ workspace = \"{}\" }})", p.id)).map_err(failed)?;
    }
    Ok(Outcome {
        effect: format!("workspace {} → {}", cur.map_or("?".into(), |c| c.to_string()), p.id),
        inverse: cur.filter(|_| changed).map(|c| call("workspace.focus", json!({ "id": c }))),
        key: Some("workspace.focus".into()),
        state: json!({ "workspace": p.id }),
    })
}

fn window_close(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: WindowParams = params(p)?;
    let h = app.core.hypr.as_ref().ok_or_else(|| Error::new(code::UNAVAILABLE, "no Hyprland connection"))?;
    let active = h.model.active_window.as_ref();
    let address = match &p.address {
        Some(a) => a.clone(),
        None => active.map(|w| w.address.clone()).ok_or_else(|| failed("no active window"))?,
    };
    let hex = address.strip_prefix("0x").unwrap_or(&address);
    if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(Error::new(code::INVALID_PARAMS, format!("invalid window address {address:?}")));
    }
    let label = active
        .filter(|w| w.address == format!("0x{hex}"))
        .map_or(format!("0x{hex}"), |w| format!("{} \"{}\"", w.class, w.title));
    if !dry {
        h.dispatch(&format!("hl.dsp.window.close({{ window = \"address:0x{hex}\" }})")).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("close window {label}"), inverse: None, key: None, state: Json::Null })
}

fn osd_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: OsdParams = params(p)?;
    let kind = OsdKind::parse(&p.kind).ok_or_else(|| Error::new(code::INVALID_PARAMS, "kind: volume, brightness, mic or kbd"))?;
    if !dry {
        app.show_osd(OsdState { kind, value: p.value.min(100), muted: p.muted });
    }
    Ok(Outcome { effect: format!("osd {} {}", p.kind, p.value.min(100)), inverse: None, key: None, state: Json::Null })
}

fn osd_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        app.hide_osd();
    }
    Ok(Outcome { effect: "osd hidden".into(), inverse: None, key: None, state: Json::Null })
}

fn panel_args(p: PanelParams) -> Result<(ui::Mode, Option<String>), Error> {
    let mode = match p.mode.as_deref() {
        None | Some("keyboard") => ui::Mode::Keyboard,
        Some("pointer") => ui::Mode::Pointer,
        Some(m) => return Err(Error::new(code::INVALID_PARAMS, format!("mode {m:?}: keyboard or pointer"))),
    };
    Ok((mode, p.output))
}

fn panel_toggle(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let (mode, output) = panel_args(params(p)?)?;
    let open = app.ui.open.is_none();
    if !dry {
        ui::toggle_panel(app, mode, output);
    }
    let effect = if open { "panel opened" } else { "panel closed" };
    Ok(Outcome { effect: effect.into(), inverse: None, key: None, state: json!({ "open": open }) })
}

fn panel_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let (mode, output) = panel_args(params(p)?)?;
    if !dry {
        ui::open_panel(app, mode, output);
    }
    Ok(Outcome { effect: "panel opened".into(), inverse: None, key: None, state: Json::Null })
}

fn panel_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        ui::close_panel(app);
    }
    Ok(Outcome { effect: "panel closed".into(), inverse: None, key: None, state: Json::Null })
}

fn panel_snapshot(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SnapshotParams = params(p)?;
    let files = if dry { Vec::new() } else { ui::snapshot(app, std::path::Path::new(&p.dir), p.scale.unwrap_or(1.25)).map_err(failed)? };
    Ok(Outcome { effect: format!("{} file(s) in {}", files.len(), p.dir), inverse: None, key: None, state: json!({ "files": files }) })
}

fn item_add(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ItemParams = params(p)?;
    if p.source.trim().is_empty() || p.title.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "source and title must not be empty"));
    }
    let item = items::Item {
        id: p.id,
        kind: p.kind,
        source: p.source,
        title: p.title,
        body: p.body,
        urgency: p.urgency,
        target: p.target,
        action: p.action,
        dismissable: p.dismissable || p.kind == items::Kind::Notice,
        created: 0,
        read: false,
        added: None,
    };
    let effect = format!("item {:?}", item.title);
    let id = if dry { item.id.clone() } else { status::add_item(app, item) };
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id }) })
}

fn item_remove(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ItemRemoveParams = params(p)?;
    let n = match (&p.id, &p.source) {
        (Some(id), None) => app.core.items.get(id).is_some() as usize,
        (None, Some(src)) => app.core.items.all().iter().filter(|i| &i.source == src).count(),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of id, source")),
    };
    if !dry && n > 0 {
        match (&p.id, &p.source) {
            (Some(id), _) => {
                app.core.items.remove(id);
            }
            (_, Some(src)) => {
                app.core.items.remove_source(src);
            }
            _ => {}
        }
        status::items_changed(app);
    }
    Ok(Outcome { effect: format!("{n} item(s) removed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

fn item_clear(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let n = if dry {
        app.core.items.all().iter().filter(|i| i.dismissable).count()
    } else {
        let n = app.core.items.clear();
        if n > 0 {
            status::items_changed(app);
        }
        n
    };
    Ok(Outcome { effect: format!("{n} item(s) dismissed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_snap_to_grid() {
        assert_eq!(level(37, None, None, Some(1), 5).unwrap(), 40);
        assert_eq!(level(37, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(40, None, None, Some(-1), 5).unwrap(), 35);
        assert_eq!(level(98, None, None, Some(1), 5).unwrap(), 100);
        assert_eq!(level(50, None, Some(-80), None, 5).unwrap(), 0);
        assert!(level(50, Some(1), Some(1), None, 5).is_err());
    }

    #[test]
    fn schemas_generate() {
        for a in list() {
            assert!(a.params.is_object(), "{}", a.name);
        }
    }
}
