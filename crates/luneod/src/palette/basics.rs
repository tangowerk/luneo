//! Small parts of the panel: pasted text, the way to the AI's window, the wheel, wrapped text.

use super::*;

pub fn key_stored(app: &mut App, provider: &str, result: Result<(), String>) {
    match result {
        Ok(()) => set_note(app, format!("API key for {provider} stored in the keyring"), false),
        Err(e) => set_note(app, e, true),
    }
    if is_open(app) {
        draw(app);
    }
}

/// Ctrl+V text arrived: into the API key field (trimmed) or the query (first line).
pub(super) fn pasted(app: &mut App, t: String) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if matches!(p.secret, Some(Secret::Wifi(_))) {
        // A password may have meaningful spaces inside; only the line break goes.
        p.query.push_str(t.trim_end_matches(['\r', '\n']));
    } else if p.secret.is_some() {
        p.query.push_str(t.trim());
    }
    if p.secret.is_some() {
        p.cursor = p.query.len();
    } else {
        let line = t.lines().next().unwrap_or("").to_string();
        insert(app, &line);
    }
    draw(app);
}

/// Tab goes to the AI's window with what is typed; → at the end of the field shows the hit's actions. True: handled.
pub(super) fn field_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(p) = app.ui.pal.open.as_ref() else { return false };
    if p.mode != Mode::All || p.sub.is_some() || p.secret.is_some() || p.area != Area::Main {
        return false;
    }
    match k.sym {
        Keysym::Tab | Keysym::ISO_Left_Tab if !k.ctrl && !k.alt && crate::optional::part("ai") => {
            to_ai(app);
            true
        }
        Keysym::Right if !k.ctrl && p.cursor >= p.query.len() && !p.results.is_empty() => {
            let Some(e) = p.results.get(p.sel).cloned() else { return false };
            let items = sub_actions(&e, app);
            if items.is_empty() {
                return false;
            }
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.sub = Some(Sub { title: e.title.clone(), items, sel: 0, scroll: 0 });
                p.confirm = None;
                p.note = None;
            }
            true
        }
        _ => false,
    }
}

/// The AI's window, with what is typed here.
pub fn to_ai(app: &mut App) {
    let q = app.ui.pal.open.as_ref().map(|p| p.query.trim_start().trim_start_matches('<').to_string()).unwrap_or_default();
    crate::ai::window::open_with(app, &q);
}

/// A click on the search field: the keyboard goes there.
pub fn focus_field(app: &mut App) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    if p.area != Area::Main {
        p.area = Area::Main;
        search(app);
        crate::card::refresh(app);
    }
}

/// Mouse wheel: scrolls the list by rows.
pub fn scroll(app: &mut App, dy: f32) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    p.wheel += dy;
    let steps = (p.wheel / ROW_H).trunc() as i32;
    if steps == 0 {
        return;
    }
    p.wheel -= steps as f32 * ROW_H;
    move_sel(app, (steps.signum() * steps.abs().min(3)) as i64);
    draw(app);
}

/// Repaints the card after a change of the palette state. Returns whether it drew.
pub fn draw(app: &mut App) -> bool {
    is_open(app) && crate::card::refresh(app)
}

/// A sub list (a row's choices) is open.
pub fn in_sub(p: &Palette) -> bool {
    p.sub.is_some()
}

/// The main area shows the dashboard (empty query in the full search).
pub fn dashboard(p: &Palette) -> bool {
    p.mode == Mode::All && p.query.is_empty() && p.sub.is_none() && p.secret.is_none()
}

/// Splits `text` into lines that fit `w` (words; long words are cut).
pub(crate) fn wrap(c: &mut Canvas, text: &str, f: Font, w: f32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if c.measure(&cand, f) <= w || line.is_empty() && c.measure(word, f) <= w {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            if c.measure(word, f) <= w {
                line = word.to_string();
            } else {
                out.push(fit(c, word, f, w));
            }
        }
        out.push(line);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}
