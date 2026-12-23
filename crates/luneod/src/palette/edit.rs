//! The input line: caret, words, selection, dictation into it, masked input.

use super::*;

/// Replaces the query wholesale (the cursor goes to its end).
pub(super) fn edit(app: &mut App, f: impl FnOnce(&mut String)) {
    edit_at(app, |q, c| {
        f(q);
        *c = q.len();
    });
}

/// Changes query and cursor together; a changed query searches again.
pub(super) fn edit_at(app: &mut App, f: impl FnOnce(&mut String, &mut usize)) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let before = p.query.clone();
    let mut cur = p.cursor.min(p.query.len());
    f(&mut p.query, &mut cur);
    while cur > 0 && !p.query.is_char_boundary(cur.min(p.query.len())) {
        cur -= 1;
    }
    p.cursor = cur.min(p.query.len());
    if p.query != before {
        p.sub = None;
        p.confirm = None;
        p.note = None;
        search(app);
    }
}

/// Inserts dictated text at the cursor of the open panel's input.
pub fn insert_text(app: &mut App, text: &str) {
    insert(app, text);
    draw(app);
}

/// Opens the panel's hidden input for `provider`'s API key (Setup → AI); Enter stores it in the keyring.
pub fn ask_secret_key(app: &mut App, provider: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.sub = None;
        p.secret = Some(Secret::ApiKey(provider.to_string()));
        p.note = Some((format!("Type or paste the API key for {provider}, Enter stores it in the keyring"), false));
    }
    draw(app);
}

/// Opens the panel's input for a model name of `provider`, prefilled with `current`.
pub fn ask_model(app: &mut App, provider: &str, current: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = current.to_string();
        p.cursor = p.query.len();
        p.sub = None;
        p.secret = Some(Secret::Model(provider.to_string()));
        p.note = Some((format!("Type the model name for {provider}, Enter sets it"), false));
    }
    draw(app);
}

/// Opens the panel's input for the address of an AI provider (Setup → AI, `u`).
pub fn ask_address(app: &mut App, provider: &str, current: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query = current.to_string();
        p.cursor = p.query.len();
        p.sub = None;
        p.secret = Some(Secret::Address(provider.to_string()));
        p.note = Some((format!("Type the address of {provider} (http://…/v1), Enter sets it"), false));
    }
    draw(app);
}

/// Opens the panel's input for a line an app's service asks for: `title` says what for, `label` stands before it.
pub fn ask_line(app: &mut App, title: &str, label: &str) {
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.query.clear();
        p.cursor = 0;
        p.sub = None;
        p.secret = Some(Secret::Line(label.to_string()));
        p.note = Some((title.to_string(), false));
    }
    draw(app);
}

/// The line is no longer needed (a pairing cancelled on the device): the input goes.
pub fn line_gone(app: &mut App) {
    if let Some(p) = app.ui.pal.open.as_mut()
        && matches!(p.secret, Some(Secret::Line(_)))
    {
        p.secret = None;
        p.query.clear();
        p.note = None;
    }
    if is_open(app) {
        draw(app);
    }
}

/// Whether the panel asks for a password (dictation stays out of it).
pub fn secret_open(app: &App) -> bool {
    app.ui.pal.open.as_ref().is_some_and(|p| p.secret.is_some())
}

/// Dictated text into the open panel, by where the panel is:
/// - a notification's inline reply is open: appended to the reply;
/// - an empty search field on the panel: an AI request (`< ` in front);
/// - a search (a mode such as Music or Emoji, or a plain search term): at the cursor without
///   the closing full stop Whisper adds;
/// - otherwise (an AI request or an `@session` reply being written): at the cursor as spoken.
pub fn dictate_into(app: &mut App, text: &str) {
    if crate::ui::dictate_reply(app, text) {
        return;
    }
    let Some(p) = app.ui.pal.open.as_ref() else { return };
    if p.secret.is_some() {
        return;
    }
    let q = p.query.trim();
    let ai_start = p.mode == Mode::All && q.is_empty() && p.sub.is_none();
    let search = !ai_start && (p.mode != Mode::All || !(q.starts_with('<') || q.starts_with('@')));
    // A space in front only after a word (not at the start, not after a space).
    let after_word = p.query.get(..p.cursor.min(p.query.len())).unwrap_or("").chars().next_back().is_some_and(|c| !c.is_whitespace());
    let mut t = text.trim_start().to_string();
    if after_word && !ai_start {
        t.insert(0, ' ');
    }
    if search {
        t = dictation_search_term(&t);
    }
    if ai_start {
        t = format!("< {t}");
    }
    insert_text(app, &t);
}

/// Sends what a dictation wrote into the search field, like Enter: an AI request (`< …`).
/// Searches stay (Enter would run their first result). Returns what was sent.
pub fn dictation_send(app: &mut App) -> Option<&'static str> {
    let p = app.ui.pal.open.as_ref()?;
    if p.mode != Mode::All || p.secret.is_some() || p.sub.is_some() {
        return None;
    }
    let q = p.query.trim_start();
    if q.starts_with('<') {
        return match submit_ai(app) {
            Ok(()) => Some("AI request"),
            Err(e) => {
                eprintln!("luneod: dictation: not sent: {e}");
                None
            }
        };
    }
    None
}

/// A dictated search term: without the sentence's closing punctuation.
pub(super) fn dictation_search_term(t: &str) -> String {
    t.trim_end().trim_end_matches(['.', '!', '?', ',', ';', '…']).to_string()
}

/// Removes `n` characters before the cursor (dictation undo).
pub fn delete_before_cursor(app: &mut App, n: usize) {
    edit_at(app, |q, c| {
        let mut i = (*c).min(q.len());
        for _ in 0..n {
            if i == 0 {
                break;
            }
            i = prev_char(q, i);
        }
        q.replace_range(i..(*c).min(q.len()), "");
        *c = i;
    });
    draw(app);
}

/// Inserts `text` at the cursor.
pub(super) fn insert(app: &mut App, text: &str) {
    edit_at(app, |q, c| {
        q.insert_str(*c, text);
        *c += text.len();
    });
}

/// Byte offset of the char boundary before / after `i` in `s`.
pub(super) fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map_or(0, |(j, _)| j)
}

pub(super) fn next_char(s: &str, i: usize) -> usize {
    s[i..].chars().next().map_or(i, |ch| i + ch.len_utf8())
}

/// Start of the word before `i` (whitespace, `.` and `/` separate words).
pub(super) fn word_start(s: &str, i: usize) -> usize {
    let t = s[..i].trim_end_matches(char::is_whitespace).len();
    s[..t].rfind(|c: char| c.is_whitespace() || c == '.' || c == '/').map_or(0, |j| j + 1)
}

/// End of the word after `i`.
pub(super) fn word_end(s: &str, i: usize) -> usize {
    let rest = &s[i..];
    let skip = rest.len() - rest.trim_start_matches(|c: char| c.is_whitespace() || c == '.' || c == '/').len();
    let after = &rest[skip..];
    i + skip + after.find(|c: char| c.is_whitespace() || c == '.' || c == '/').unwrap_or(after.len())
}

#[cfg(test)]
pub(super) fn delete_word(s: &mut String) {
    let t = s.trim_end().len();
    s.truncate(t);
    let cut = s.rfind(|c: char| c.is_whitespace() || c == '.' || c == '/').map_or(0, |i| i + 1);
    s.truncate(cut);
}

/// Ctrl+A selects the whole query; while selected, typing replaces it, Backspace / Delete
/// clear it, Ctrl+C copies it and Ctrl+V replaces it. Other keys drop the selection and go on
/// as usual. True: handled.
pub(super) fn select_all_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    if p.secret.is_some() || p.sub.is_some() {
        p.all = false;
        return false;
    }
    let modifier = matches!(
        k.sym,
        Keysym::Control_L | Keysym::Control_R | Keysym::Shift_L | Keysym::Shift_R | Keysym::Alt_L | Keysym::Alt_R
    );
    if modifier {
        return false;
    }
    if k.ctrl && matches!(k.sym, Keysym::a | Keysym::A) {
        // The AI's bare "<" counts as empty.
        let empty = selected_text(&p.query).trim().is_empty();
        p.all = !empty;
        return true;
    }
    if !p.all {
        return false;
    }
    p.all = false;
    match k.sym {
        Keysym::c | Keysym::C if k.ctrl => {
            let q = selected_text(&p.query).to_string();
            p.all = true;
            match crate::clipboard::copy_text(app, &q) {
                Ok(_) => set_note(app, "input copied".to_string(), false),
                Err(e) => set_note(app, e, true),
            }
            true
        }
        Keysym::BackSpace | Keysym::Delete => {
            edit(app, |q| *q = keep_prefix(q).to_string());
            sync_preview(app);
            true
        }
        Keysym::v | Keysym::V if k.ctrl => {
            edit(app, |q| *q = keep_prefix(q).to_string());
            crate::clipboard::read_text(app, pasted);
            true
        }
        _ => match k.text.as_deref().filter(|t| !k.ctrl && !k.alt && !t.chars().any(char::is_control)) {
            Some(t) => {
                let t = t.to_string();
                edit(app, |q| *q = format!("{}{t}", keep_prefix(q)));
                sync_preview(app);
                true
            }
            None => false,
        },
    }
}

/// The AI prefix stays when a selected query is replaced.
pub(super) fn keep_prefix(q: &str) -> &'static str {
    if q.trim_start().starts_with('<') { "<" } else { "" }
}

/// What Ctrl+A selects: the query without the AI prefix (shown as a label).
pub(super) fn selected_text(q: &str) -> &str {
    q.trim_start().strip_prefix('<').map_or(q, str::trim_start)
}

/// Keys while an API key is typed. True: handled.
pub(super) fn secret_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(secret) = app.ui.pal.open.as_ref().and_then(|p| p.secret.clone()) else { return false };
    let Some(p) = app.ui.pal.open.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => {
            p.secret = None;
            p.query.clear();
            p.note = None;
            if matches!(secret, Secret::Line(_)) {
                crate::stream::answer(app, None);
            }
            search(app);
        }
        Keysym::Return | Keysym::KP_Enter => {
            let key = std::mem::take(&mut p.query);
            p.secret = None;
            p.cursor = 0;
            match secret {
                Secret::ApiKey(provider) => {
                    let key = key.trim().to_string();
                    if key.is_empty() {
                        p.note = None;
                    } else {
                        p.note = Some(("storing the key …".into(), false));
                        if let Err(e) = crate::ai::store_key(app, &provider, key) {
                            set_note(app, e, true);
                        }
                    }
                }
                Secret::Model(provider) => {
                    p.note = None;
                    let m = key.trim().to_string();
                    if !m.is_empty() {
                        crate::setup_ai::typed_model(app, &provider, m);
                    }
                }
                Secret::Address(provider) => {
                    p.note = None;
                    let url = key.trim().trim_end_matches('/').to_string();
                    if !url.is_empty() {
                        crate::setup_ai::typed_address(app, &provider, url);
                    }
                }
                Secret::Line(_) => {
                    p.note = None;
                    crate::stream::answer(app, Some(&key));
                    close(app);
                    return true;
                }
                Secret::Wifi(w) => {
                    p.note = None;
                    // Not an action: the password stays out of the journal and the AI.
                    match crate::network::connect_new(app, &w, Some(key)) {
                        Ok(()) => set_note(app, format!("connecting to {} …", w.ssid), false),
                        // Refused before it was sent (too short …): the prompt stays for another try.
                        Err(e) => {
                            if let Some(p) = app.ui.pal.open.as_mut() {
                                p.secret = Some(Secret::Wifi(w.clone()));
                            }
                            set_note(app, e, true);
                            return true;
                        }
                    }
                }
            }
            search(app);
        }
        Keysym::BackSpace => {
            p.query.pop();
        }
        Keysym::u if k.ctrl => p.query.clear(),
        Keysym::v if k.ctrl => crate::clipboard::read_text(app, pasted),
        _ => {
            if let Some(text) = k.text.as_ref().filter(|s| !k.ctrl && !k.alt && !s.chars().any(char::is_control)) {
                p.query.push_str(text);
            }
        }
    }
    // A secret is only appended to and cut from the end: the cursor stays there.
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.cursor = p.query.len();
    }
    true
}
