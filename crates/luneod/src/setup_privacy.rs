//! Setup → Privacy (B-201): deletes the personal history luneo keeps or reaches ([`crate::privacy`]).
//! One row; Enter asks in the approval popup, whose yes is held; the page then says what went.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{ROW_H, SUB_H, fit, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// What the button deletes, as the page lists it.
const WHAT: &[(&str, &str)] = &[
    ("Chrome", "the whole browsing history (through luneo's extension); bookmarks stay"),
    ("Search", "what luneo's search learned from your use (most used first)"),
    ("Clipboard", "the clipboard history"),
    ("Notifications", "every notification in the panel"),
    ("AI", "the panel's AI conversation"),
    ("Agents", "the ended sessions the Agents app lists (the agents' own transcripts stay)"),
];

#[derive(Default)]
pub struct Page {
    /// What the last deletion did.
    done: Vec<String>,
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    vec![crate::setup::SearchRow { row: 0, label: "Delete personal history".into(), what: "browser history, search, clipboard, notifications, AI, agent sessions".into() }]
}

pub fn select(_app: &mut App, _row: usize) {}

fn act(app: &mut App) {
    let what = "Chrome's browsing history (bookmarks stay), what the search learned, the clipboard history, notifications, the open AI conversation and the ended agent sessions.";
    let question = crate::approve::Delete {
        page: "Privacy",
        question: "Delete personal history?".into(),
        rows: vec![("Deletes".into(), what.into())],
        major: true,
        verb: "delete".into(),
        foot: "Settings, chats and remembered access stay.".into(),
        run: Box::new(|app| app.ui.setup.privacy.done = crate::privacy::clear(app)),
    };
    crate::approve::ask_delete(app, question);
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    match k.sym {
        Keysym::Return | Keysym::KP_Enter | Keysym::space => act(app),
        Keysym::Up | Keysym::Down => {}
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(0) = *hit {
        act(app);
    }
}

pub fn scroll(_app: &mut App, _delta: i64) {}

pub fn hint(_app: &App) -> &'static str {
    "enter delete … · tab sections"
}

pub fn counts(_app: &App) -> (usize, usize) {
    (0, 1)
}

pub fn state(app: &App) -> Json {
    json!({ "done": app.ui.setup.privacy.done })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, _h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.privacy;
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let vx = crate::setup::value_x(lx, lw);
    let row_h = ROW_H + 24.0;
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Privacy · personal history"), lf, t.faint);
    ry += SUB_H;
    // The button row (always selected: the page has no other).
    let cy = ry + row_h / 2.0;
    let (ly, dy) = (cy - 10.0, cy + 12.0);
    selection(c, t, lx, ry, lw, row_h);
    hits.push(lx, ry, lw, row_h, Hit::SetupRow(0));
    c.text(lx + 36.0, ly, "Delete personal history", ui(t, t.fs_body, true), t.text);
    let what = fit(c, "before sharing or recording the screen", sf, vx - lx - 50.0);
    c.text(lx + 36.0, dy, &what, sf, t.faint);
    let (v, m, col) = ("Delete …", "asks once more before it deletes", t.text);
    let v = fit(c, v, ui(t, t.fs_body, true), lx + lw - vx - 20.0);
    c.text(vx, ly, &v, ui(t, t.fs_body, true), col);
    let m = fit(c, m, sf, lx + lw - vx - 20.0);
    c.text(vx, dy, &m, sf, t.faint);
    ry += row_h + 12.0;
    // What it deletes, or what the last run did.
    let (head, lines): (&str, Vec<(String, String)>) = if p.done.is_empty() {
        ("What it deletes", WHAT.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())
    } else {
        ("Deleted just now", p.done.iter().map(|d| (String::new(), d.clone())).collect())
    };
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, head), lf, t.faint);
    ry += SUB_H;
    let bf = ui(t, t.fs_body, false);
    for (a, b) in lines {
        let line_h = ROW_H - 6.0;
        let cy = ry + line_h / 2.0;
        if !a.is_empty() {
            c.text(lx + 36.0, cy, &a, bf, t.muted);
        }
        let x = if a.is_empty() { lx + 36.0 } else { vx };
        let b = fit(c, &b, sf, lx + lw - x - 20.0);
        c.text(x, cy, &b, sf, t.faint);
        ry += line_h;
    }
}
