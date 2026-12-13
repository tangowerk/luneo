//! Notes written in place on the island canvas (B-131): a click on a note or on "+ note" in an
//! island's column opens a small editor right over it (a layer surface with the keyboard).
//! Enter keeps the note, Escape drops the change, an emptied note is removed; a click elsewhere
//! (the keyboard leaves) keeps it too. Every change goes through the `island.note` /
//! `island.unnote` actions, so `luneo undo` takes it back.

use luneo_proto::Call;
use luneo_render::Rgba;
use serde_json::json;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};

/// The longest note (as `island.note`).
const MAX: usize = 400;
/// Lines of text the editor shows (the newest when there are more).
const LINES: usize = 6;

#[derive(Clone, Debug)]
pub struct Edit {
    out: String,
    key: String,
    /// The note being changed; None writes a new one.
    id: Option<u64>,
    text: String,
    old: String,
    /// Top-left on the output (logical) and width.
    at: (f32, f32),
    w: f32,
}

fn role(e: &Edit) -> Role {
    Role::NoteEdit(e.out.clone())
}

/// Opens the editor over `rect` (canvas coordinates of `out`) for note `id` of island `key`, or
/// for a new note.
pub fn open(app: &mut App, out: &str, key: &str, id: Option<u64>, rect: [f32; 4]) {
    if app.ui.canvas.edit.is_some() {
        finish(app, true);
    }
    let text = id
        .and_then(|id| crate::islecanvas::notes_of(app, key).notes.into_iter().find(|n| n.id == id))
        .map(|n| n.text)
        .unwrap_or_default();
    let w = if id.is_some() { rect[2] } else { crate::islecanvas::INFO.min(rect[2].max(340.0)) };
    let e = Edit { out: out.to_string(), key: key.to_string(), id, old: text.clone(), text, at: (rect[0], rect[1]), w };
    app.place(
        role(&e),
        Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::LEFT,
            size: (e.w.round() as u32, height() as u32),
            margin: [e.at.1.round() as i32, 0, 0, e.at.0.round() as i32],
            keyboard: KeyboardInteractivity::OnDemand,
            input: true,
            namespace: "luneo-note",
            output: Some(e.out.clone()),
            tiny: false,
        },
    );
    app.ui.canvas.edit = Some(e);
}

fn height() -> f32 {
    40.0 + LINES as f32 * 28.0 + 40.0
}

pub fn configured(app: &mut App) {
    draw(app);
}

fn draw(app: &mut App) {
    let Some(e) = app.ui.canvas.edit.clone() else { return };
    let t = app.theme;
    app.present(&role(&e), |_, c, w, h| {
        let ink = Rgba(43, 36, 16, 255);
        c.rrect(0.0, 0.0, w, h, 6.0, crate::islecanvas::NOTE_YELLOW);
        c.border(0.5, 0.5, w - 1.0, h - 1.0, 6.0, 2.0, t.accent);
        let f = crate::islecanvas::font(&t, 20.0, false);
        let mut lines = if e.text.is_empty() { vec![String::new()] } else { crate::chats::wrap_text(c, &e.text, f, w - 44.0) };
        // A trailing space wraps away: keep the caret after it.
        if e.text.ends_with(' ') && let Some(l) = lines.last_mut() {
            l.push(' ');
        }
        let skip = lines.len().saturating_sub(LINES);
        let mut caret = (22.0, 32.0);
        for (k, l) in lines.iter().skip(skip).enumerate() {
            let y = 32.0 + k as f32 * 28.0;
            let lw = c.text(22.0, y, l, f, ink);
            caret = (22.0 + lw + 1.0, y);
        }
        if e.text.is_empty() {
            c.text(22.0, 32.0, "Write a note…", f, Rgba(43, 36, 16, 110));
            caret = (22.0, 32.0);
        }
        c.rect(caret.0, caret.1 - 12.0, 2.0, 24.0, ink);
        let hint = if e.id.is_some() { "enter keeps · esc drops · empty removes" } else { "enter pins · esc drops" };
        c.text(22.0, h - 20.0, hint, crate::islecanvas::font(&t, 15.0, false), Rgba(43, 36, 16, 160));
        Default::default()
    });
}

/// Keys, clicks inside the editor and the keyboard leaving it. False: not the editor's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if app.ui.canvas.edit.is_none() {
        return false;
    }
    match ev {
        Input::Key(k) if matches!(app.kb_role, Some(Role::NoteEdit(_))) => key(app, k),
        // A click elsewhere: the note is kept.
        Input::KeyboardLeave => finish(app, true),
        Input::Click(Role::NoteEdit(_), ..)
        | Input::RightClick(Role::NoteEdit(_), ..)
        | Input::Enter(Role::NoteEdit(_))
        | Input::Leave(Role::NoteEdit(_))
        | Input::Motion(Role::NoteEdit(_), ..)
        | Input::Release(Role::NoteEdit(_), ..)
        | Input::Scroll(Role::NoteEdit(_), _) => {}
        _ => return false,
    }
    true
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(e) = app.ui.canvas.edit.as_mut() else { return };
    match k.sym {
        Keysym::Escape => return finish(app, false),
        Keysym::Return | Keysym::KP_Enter => return finish(app, true),
        Keysym::BackSpace if k.ctrl => {
            let t = e.text.trim_end_matches(' ');
            let cut = t.rfind(' ').map_or(0, |i| i + 1);
            e.text.truncate(cut);
        }
        Keysym::BackSpace => {
            e.text.pop();
        }
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) => {
                let room = MAX.saturating_sub(e.text.chars().count());
                e.text.extend(s.chars().take(room));
            }
            _ => return,
        },
    }
    draw(app);
}

/// Closes the editor; `keep` writes the change (an emptied note is removed).
fn finish(app: &mut App, keep: bool) {
    let Some(e) = app.ui.canvas.edit.take() else { return };
    app.destroy(&role(&e));
    if !keep {
        return;
    }
    let text = e.text.trim();
    let call = match (e.id, text.is_empty()) {
        (None, true) => return,
        (None, false) => Call { name: "island.note".into(), params: json!({ "text": text, "island": e.key }) },
        (Some(id), true) => Call { name: "island.unnote".into(), params: json!({ "id": id, "island": e.key }) },
        (Some(_), false) if text == e.old.trim() => return,
        (Some(id), false) => Call { name: "island.note".into(), params: json!({ "text": text, "island": e.key, "id": id }) },
    };
    if let Err(err) = crate::actions::run(app, call, false, false, true) {
        eprintln!("luneod: island note: {}", err.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_fits_six_lines() {
        assert!(height() >= 40.0 + 6.0 * 28.0);
    }
}
