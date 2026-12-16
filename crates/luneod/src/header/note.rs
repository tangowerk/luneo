//! Notes written in place (R3, from the island canvas's editor, B-157): "+ Note" or a note in a
//! header's drop-down opens a small editor right there (a layer surface with the keyboard). Notes
//! belong to the window's folder (`workspace.note` with the folder as key). Enter starts a new
//! line, Ctrl+Enter keeps the note, Escape drops the change, an emptied note is removed; a click
//! elsewhere (the keyboard leaves) keeps it too. The text is a small field (crate::textedit): the
//! cursor moves with the arrows, Home/End, Ctrl+arrows (words) and a click; Shift extends a
//! selection, Ctrl+A/C/X/V work on it and the clipboard (a paste keeps its line breaks). Every
//! change goes through the `workspace.note` / `workspace.unnote` actions, so `luneo undo` takes it
//! back.

use luneo_proto::Call;
use luneo_render::Rgba;
use serde_json::json;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::textedit::{Field, Layout};

/// The longest note (as `workspace.note`).
const MAX: usize = 400;
/// Lines of text the editor shows (the newest when there are more).
const LINES: usize = 6;

#[derive(Clone, Debug)]
pub struct Edit {
    out: String,
    key: String,
    /// The note being changed; None writes a new one.
    id: Option<u64>,
    f: Field,
    old: String,
    /// First wrapped line shown, and the layout of the last paint (clicks and Up/Down use it).
    top: usize,
    lay: Layout,
    /// Which editor this is (a late paste must not land in another one).
    seq: u64,
    /// When this editor's paste read started (only success reports back: a failed or replaced
    /// read just times out, see `waiting`). `finish_keep`: finishing was asked meanwhile.
    pending: Option<std::time::Instant>,
    finish_keep: Option<bool>,
    /// Opens this note once the editor has finished (a click on another note during a paste).
    then: Option<(String, String, Option<u64>, [f32; 4])>,
    /// Top-left on the output (logical) and width.
    at: (f32, f32),
    w: f32,
}

fn role(e: &Edit) -> Role {
    Role::NoteEdit(e.out.clone())
}

/// How long Ctrl+Enter (or a click elsewhere) waits for a paste still being read.
const WAIT: std::time::Duration = std::time::Duration::from_millis(300);
/// A paste read that never reported back counts as dead after this.
const STALE: std::time::Duration = std::time::Duration::from_secs(2);

/// Is a paste read started at `since` possibly still delivering?
fn waiting(since: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    since.is_some_and(|t| now.saturating_duration_since(t) < STALE)
}

/// The pending mark after a Ctrl+V: a read that started restarts it; one that didn't start
/// (nothing to paste) leaves an earlier read still running.
fn pending_after(old: Option<std::time::Instant>, started: bool, now: std::time::Instant) -> Option<std::time::Instant> {
    if started { Some(now) } else { old }
}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Opens the editor at `rect` (logical coordinates on output `out`) for note `id` of folder
/// `key`, or for a new note.
pub fn open(app: &mut App, out: &str, key: &str, id: Option<u64>, rect: [f32; 4]) {
    if let Some(e) = app.ui.header.note.as_mut() {
        if waiting(e.pending, std::time::Instant::now()) {
            // The paste being read lands first; this note opens after the old one is kept.
            e.then = Some((out.to_string(), key.to_string(), id, rect));
            return request_finish(app, true);
        }
        finish(app, true);
    }
    let text = id
        .and_then(|id| crate::wsnotes::notes_of(app, key).notes.into_iter().find(|n| n.id == id))
        .map(|n| n.text)
        .unwrap_or_default();
    let w = if id.is_some() { rect[2] } else { rect[2].max(330.0) };
    let (f, lay) = (Field::new(&text), Layout::default());
    let e = Edit { out: out.to_string(), key: key.to_string(), id, old: text, f, top: 0, lay, seq: SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed), pending: None, finish_keep: None, then: None, at: (rect[0], rect[1]), w };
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
    app.ui.header.note = Some(e);
}

fn height() -> f32 {
    TOP + LINES as f32 * STEP + 18.0
}

/// How long ago (unix ms), as the drop-down shows it.
pub fn ago(ms: u64) -> String {
    let now = crate::journal::now_ms();
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..172800 => format!("{} h {} min", s / 3600, (s % 3600) / 60),
        _ => format!("{} days", s / 86400),
    }
}

pub fn configured(app: &mut App) {
    draw(app);
}

/// Left edge of the text and of line 0's centre line.
const PAD: f32 = 14.0;
const TOP: f32 = 20.0;
const STEP: f32 = 20.0;

fn draw(app: &mut App) {
    let Some(e) = app.ui.header.note.clone() else { return };
    let t = app.theme;
    let mut done = None;
    app.present(&role(&e), |_, c, w, h| {
        // The drop-down's look, an accent frame while writing.
        let ink = t.text;
        c.rrect(0.0, 0.0, w, h, 8.0, t.surface);
        c.border(0.5, 0.5, w - 1.0, h - 1.0, 8.0, 2.0, t.accent);
        let f = crate::panel::ui(&t, 13.0, false);
        let lay = Layout::build(&e.f.text, w - 2.0 * PAD, |s| c.measure(s, f));
        // Keep the cursor's line in view.
        let line = lay.line_of(e.f.cur);
        let mut top = e.top.min(lay.lines.len().saturating_sub(LINES));
        if line < top {
            top = line;
        } else if line >= top + LINES {
            top = line + 1 - LINES;
        }
        let sel = e.f.sel();
        for (k, &(s, en)) in lay.lines.iter().enumerate().skip(top).take(LINES) {
            let y = TOP + (k - top) as f32 * STEP;
            if let Some((a, b)) = sel.filter(|&(a, b)| a < en.max(s + 1) && b > s) {
                let x = |at: usize| PAD + lay.xs[k].iter().find(|p| p.0 >= at.clamp(s, en)).map_or(0.0, |p| p.1);
                let (x0, x1) = (x(a), x(b.min(en)));
                c.rect(x0, y - 10.0, (x1 - x0).max(0.0), 20.0, Rgba(t.accent.0, t.accent.1, t.accent.2, 140));
            }
            c.text(PAD, y, e.f.text[s..en].trim_end_matches(' '), f, ink);
        }
        if e.f.text.is_empty() {
            c.text(PAD, TOP, "Write a note…", f, t.faint);
        }
        let y = TOP + (line - top) as f32 * STEP;
        c.rect(PAD + lay.x_of(e.f.cur) - 0.5, y - 9.0, 1.5, 18.0, ink);
        let hint = if e.id.is_some() { "ctrl+enter keeps · esc drops · empty removes" } else { "ctrl+enter pins · esc drops" };
        let hf = crate::panel::ui(&t, 11.0, false);
        let hint = crate::panel::fit(c, hint, hf, w - 2.0 * PAD);
        c.text(PAD, h - 14.0, &hint, hf, t.faint);
        done = Some((top, lay));
        Default::default()
    });
    if let Some((top, lay)) = done && let Some(cur) = app.ui.header.note.as_mut() {
        (cur.top, cur.lay) = (top, lay);
    }
}

/// Keys, clicks inside the editor and the keyboard leaving it. False: not the editor's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if app.ui.header.note.is_none() {
        return false;
    }
    match ev {
        Input::Key(k) if matches!(app.kb_role, Some(Role::NoteEdit(_))) => key(app, k),
        // A click elsewhere: the note is kept.
        Input::KeyboardLeave => request_finish(app, true),
        Input::Click(Role::NoteEdit(_), x, y) => click(app, *x, *y),
        Input::RightClick(Role::NoteEdit(_), ..)
        | Input::Enter(Role::NoteEdit(_))
        | Input::Leave(Role::NoteEdit(_))
        | Input::Motion(Role::NoteEdit(_), ..)
        | Input::Release(Role::NoteEdit(_), ..)
        | Input::Scroll(Role::NoteEdit(_), _) => {}
        _ => return false,
    }
    true
}

/// A click in the text puts the cursor there.
fn click(app: &mut App, x: f32, y: f32) {
    let Some(e) = app.ui.header.note.as_mut() else { return };
    if e.lay.lines.is_empty() {
        return;
    }
    let k = e.top + ((y - (TOP - STEP / 2.0)) / STEP).floor().max(0.0) as usize;
    let at = e.lay.at_x(k, x - PAD);
    e.f.set_cursor(at, false);
    draw(app);
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(e) = app.ui.header.note.as_mut() else { return };
    let (sh, word) = (k.shift, k.ctrl);
    let lay = e.lay.clone();
    match k.sym {
        Keysym::Escape => return finish(app, false),
        Keysym::Return | Keysym::KP_Enter if word => return request_finish(app, true),
        Keysym::Return | Keysym::KP_Enter => e.f.insert("\n", MAX),
        Keysym::Left if word => e.f.word_left(sh),
        Keysym::Left => e.f.left(sh),
        Keysym::Right if word => e.f.word_right(sh),
        Keysym::Right => e.f.right(sh),
        Keysym::Up => e.f.vertical(&lay, false, sh),
        Keysym::Down => e.f.vertical(&lay, true, sh),
        Keysym::Home if word => e.f.text_start(sh),
        Keysym::Home => e.f.home(&lay, sh),
        Keysym::End if word => e.f.text_end(sh),
        Keysym::End => e.f.end(&lay, sh),
        Keysym::BackSpace => e.f.backspace(word),
        Keysym::Delete => e.f.delete(word),
        Keysym::a | Keysym::A if word => e.f.select_all(),
        Keysym::c | Keysym::C if word => return copy(app, false),
        Keysym::x | Keysym::X if word => return copy(app, true),
        Keysym::v | Keysym::V if word => {
            let seq = e.seq;
            let started = crate::clipboard::read_text_started(app, move |app, t| {
                let Some(e) = app.ui.header.note.as_mut().filter(|e| e.seq == seq) else { return };
                e.pending = None;
                e.f.insert(&crate::textedit::lines(&t), MAX);
                match e.finish_keep.take() {
                    Some(keep) => finish(app, keep),
                    None => draw(app),
                }
            });
            if let Some(e) = app.ui.header.note.as_mut() {
                e.pending = pending_after(e.pending, started, std::time::Instant::now());
            }
            return;
        }
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) => e.f.insert(s, MAX),
            _ => return,
        },
    }
    draw(app);
}

/// Ctrl+C / Ctrl+X: the selection to the clipboard; a cut removes it only once the copy worked.
fn copy(app: &mut App, cut: bool) {
    let Some(e) = app.ui.header.note.as_ref() else { return };
    let s = e.f.selected().to_string();
    if s.is_empty() {
        return;
    }
    if let Err(err) = crate::clipboard::copy_text(app, &s) {
        eprintln!("luneod: note: copy: {err}");
        return;
    }
    if cut && let Some(e) = app.ui.header.note.as_mut() {
        e.f.insert("", MAX);
        draw(app);
    }
}

/// Finishes now, or (a paste still being read) once it has landed, at the latest after `WAIT`.
fn request_finish(app: &mut App, keep: bool) {
    let Some(e) = app.ui.header.note.as_mut() else { return };
    if !keep || !waiting(e.pending, std::time::Instant::now()) {
        return finish(app, keep);
    }
    let first = e.finish_keep.is_none();
    e.finish_keep = Some(keep);
    if first {
        let seq = e.seq;
        let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(WAIT), move |_, _, app: &mut App| {
            if let Some(e) = app.ui.header.note.as_mut().filter(|e| e.seq == seq)
                && let Some(keep) = e.finish_keep.take()
            {
                finish(app, keep);
            }
            calloop::timer::TimeoutAction::Drop
        });
    }
}

/// Closes the editor; `keep` writes the change (an emptied note is removed).
fn finish(app: &mut App, keep: bool) {
    let Some(mut e) = app.ui.header.note.take() else { return };
    app.destroy(&role(&e));
    if let Some((out, key, id, rect)) = e.then.take() {
        save(app, &e, keep);
        return open(app, &out, &key, id, rect);
    }
    save(app, &e, keep);
}

/// Writes the change of a finished editor (an emptied note is removed).
fn save(app: &mut App, e: &Edit, keep: bool) {
    if !keep {
        return;
    }
    let text = e.f.text.trim();
    let call = match (e.id, text.is_empty()) {
        (None, true) => return,
        (None, false) => Call { name: "workspace.note".into(), params: json!({ "text": text, "workspace": e.key }) },
        (Some(id), true) => Call { name: "workspace.unnote".into(), params: json!({ "id": id, "workspace": e.key }) },
        (Some(_), false) if text == e.old.trim() => return,
        (Some(id), false) => Call { name: "workspace.note".into(), params: json!({ "text": text, "workspace": e.key, "id": id }) },
    };
    if let Err(err) = crate::actions::run(app, call, false, false, true) {
        eprintln!("luneod: note: {}", err.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paste_wait_is_bounded() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        assert!(!waiting(None, t0));
        assert!(waiting(Some(t0), t0 + Duration::from_millis(100)));
        // A read that never reported back (failed, replaced) stops blocking Enter.
        assert!(!waiting(Some(t0), t0 + STALE));
        // A clock that went backwards doesn't panic.
        assert!(waiting(Some(t0 + Duration::from_secs(1)), t0));
    }

    #[test]
    fn failed_second_paste_keeps_first_pending() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(pending_after(Some(t0), false, t1), Some(t0));
        assert_eq!(pending_after(Some(t0), true, t1), Some(t1));
        assert_eq!(pending_after(None, false, t1), None);
        assert_eq!(pending_after(None, true, t1), Some(t1));
    }

    #[test]
    fn editor_fits_six_lines() {
        assert!(height() >= TOP + 6.0 * STEP);
    }
}
