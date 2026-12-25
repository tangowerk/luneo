//! Starting programs, files and pages; the apps on stage: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "app.default",
        class: Class::Reversible,
        summary: "Set the default app for a kind of file or link (category: browser, mail, files, text, images, video, music, pdf, archives; app: desktop id) or for single types (set: {mime: desktop id or null}); written to ~/.config/mimeapps.list",
        schema: schema::<AppsDefaultParams>,
        run: apps_default,
        guest: false, // the user's ~/.config/mimeapps.list
    },
    Def {
        name: "browser.open",
        class: Class::Acts,
        summary: "Open an http(s) URL as a browser app: through luneo's Chrome extension, else by starting the browser (`luneo url`, the link handler); nothing to undo",
        schema: schema::<BrowserOpenParams>,
        run: browser_open,
        guest: true,
    },
    Def {
        name: "file.open",
        class: Class::Acts,
        summary: "Open a file with its default app, or the folder it is in (folder: true); answers with the window it opened in (address, place); nothing to undo",
        schema: schema::<FileOpenParams>,
        run: file_open,
        guest: true,
    },
    Def {
        name: "app.list",
        class: Class::ReadOnly,
        summary: "The apps in place order (place, address, name, identity, monitor and half showing it, focus, notes, checklist) and each monitor's view (dual, ratio)",
        schema: schema::<Empty>,
        run: stage::app_list,
        guest: true,
    },
    Def {
        name: "app.show",
        class: Class::Reversible,
        summary: "Show an app (address or place) on a monitor (default: your last action's, else the active one) in place of the focused one or beside it (dual view, side left|right). Answers once shown",
        schema: schema::<stage::ShowParams>,
        run: stage::app_show,
        guest: true,
    },
    Def {
        name: "app.dual",
        class: Class::Reversible,
        summary: "Dual view on a monitor (default the active one): on, off or toggle (default)",
        schema: schema::<stage::DualParams>,
        run: stage::app_dual,
        guest: true,
    },
    Def {
        name: "app.ratio",
        class: Class::Reversible,
        summary: "The divider of the active monitor's dual view: the left half's share, 0.2–0.8 (0.5 halves)",
        schema: schema::<stage::RatioParams>,
        run: stage::app_ratio,
        guest: true,
    },
    Def {
        name: "app.swap",
        class: Class::Reversible,
        summary: "Swap the halves of the active monitor's dual view",
        schema: schema::<Empty>,
        run: stage::app_swap,
        guest: true,
    },
    Def {
        name: "app.place",
        class: Class::Reversible,
        summary: "Move an app (default the focused one) to place n of the list; the place stays with its identity (it gets it back when it opens again)",
        schema: schema::<stage::PlaceParams>,
        run: stage::app_place,
        guest: true,
    },
    Def {
        name: "app.monitor",
        class: Class::Reversible,
        summary: "Move an app (default the focused one) to a monitor: name, or left, right, up, down",
        schema: schema::<stage::MonitorParams>,
        run: stage::app_monitor,
        guest: true,
    },
    Def {
        name: "app.notes",
        class: Class::Reversible,
        summary: "Read the notes and the checklist of an app or a directory (default the focused app; for a coding agent the directory it works in)",
        schema: schema::<stage::NotesParams>,
        run: stage::app_notes,
        guest: true,
    },
    Def {
        name: "app.note",
        class: Class::Reversible,
        summary: "Pin a note to an app (default the focused one; a terminal's notes belong to the directory it is in, so every terminal there shows them) or change one (id); the app list shows it",
        schema: schema::<stage::NoteParams>,
        run: stage::app_note,
        guest: true,
    },
    Def {
        name: "app.unnote",
        class: Class::Reversible,
        summary: "Remove a note from an app by its id (app:list)",
        schema: schema::<stage::UnnoteParams>,
        run: stage::app_unnote,
        guest: true,
    },
    Def {
        name: "app.checklist",
        class: Class::Reversible,
        summary: "Pin a short checklist to an app (e.g. the project's open backlog items, up to 12 lines); no items removes it",
        schema: schema::<stage::ChecklistParams>,
        run: stage::app_checklist,
        guest: true,
    },
    Def {
        name: "app.run",
        class: Class::Acts,
        summary: "Run a command (nothing to undo): focus = launch-or-focus by window class regex (restores a minimized match), here = start in the focused terminal's directory; returns at once (to wait for a command to end and get its exit code and output, agents use app:exec with wait_exit)",
        schema: schema::<RunParams>,
        run: app_run,
        guest: true,
    },
    Def {
        name: "app.launch",
        class: Class::Acts,
        summary: "Launch an application by desktop id (nothing to undo)",
        schema: schema::<LaunchParams>,
        run: app_launch,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LaunchParams {
    /// Desktop file id, e.g. `firefox.desktop`.
    id: String,
    /// Desktop action id (e.g. `new-private-window`).
    action: Option<String>,
    /// Agents (MCP): wait up to 10 s for the app's new window and return its address
    /// (default true).
    wait_window: Option<bool>,
    /// Focus (or restore) the app's most recent window instead of starting it again, if it
    /// has one (default false; the search sets it).
    focus: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RunParams {
    /// Shell command line.
    command: String,
    /// Regex on window classes: focus the most recent match instead of starting.
    focus: Option<String>,
    /// Start in the focused terminal's directory (else the home directory).
    #[serde(default)]
    here: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct AppsDefaultParams {
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    set: Option<std::collections::BTreeMap<String, Option<String>>>,
}

pub(super) fn apps_default(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: AppsDefaultParams = params(p)?;
    let bad = |m: String| Error::new(code::INVALID_PARAMS, m);
    let (set, key, what) = match (p.category, p.app, p.set) {
        (Some(c), Some(a), None) => {
            let cat = crate::setup_apps::cat(&c).ok_or_else(|| bad(format!("unknown category {c:?}")))?;
            let a = if a.ends_with(".desktop") { a } else { format!("{a}.desktop") };
            (cat.mimes.iter().map(|m| (m.to_string(), Some(a.clone()))).collect(), format!("app.default:{c}"), format!("{} → {a}", cat.label))
        }
        (None, None, Some(s)) if !s.is_empty() => {
            let what = format!("{} type{}", s.len(), if s.len() == 1 { "" } else { "s" });
            (s, "app.default:set".to_string(), what)
        }
        _ => return Err(bad("give category and app, or set".into())),
    };
    if dry {
        return Ok(Outcome { effect: format!("would set {what}"), inverse: None, key: None, state: Json::Null });
    }
    let old = crate::setup_apps::write(&set).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    // A browser chosen: links follow it (through luneo only while it is Chrome).
    crate::browser::links::sync(app);
    let inverse = Call { name: "app.default".into(), params: json!({ "set": old }) };
    Ok(Outcome { effect: format!("default app: {what}"), inverse: Some(inverse), key: Some(key), state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BrowserOpenParams {
    /// http:// or https:// address.
    url: String,
}

pub(super) fn browser_open(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BrowserOpenParams = params(p)?;
    if !(p.url.starts_with("http://") || p.url.starts_with("https://")) {
        return Err(Error::new(code::INVALID_PARAMS, "url must start with http:// or https://"));
    }
    if dry {
        return Ok(Outcome { effect: format!("would open {}", p.url), inverse: None, key: None, state: Json::Null });
    }
    let via = if crate::browser::connected(app) { "extension" } else { "browser" };
    crate::browser::open(app, &p.url).map_err(|e| Error::new(code::UNAVAILABLE, e))?;
    Ok(Outcome { effect: format!("open {}", p.url), inverse: None, key: None, state: json!({ "via": via }) })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct FileOpenParams {
    /// Absolute path.
    path: String,
    /// Open the folder it is in instead.
    #[serde(default)]
    folder: bool,
}

pub(super) fn file_open(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: FileOpenParams = params(p)?;
    let effect = if dry { format!("would open {}", p.path) } else { crate::files::open(app, &p.path, p.folder).map_err(|e| Error::new(code::UNAVAILABLE, e))? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn app_run(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: RunParams = params(p)?;
    if p.command.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "command is empty"));
    }
    let done = crate::launch::run(app, &p.command, p.focus.as_deref(), p.here, dry).map_err(failed)?;
    let effect = match done {
        crate::launch::Done::Focused(w) => format!("focus {w}"),
        crate::launch::Done::Restored(w) => format!("restore {w}"),
        crate::launch::Done::Started(Some(d)) => format!("start {} in {}", p.command, d.display()),
        crate::launch::Done::Started(None) => format!("start {}", p.command),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn app_launch(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: LaunchParams = params(p)?;
    app.ui.pal_apps_refresh();
    let entry = app.ui.pal_app(&p.id).ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("unknown app {:?}", p.id)))?;
    let name = entry.name.clone();
    let exec = entry.exec.clone();
    let wm_class = entry.wm_class.clone();
    let terminal = entry.terminal;
    let mut pid: Option<u32> = None;
    if let Some(a) = &p.action
        && !entry.actions.iter().any(|(id, _)| id == a)
    {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} has no action {a:?}", p.id)));
    }
    // Launch-or-focus, except for terminals (a new one is what you want) and when the app's
    // window is the focused one already (Enter would do nothing).
    if p.focus.unwrap_or(false) && p.action.is_none() && !terminal {
        let id = p.id.clone();
        let mine = |app: &App, class: &str| app.ui.search.apps.for_class(class).is_some_and(|a| a.id == id);
        if let Some(done) = crate::launch::focus_existing(app, mine, true, dry).map_err(failed)? {
            let effect = match done {
                crate::launch::Done::Restored(w) => format!("restore {w}"),
                crate::launch::Done::Focused(w) => format!("focus {w}"),
                crate::launch::Done::Started(_) => format!("launch {name}"),
            };
            return Ok(Outcome { effect, inverse: None, key: None, state: json!({ "focused": true, "id": p.id }) });
        }
    }
    // Chrome's own window comes with its tab strip, half a second before the extension takes the tab out.
    if crate::browser::launch::handles(&exec, p.action.as_deref()) && (dry || crate::browser::launch::blank(app)) {
        let state = json!({ "pid": null, "wm_class": wm_class, "id": p.id, "wait_window": p.wait_window.unwrap_or(true) });
        return Ok(Outcome { effect: format!("launch {name}"), inverse: None, key: None, state });
    }
    if !dry {
        if spawn::uwsm() {
            let id = match &p.action {
                Some(a) => format!("{}:{a}", p.id),
                None => p.id.clone(),
            };
            pid = Some(spawn::spawn_launch(app, &spawn::session_argv(&[id]), None).map_err(failed)?);
        } else {
            ui::exec_app(app, &crate::apps::exec_line(&exec), Some(p.id.trim_end_matches(".desktop"))).map_err(failed)?;
        }
    }
    let what = p.action.as_ref().map_or(name.clone(), |a| format!("{name} ({a})"));
    let state = json!({ "pid": pid, "wm_class": wm_class, "id": p.id, "wait_window": p.wait_window.unwrap_or(true) });
    Ok(Outcome { effect: format!("launch {what}"), inverse: None, key: None, state })
}
