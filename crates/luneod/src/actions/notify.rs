//! Notifications: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "notify.list",
        class: Class::ReadOnly,
        summary: "List desktop notifications in the panel (newest first) with app, text, actions and progress",
        schema: schema::<NotifyListParams>,
        run: notify_list,
        guest: true,
    },
    Def {
        name: "notify.dismiss",
        class: Class::ReadOnly,
        summary: "Dismiss notifications: by id, all of an app, or all",
        schema: schema::<NotifyDismissParams>,
        run: notify_dismiss,
        guest: true,
    },
    Def {
        name: "notify.invoke",
        class: Class::Irreversible,
        summary: "Run an action of a notification in its app (default = clicking it)",
        schema: schema::<NotifyInvokeParams>,
        run: notify_invoke,
        guest: true,
    },
    Def {
        name: "notify.reply",
        class: Class::Irreversible,
        summary: "Send an inline reply to a notification that offers one (e.g. a chat message)",
        schema: schema::<NotifyReplyParams>,
        run: notify_reply,
        guest: true,
    },
    Def {
        name: "notify.dnd",
        class: Class::Reversible,
        summary: "Do not disturb on/off (absent: toggle): no toasts or sounds except critical",
        schema: schema::<NotifyDndParams>,
        run: notify_dnd,
        guest: true,
    },
    Def {
        name: "notify.summarize",
        class: Class::ReadOnly,
        summary: "Sum up the panel's notifications in one row on top (counts by importance, then a short AI summary)",
        schema: schema::<Empty>,
        run: notify_summarize,
        guest: true,
    },
    Def {
        name: "notify.mute",
        class: Class::Reversible,
        summary: "Mute (panel only, no toast or sound) or unmute an app's notifications via a rule",
        schema: schema::<NotifyMuteParams>,
        run: notify_mute,
        guest: true,
    },
    Def {
        name: "notify.send",
        class: Class::ReadOnly,
        summary: "Show a desktop notification (toast + panel) from luneo or an agent",
        schema: schema::<NotifySendParams>,
        run: notify_send,
        guest: true,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifyListParams {
    /// Only this app (glob, case-insensitive).
    app: Option<String>,
    /// At most this many (default 20).
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifyDismissParams {
    /// Notification id (`n12` or 12).
    id: Option<String>,
    /// All notifications of this app (glob).
    app: Option<String>,
    /// All notifications.
    #[serde(default)]
    all: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifyInvokeParams {
    /// Notification id (`n12` or 12).
    id: String,
    /// Action key (see notify.list); default `default` (the click).
    action: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifyReplyParams {
    /// Notification id (`n12` or 12).
    id: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifyMuteParams {
    /// App name as notifications report it (glob allowed).
    app: String,
    /// false: unmute (default true).
    mute: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NotifySendParams {
    summary: String,
    #[serde(default)]
    body: String,
    /// Sender name shown (default "luneo").
    app: Option<String>,
    /// low, normal (default) or critical.
    urgency: Option<String>,
    /// Remove after this many ms (default: stays until dismissed).
    timeout_ms: Option<u32>,
    /// The monitor for its toast (default: the one the user works on).
    output: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Notifications

pub(super) fn notif_id(app: &App, id: &str) -> Result<String, Error> {
    let id = id.trim();
    let id = if id.starts_with('n') { id.to_string() } else { format!("n{id}") };
    app.core
        .items
        .get(&id)
        .filter(|i| i.notif.is_some())
        .map(|i| i.id.clone())
        .ok_or_else(|| Error::new(code::INVALID_PARAMS, format!("no notification {id}")))
}

pub(super) fn notify_on(app: &App) -> Result<(), Error> {
    app.core.notify.as_ref().map(|_| ()).ok_or_else(|| Error::new(code::UNAVAILABLE, "notification server is off"))
}

pub(super) fn notify_list(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let p: NotifyListParams = params(p)?;
    let list: Vec<Json> = app
        .core
        .items
        .sorted()
        .into_iter()
        .filter_map(|i| i.notif.as_ref().map(|n| (i, n)))
        .filter(|(_, n)| p.app.as_deref().is_none_or(|g| crate::notify::glob(g, &n.app)))
        .take(p.limit.unwrap_or(20))
        .map(|(i, n)| {
            json!({
                "id": i.id, "app": n.app, "summary": i.title, "body": i.body, "urgency": n.level,
                "age": items::age(i.created), "read": i.read, "actions": n.actions,
                "default_action": n.default_action, "value": n.value, "reply": n.reply.is_some(),
            })
        })
        .collect();
    Ok(Outcome { effect: format!("{} notification(s)", list.len()), inverse: None, key: None, state: json!(list) })
}

pub(super) fn notify_dismiss(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDismissParams = params(p)?;
    let ids: Vec<String> = match (&p.id, &p.app, p.all) {
        (Some(id), None, false) => vec![notif_id(app, id)?],
        (None, Some(g), false) => app
            .core
            .items
            .all()
            .iter()
            .filter(|i| i.notif.as_ref().is_some_and(|n| crate::notify::glob(g, &n.app)))
            .map(|i| i.id.clone())
            .collect(),
        (None, None, true) => app.core.items.all().iter().filter(|i| i.notif.is_some()).map(|i| i.id.clone()).collect(),
        _ => return Err(Error::new(code::INVALID_PARAMS, "give exactly one of id, app, all")),
    };
    if !dry && !ids.is_empty() {
        for id in &ids {
            app.core.items.remove(id);
        }
        status::items_changed(app);
    }
    let n = ids.len();
    Ok(Outcome { effect: format!("{n} notification(s) dismissed"), inverse: None, key: None, state: json!({ "removed": n }) })
}

pub(super) fn notify_invoke(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyInvokeParams = params(p)?;
    let id = notif_id(app, &p.id)?;
    let key = p.action.unwrap_or_else(|| "default".into());
    let it = app.core.items.get(&id).expect("checked");
    let n = it.notif.as_ref().expect("checked");
    let label = match key.as_str() {
        "default" => "open".to_string(),
        k => n.actions.iter().find(|a| a.key == k).map(|a| a.label.clone()).ok_or_else(|| {
            Error::new(code::INVALID_PARAMS, format!("{id} has no action {k:?} (actions: {:?})", n.actions.iter().map(|a| &a.key).collect::<Vec<_>>()))
        })?,
    };
    let effect = format!("{label:?} on {} notification {:?}", n.app, it.title);
    if !dry {
        crate::notify::invoke(app, &id, &key).map_err(failed)?;
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id, "action": key }) })
}

pub(super) fn notify_reply(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyReplyParams = params(p)?;
    let id = notif_id(app, &p.id)?;
    let it = app.core.items.get(&id).expect("checked");
    let n = it.notif.as_ref().expect("checked");
    if n.reply.is_none() {
        return Err(Error::new(code::INVALID_PARAMS, format!("{id} takes no reply")));
    }
    if p.text.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "text must not be empty"));
    }
    let effect = format!("reply {:?} to {} notification {:?}", p.text, n.app, it.title);
    if !dry {
        crate::notify::reply(app, &id, &p.text).map_err(failed)?;
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": id }) })
}

pub(super) fn notify_summarize(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    if !dry {
        crate::notify::digest::summarize(app).map_err(failed)?;
    }
    let ai = app.core.config.ai.active().is_some();
    let effect = if ai { "summary row added; the AI summary follows in a few seconds" } else { "summary row added (no AI provider: counts only)" };
    Ok(Outcome { effect: effect.into(), inverse: None, key: None, state: json!({ "id": crate::notify::digest::ID }) })
}

pub(super) fn notify_dnd(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let on = p.on.unwrap_or(!app.core.config.notify.dnd);
    let mut o = config_change(app, "notify.dnd", Some(&json!(on)), None, dry)?;
    o.effect = format!("do not disturb {}", if on { "on" } else { "off" });
    Ok(o)
}

pub(super) fn notify_mute(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyMuteParams = params(p)?;
    if p.app.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "app must not be empty"));
    }
    let mute = p.mute.unwrap_or(true);
    let path = app.core.config_path.clone().unwrap_or_else(config::path);
    let text = config::read(&path).map_err(failed)?;
    let new_text = config::set_mute_rule(&text, &p.app, mute).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let cfg = config::Config::parse(&new_text).map_err(|e| Error::new(code::INVALID_PARAMS, e))?;
    let changed = new_text != text;
    if !dry && changed {
        config::write(&path, &new_text).map_err(failed)?;
        daemon::apply_config(app, cfg, new_text);
    }
    Ok(Outcome {
        effect: format!("{} {}{}", if mute { "mute" } else { "unmute" }, p.app, if changed { "" } else { " (already)" }),
        inverse: changed.then(|| call("notify.mute", json!({ "app": p.app, "mute": !mute }))),
        key: Some(format!("notify.mute:{}", p.app)),
        state: json!({ "app": p.app, "mute": mute }),
    })
}

pub(super) fn notify_send(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifySendParams = params(p)?;
    notify_on(app)?;
    toast_output(app, p.output.as_deref(), dry)?;
    if p.summary.trim().is_empty() {
        return Err(Error::new(code::INVALID_PARAMS, "summary must not be empty"));
    }
    let level = match p.urgency.as_deref() {
        None | Some("normal") => crate::notify::Level::Normal,
        Some("low") => crate::notify::Level::Low,
        Some("critical") => crate::notify::Level::Critical,
        Some(u) => return Err(Error::new(code::INVALID_PARAMS, format!("urgency {u:?}: expected low, normal or critical"))),
    };
    let mut effect = format!("notification {:?}", p.summary);
    let app_name = p.app.clone().unwrap_or_else(|| "luneo".into());
    let summary = p.summary.clone();
    let nid = if dry {
        0
    } else {
        let req = crate::notify::Request {
            app: app_name.clone(),
            summary: p.summary,
            body: crate::notify::markup::escape(&p.body),
            level,
            timeout: p.timeout_ms.map_or(-1, |t| t.min(i32::MAX as u32) as i32),
            ..Default::default()
        };
        crate::notify::notify(app, req)
    };
    if !dry {
        effect += &match crate::ui::toast_on(app, &crate::notify::item_id(nid)) {
            Some(o) if o.is_empty() => ", shown as a toast".to_string(),
            Some(o) => format!(", shown as a toast on {o}"),
            None => format!(", no toast: {}", crate::notify::quiet_reason(app, &app_name, &summary, level)),
        };
    }
    Ok(Outcome { effect, inverse: None, key: None, state: json!({ "id": crate::notify::item_id(nid) }) })
}
