//! The panel, the OSD and items in it: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "osd.show",
        class: Class::ReadOnly,
        summary: "Show the OSD with a value (no system change)",
        schema: schema::<OsdParams>,
        run: osd_show,
        guest: true,
    },
    Def {
        name: "osd.hide",
        class: Class::ReadOnly,
        summary: "Hide the OSD",
        schema: schema::<Empty>,
        run: osd_hide,
        guest: true,
    },
    Def {
        name: "panel.toggle",
        class: Class::ReadOnly,
        summary: "Open or close the panel (search + dashboard) on the focused monitor; mode opens it in a mode (an open panel in another mode switches)",
        schema: schema::<PanelParams>,
        run: panel_toggle,
        guest: true,
    },
    Def {
        name: "panel.rows",
        class: Class::ReadOnly,
        summary: "luneo's clickable spots now, for mouse tools' ref: the panel or the luneo app with the keyboard (Music, Agents, Setup …): list rows (panel:row:…; in the Agents app a session row's click jumps into its terminal), agent sessions and their buttons (panel:agent:<name>[:jump|:test-monitor]; buttons show while the pointer is over the session: mouse:move ref=panel:agent:<name> first), apps on stage (panel:window:<address>), the search field (panel:search), quick buttons (panel:quick:<name>; a chip such as audio opens its view), volume bars (panel:level:<key>, @N for N %), media buttons (panel:media:…), notifications and their buttons, power buttons (panel:power:…), setup pages (panel:setup:<page>); and the frame around the apps on every monitor (panel:frame:…: app:<place> in the app list, agents (the dots), music, music:play, chip:<name>, clock, web:back|forward|reload|address|star for a browser app; each named with its monitor, panel:frame:clock/eDP-1; without /OUTPUT the active monitor's). Each: ref, title, group, global logical rect [x, y, w, h], sometimes what a click does. A ref is resolved when the click runs (lists re-sort). Right after a click this waits up to 1.2 s for a panel that closes and reopens in another mode",
        schema: schema::<Empty>,
        run: panel_rows,
        guest: true,
    },
    Def {
        name: "panel.show",
        class: Class::ReadOnly,
        summary: "Open the panel; mode: all (default), themes, clipboard, emoji, menu, keys, setup or folder (pick the folder of a workspace, workspace = id, or the folder a window moves to, window = 0x…); query puts text into its search (\"< …\" asks the AI), submit: true runs such an AI request right away (then ai_wait waits for the answer) or a shell command \"> …\" (in a terminal, background: true without; needs the agent grant)",
        schema: schema::<PanelParams>,
        run: panel_show,
        guest: true,
    },
    Def {
        name: "panel.ask",
        class: Class::ReadOnly,
        summary: "Open the panel in its AI view (Super+I): what is typed goes to luneo's AI",
        schema: schema::<PanelAskParams>,
        run: panel_ask,
        guest: true,
    },
    Def {
        name: "panel.hide",
        class: Class::ReadOnly,
        summary: "Close the panel",
        schema: schema::<Empty>,
        run: panel_hide,
        guest: true,
    },
    Def {
        name: "panel.type",
        class: Class::ReadOnly,
        summary: "Feed keys to the open panel: text plus <down> <up> <left> <right> <home> <end> <tab> <enter> <esc> <bs> <del> <f1>…<f24> <C-u> <S-enter>, modifiers C S A and M (Super) (tests)",
        schema: schema::<TypeParams>,
        run: panel_type,
        guest: true,
    },
    Def {
        name: "panel.snapshot",
        class: Class::ReadOnly,
        summary: "Render the panel in every mode, toasts and the media OSD offscreen into PAM files (visual checks)",
        schema: schema::<SnapshotParams>,
        run: panel_snapshot,
        guest: true,
    },
    Def {
        name: "item.add",
        class: Class::ReadOnly,
        summary: "Add or replace (same id) an item in the info panel's column; new ones show as toast",
        schema: schema::<ItemParams>,
        run: item_add,
        guest: true,
    },
    Def {
        name: "item.remove",
        class: Class::ReadOnly,
        summary: "Remove items by id or by source",
        schema: schema::<ItemRemoveParams>,
        run: item_remove,
        guest: true,
    },
    Def {
        name: "item.clear",
        class: Class::ReadOnly,
        summary: "Dismiss all dismissable items (\"Clear all\")",
        schema: schema::<Empty>,
        run: item_clear,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct TypeParams {
    keys: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct OsdParams {
    /// volume, brightness, mic or kbd.
    kind: String,
    value: u8,
    #[serde(default)]
    muted: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ItemParams {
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
    /// How long its toast stays on screen in ms (500–60000; default the user's panel.toast_ms).
    toast_ms: Option<u32>,
    /// The monitor for its toast (default: the one the user works on).
    output: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotParams {
    /// Directory for the files.
    dir: String,
    /// Scale (default 1.25).
    scale: Option<f32>,
    /// Search query for an extra results snapshot (default: none).
    query: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ItemRemoveParams {
    id: Option<String>,
    source: Option<String>,
}

pub(super) fn panel_toggle(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PanelParams = params(p)?;
    if chats_mode(&p) {
        let front = crate::chats::focused(app);
        if !dry {
            match front {
                Some(id) => {
                    if let Some(wm) = &app.core.wm.wm {
                        wm.close_window(id);
                    }
                }
                None => crate::chats::open(app, None),
            }
        }
        let effect = if front.is_some() { "Chats closed" } else { "Chats opened" };
        return Ok(Outcome { effect: effect.into(), inverse: None, key: None, state: json!({ "open": front.is_none() }) });
    }
    let mode = panel_mode(&p)?;
    if crate::pages::is_page(mode) {
        // A luneo app: the toggle closes it when it has the keyboard, else shows it.
        let close = crate::pages::focused(app) == Some(mode);
        if !dry {
            if close { crate::pages::close(app, mode) } else { palette::open_mode(app, p.output, mode) }
        }
        let effect = format!("{} {}", crate::pages::title(mode), if close { "closed" } else { "opened" });
        return Ok(Outcome { effect, inverse: None, key: None, state: json!({ "open": !close }) });
    }
    let open = !palette::is_open(app) || crate::card::elsewhere(app) || app.ui.pal.open.as_ref().is_some_and(|x| x.mode != mode);
    // Shared mode with a window holding the keyboard: the toggle focuses the panel instead.
    if !open && crate::card::wants_keyboard(app) {
        if !dry {
            crate::card::take_keyboard(app);
        }
        return Ok(Outcome { effect: "panel focused".into(), inverse: None, key: None, state: json!({ "open": true }) });
    }
    if !dry {
        if open { palette::open_mode(app, p.output, mode) } else { palette::close(app) }
    }
    Ok(Outcome { effect: if open { "panel opened" } else { "panel closed" }.into(), inverse: None, key: None, state: json!({ "open": open }) })
}

pub(super) fn panel_rows(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let rows = crate::card::rows(app);
    if rows.is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "nothing of luneo's is clickable now: the panel is closed, no luneo app has the keyboard and no frame shows (panel:show opens the panel)"));
    }
    Ok(Outcome { effect: format!("{} rows", rows.len()), inverse: None, key: None, state: json!(rows) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct PanelAskParams {
    /// Output name; default: the focused monitor.
    output: Option<String>,
}

pub(super) fn panel_ask(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PanelAskParams = params(p)?;
    if !dry {
        crate::corners::explicit_open(app);
        palette::open_ask(app, p.output);
    }
    Ok(Outcome { effect: "panel opened to ask".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn panel_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        palette::close(app);
    }
    Ok(Outcome { effect: "panel closed".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn panel_type(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: TypeParams = params(p)?;
    if !dry {
        palette::type_keys(app, &p.keys).map_err(failed)?;
    }
    Ok(Outcome { effect: format!("typed {:?}", p.keys), inverse: None, key: None, state: palette::state(app) })
}

pub(super) fn osd_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: OsdParams = params(p)?;
    let kind = OsdKind::parse(&p.kind).ok_or_else(|| Error::new(code::INVALID_PARAMS, "kind: volume, brightness, mic or kbd"))?;
    if !dry {
        app.show_osd(OsdState { kind, value: p.value.min(100), muted: p.muted });
    }
    Ok(Outcome { effect: format!("osd {} {}", p.kind, p.value.min(100)), inverse: None, key: None, state: Json::Null })
}

pub(super) fn osd_hide(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        app.hide_osd();
    }
    Ok(Outcome { effect: "osd hidden".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn panel_snapshot(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SnapshotParams = params(p)?;
    let files = if dry { Vec::new() } else { ui::snapshot(app, std::path::Path::new(&p.dir), p.scale.unwrap_or(1.25), p.query.as_deref().unwrap_or("")).map_err(failed)? };
    Ok(Outcome { effect: format!("{} file(s) in {}", files.len(), p.dir), inverse: None, key: None, state: json!({ "files": files }) })
}

pub(super) fn item_add(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ItemParams = params(p)?;
    toast_output(app, p.output.as_deref(), dry)?;
    let urgent = p.urgency == items::Urgency::Urgent;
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
        opened: false,
        added: None,
        notif: None,
    };
    let mut effect = format!("item {:?}", item.title);
    // The confirmation must say what its button would do.
    if let Some(d) = item.target.as_ref().and_then(items::Target::describe) {
        effect.push_str(&format!(" whose button {d}"));
    }
    let id = if dry { item.id.clone() } else { status::add_item(app, item) };
    if !dry {
        if let Some(ms) = p.toast_ms {
            crate::ui::retime_toast(app, &id, ms.clamp(500, 60_000));
        }
        match crate::ui::toast_on(app, &id) {
            Some(o) => {
                let ms = p.toast_ms.map_or(app.core.config.panel.toast_ms, |m| m.clamp(500, 60_000));
                let how = if urgent && p.toast_ms.is_none() { "until clicked".to_string() } else { format!("for {:.1} s", ms as f64 / 1000.0) };
                let moved = match p.output.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
                    Some(w) if w != o => format!(", not {w}"),
                    _ => String::new(),
                };
                effect.push_str(&format!(" (toast on {o}{moved} {how})"));
            }
            None if crate::card::is_open(app) => effect.push_str(" (no toast: the panel is open, the item is in its list)"),
            None if !urgent && app.core.config.notify.dnd => effect.push_str(" (no toast: do not disturb is on; urgency urgent shows anyway)"),
            None if !urgent && crate::games::quiet(app) => effect.push_str(" (no toast: game mode keeps it quiet)"),
            None => effect.push_str(" (no toast: an unchanged item or a quieter replacement)"),
        }
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id }) })
}

pub(super) fn item_remove(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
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

pub(super) fn item_clear(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let n = if dry {
        app.core.items.all().iter().filter(|i| i.dismissable).count()
    } else {
        crate::notify::note_clear_all(app);
        let n = app.core.items.clear();
        if n > 0 {
            status::items_changed(app);
        }
        n
    };
    Ok(Outcome { effect: format!("{n} item(s) dismissed"), inverse: None, key: None, state: json!({ "removed": n }) })
}
