//! Setup → Privacy (B-201): one button deletes the personal history luneo keeps or reaches, so a
//! screen shared or recorded afterwards shows none of it: Chrome's browsing history (through
//! luneo's extension; bookmarks stay), what the search learned from use (frecency), the clipboard
//! history, notifications, the palette's AI conversation and the ended agent sessions the Agents
//! app lists. Settings, bookmarks, files and the agents' own transcripts stay.

use crate::app::App;

/// What one deletion did, a line per kind (shown on the page and in the journal's log).
pub fn clear(app: &mut App) -> Vec<String> {
    let mut done = Vec::new();
    done.push(if crate::browser::clear_history(app) {
        "Chrome's browsing history".to_string()
    } else {
        "Chrome's history: the extension isn't connected (open Chrome and try again)".to_string()
    });
    let uses = match app.ui.pal.frecency.as_mut() {
        Some(f) => f.clear(),
        None => crate::frecency::Frecency::open(crate::frecency::default_path()).clear(),
    };
    done.push(format!("search history ({uses} entries)"));
    let clips = app.clip.clear();
    done.push(format!("clipboard history ({clips} entries)"));
    crate::notify::note_clear_all(app);
    let notes = app.core.items.clear();
    if notes > 0 {
        crate::ui::items_changed(app, None);
    }
    done.push(format!("notifications ({notes})"));
    let ai = app.core.ai.session.is_some();
    crate::ai::end(app);
    done.push(if ai { "the AI conversation".into() } else { "AI conversation (none open)".into() });
    let ended = app.core.agents.ended.len();
    app.core.agents.ended.clear();
    app.core.agents.sent.clear();
    done.push(format!("ended agent sessions ({ended})"));
    eprintln!("luneod: privacy: deleted {}", done.join(", "));
    done
}
