//! The AI view's pickers (B-208 step 3b): History (stored conversations: the first
//! question, when, the model; Enter continues, Del deletes) and Models (every provider's models;
//! Enter makes one the default and the conversation goes on with it).

use super::{Entry, Kind, Run};
use crate::app::App;

/// "now", "5 min", "3 h", "2 d", else the date.
pub(super) fn when(unix: u64) -> String {
    let s = crate::items::unix_now().saturating_sub(unix);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        86_400..604_800 => format!("{} d", s / 86_400),
        _ => {
            let d = crate::ai::chatlog::stamp(unix);
            format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8])
        }
    }
}

pub(super) fn history_entries(app: &App) -> Vec<Entry> {
    let current = app.core.ai.session.as_ref().and_then(|s| s.chat.clone()).or_else(crate::ai::chatlog::current);
    crate::ai::chatlog::list()
        .into_iter()
        .filter(|c| !c.turns.is_empty())
        .enumerate()
        .map(|(i, c)| {
            let first = c.turns[0].ask.split_whitespace().collect::<Vec<_>>().join(" ");
            let title: String = first.chars().take(120).collect();
            let n = c.turns.len();
            let mark = if current.as_deref() == Some(c.id.as_str()) { " · current" } else { "" };
            let detail = format!("{} · {} · {n} question{}{mark}", when(c.updated), c.model, if n == 1 { "" } else { "s" });
            let hay: String = c.turns.iter().map(|t| t.ask.as_str()).collect::<Vec<_>>().join(" ");
            let mut e = Entry::new(Kind::Ai, format!("chat:{}", c.id), title, detail, Run::Chat(c.id.clone())).hay(hay);
            e.order = i as i64;
            e
        })
        .collect()
}

pub(super) fn model_entries(app: &mut App) -> Vec<Entry> {
    let ai = &app.core.config.ai;
    let active = ai.active().map(|(n, p)| (n.to_string(), p.model.clone()));
    let providers: Vec<(String, String)> = ai.providers.iter().map(|(n, p)| (n.clone(), p.model.clone())).collect();
    let mut out = Vec::new();
    let mut fetch = Vec::new();
    for (name, configured) in providers {
        let mut models = match crate::setup_ai::known_models(app, &name) {
            Some(Ok(l)) => l,
            Some(Err(_)) => Vec::new(),
            None => {
                fetch.push(name.clone());
                Vec::new()
            }
        };
        if !configured.is_empty() && !models.contains(&configured) {
            models.insert(0, configured.clone());
        }
        // The provider's chosen model first.
        models.sort_by_key(|m| *m != configured);
        for m in models {
            let on = active.as_ref().is_some_and(|(n, am)| *n == name && *am == m);
            let detail = if on { "in use".to_string() } else if m == configured { "this provider's model".into() } else { String::new() };
            let mut e = Entry::new(Kind::Ai, format!("model:{name}:{m}"), format!("{name} · {m}"), detail, Run::Model(name.clone(), m.clone()))
                .hay(format!("{name} {m}"));
            e.order = out.len() as i64;
            e.group = name.clone();
            out.push(e);
        }
    }
    // One fetch at a time (Setup's): the next starts when it arrives.
    if let Some(n) = fetch.first() {
        crate::setup_ai::fetch_models_for(app, n);
    }
    out
}
