//! "While you were away" (B-060): after a lock or the screens going off, the notifications that
//! came meanwhile become one digest row on top of the feed: counts by triage at once, then a
//! two-sentence summary from the AI provider when one is configured. "Summarize" in the panel
//! asks for the same over every notification in the feed.

use serde_json::{Value as Json, json};

use super::triage::{self, Triage};
use crate::app::App;
use crate::items::{Item, Kind, Urgency, unix_now};

pub const ID: &str = "digest";
const SOURCE: &str = "digest";

#[derive(Default)]
pub struct State {
    /// Unix time the user left (lock, screens off, screensaver).
    away_since: Option<u64>,
    /// Generation of the summary request in flight (older answers are dropped).
    asking: u64,
    /// Last error of the AI summary (introspect).
    pub error: Option<String>,
}

/// The user left: remember since when.
pub fn away(app: &mut App) {
    let d = &mut app.ui.digest;
    if d.away_since.is_none() {
        d.away_since = Some(unix_now());
    }
}

/// The user is back (unlocked, input after the screens were off): a digest when enough came.
pub fn back(app: &mut App) {
    let Some(since) = app.ui.digest.away_since.take() else { return };
    if crate::lock::is_locked(app) {
        app.ui.digest.away_since = Some(since);
        return;
    }
    let min = app.core.config.notify.digest_after;
    if min == 0 {
        return;
    }
    let ids: Vec<String> =
        app.core.items.all().iter().filter(|i| i.notif.is_some() && i.created >= since && !i.read).map(|i| i.id.clone()).collect();
    if ids.len() < min as usize {
        return;
    }
    make(app, "While you were away", ids, true);
}

/// "Summarize" in the panel: every notification in the feed.
pub fn summarize(app: &mut App) -> Result<(), String> {
    let ids: Vec<String> = app.core.items.all().iter().filter(|i| i.notif.is_some()).map(|i| i.id.clone()).collect();
    if ids.is_empty() {
        return Err("no notifications to summarize".into());
    }
    make(app, "Summary", ids, false);
    Ok(())
}

/// Counts by class with the first apps: "2 need you (Signal, CI) · 3 later · 9 quiet".
pub fn counts(items: &[&Item]) -> String {
    let mut out = Vec::new();
    for class in [Triage::Need, Triage::Later, Triage::Quiet] {
        let of: Vec<&&Item> = items.iter().filter(|i| triage::of(i) == class).collect();
        if of.is_empty() {
            continue;
        }
        let mut apps: Vec<String> = Vec::new();
        for i in &of {
            let a = i.notif.as_ref().map_or(i.source.clone(), |n| n.app.clone());
            if !a.is_empty() && !apps.contains(&a) {
                apps.push(a);
            }
        }
        let names = if class == Triage::Quiet || apps.is_empty() {
            String::new()
        } else {
            let more = if apps.len() > 3 { ", …" } else { "" };
            format!(" ({}{more})", apps.iter().take(3).cloned().collect::<Vec<_>>().join(", "))
        };
        let label = if class == Triage::Need { "need you" } else { class.label() };
        out.push(format!("{} {label}{names}", of.len()));
    }
    out.join(" · ")
}

fn make(app: &mut App, title: &str, ids: Vec<String>, toast: bool) {
    let items: Vec<&Item> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
    let body = counts(&items);
    let prompt = prompt(&items);
    let item = Item {
        id: ID.into(),
        kind: Kind::Notice,
        source: SOURCE.into(),
        title: title.into(),
        body,
        urgency: Urgency::Normal,
        target: None,
        action: None,
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    app.core.items.add(item);
    app.items_changed(if toast { Some(ID) } else { None });
    if app.core.config.ai.active().is_none() {
        return;
    }
    app.ui.digest.asking += 1;
    let seq = app.ui.digest.asking;
    let system = "You summarise desktop notifications for the user. Reply with one or two short sentences, most \
                  important first: what needs the user's action, then what happened. Use the language most of \
                  the notifications are written in. No preamble, no Markdown, no lists."
        .to_string();
    let r = crate::ai::oneshot::ask(app, "digest", system, prompt, move |app, r| {
        if app.ui.digest.asking != seq {
            return;
        }
        match r {
            Ok(text) => {
                app.ui.digest.error = None;
                let text = crate::ai::oneshot::plain(&text);
                let Some(it) = app.core.items.get(ID).cloned() else { return };
                if text.is_empty() {
                    return;
                }
                let body = format!("{text}\n{}", it.body.lines().last().unwrap_or(""));
                app.core.items.update_body(ID, body);
                app.items_changed(None);
            }
            Err(e) => {
                eprintln!("luneod: digest: {e}");
                app.ui.digest.error = Some(e);
            }
        }
    });
    if let Err(e) = r {
        app.ui.digest.error = Some(e);
    }
}

/// One line per notification, newest first, capped.
fn prompt(items: &[&Item]) -> String {
    let mut v: Vec<&&Item> = items.iter().collect();
    v.sort_by_key(|i| std::cmp::Reverse(i.created));
    let mut out = String::from("Notifications:\n");
    for i in v.iter().take(40) {
        let app = i.notif.as_ref().map_or(i.source.as_str(), |n| n.app.as_str());
        let body: String = i.body.chars().take(240).collect::<String>().replace('\n', " ");
        out.push_str(&format!("- [{}] {app}: {} — {body}\n", triage::of(i).label(), i.title));
    }
    if v.len() > 40 {
        out.push_str(&format!("(and {} older ones)\n", v.len() - 40));
    }
    out
}

pub fn state(app: &App) -> Json {
    let d = &app.ui.digest;
    json!({ "away_since": d.away_since, "asking": d.asking, "error": d.error })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_line() {
        let mk = |app: &str, title: &str, cat: Option<&str>| {
            let class = triage::classify(app, title, cat, crate::notify::Level::Normal, false);
            Item {
                id: title.into(),
                kind: Kind::Notice,
                source: app.into(),
                title: title.into(),
                body: String::new(),
                urgency: Urgency::Normal,
                target: None,
                action: None,
                dismissable: true,
                created: 0,
                read: false,
                opened: false,
                added: None,
                notif: Some(Box::new(crate::notify::Notif::test(app, class))),
            }
        };
        let a = mk("Signal", "Anna", Some("im.received"));
        let b = mk("Spotify", "Song", None);
        let c = mk("Build", "done", None);
        let d = mk("Spotify", "Song 2", None);
        assert_eq!(counts(&[&a, &b, &c, &d]), "1 need you (Signal) · 1 later (Build) · 2 quiet");
    }
}
