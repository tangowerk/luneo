//! The folder picker at an island's name card (B-159, KC 2026-12-15): a click on the folder chip
//! opens a list right below it (a layer surface with the keyboard), no panel. The islands there
//! are, then Home and the folders under ~/projects, recently picked ones first; typing filters,
//! a path (`~/…`, `/…`) lists that folder's folders, Tab completes the selected one. Enter or a
//! click picks (island.dir: the island takes that folder, the same folder as another island
//! merges them), Escape or a click elsewhere closes. Rows come from the panel's folder mode
//! (palette/dirs.rs).

use std::time::{Duration, Instant};

use luneo_render::Rgba;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::palette::{DirFor, Entry, Run};

/// Rows shown at once (the list scrolls).
const ROWS: usize = 8;
const FIELD: f32 = 48.0;
const ROW: f32 = 52.0;
const FOOT: f32 = 30.0;
const PAD: f32 = 16.0;
/// The longest typed text.
const MAX: usize = 200;
/// A click on the chip right after the picker closed (the click took the keyboard away) closes it
/// for good instead of opening it again.
const REOPEN: Duration = Duration::from_millis(250);
const BG: Rgba = Rgba(13, 14, 19, 244);

#[derive(Default)]
pub struct State {
    open: Option<Pick>,
    /// The island whose picker closed last, and when.
    closed: Option<(u32, Instant)>,
}

struct Pick {
    out: String,
    island: u32,
    q: String,
    rows: Vec<Entry>,
    sel: usize,
    top: usize,
    /// Top-left on the output (logical) and width.
    at: (f32, f32),
    w: f32,
}

fn role(p: &Pick) -> Role {
    Role::IslePick(p.out.clone())
}

fn height() -> f32 {
    FIELD + ROWS as f32 * ROW + FOOT
}

/// Where the list goes: below the name card `rect` (output coordinates), above it when there is
/// no room below.
fn place(rect: [f32; 4], out_h: f32) -> f32 {
    let below = rect[1] + rect[3] + 6.0;
    if below + height() <= out_h || rect[1] - 6.0 - height() < 0.0 { below } else { rect[1] - 6.0 - height() }
}

/// A click on island `island`'s folder chip at `rect` (output coordinates of `out`).
pub fn toggle(app: &mut App, out: &str, island: u32, rect: [f32; 4]) {
    let st = &mut app.ui.canvas.pick;
    if st.open.as_ref().is_some_and(|p| p.island == island) {
        return close(app);
    }
    if st.closed.is_some_and(|(i, t)| i == island && t.elapsed() < REOPEN) {
        st.closed = None;
        return;
    }
    close(app);
    crate::palette::dirs_loaded(app);
    let out_h = app.output_size(Some(out)).map_or(f32::MAX, |s| s.1);
    let w = rect[2].max(crate::islecanvas::INFO);
    let p = Pick { out: out.to_string(), island, q: String::new(), rows: Vec::new(), sel: 0, top: 0, at: (rect[0], place(rect, out_h).max(0.0)), w };
    app.place(
        role(&p),
        Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::LEFT,
            size: (p.w.round() as u32, height() as u32),
            margin: [p.at.1.round() as i32, 0, 0, p.at.0.round() as i32],
            keyboard: KeyboardInteractivity::OnDemand,
            input: true,
            namespace: "luneo-folder",
            output: Some(p.out.clone()),
            tiny: false,
        },
    );
    app.ui.canvas.pick.open = Some(p);
    refill(app);
}

pub fn configured(app: &mut App) {
    draw(app);
}

/// Whether the picker is open (introspect).
pub fn state(app: &App) -> serde_json::Value {
    match app.ui.canvas.pick.open.as_ref() {
        Some(p) => serde_json::json!({
            "open": true, "island": p.island, "query": p.q, "selected": p.sel,
            "rows": p.rows.iter().map(|e| e.title.clone()).collect::<Vec<_>>(),
        }),
        None => serde_json::json!({ "open": false }),
    }
}

/// The rows for the typed text again.
fn refill(app: &mut App) {
    let Some(p) = app.ui.canvas.pick.open.as_ref() else { return };
    let rows = crate::palette::dir_rows(app, DirFor::Island(p.island), &p.q);
    if let Some(p) = app.ui.canvas.pick.open.as_mut() {
        p.rows = rows;
        p.sel = 0;
        p.top = 0;
    }
    draw(app);
}

fn draw(app: &mut App) {
    let t = app.theme;
    let Some(p) = app.ui.canvas.pick.open.as_ref() else { return };
    let (q, rows, sel, top) = (p.q.clone(), p.rows.clone(), p.sel, p.top);
    let role = role(p);
    app.present(&role, |_, c, w, h| {
        let r = crate::islecanvas::RADIUS;
        c.rrect(0.0, 0.0, w, h, r, BG);
        c.border(0.5, 0.5, w - 1.0, h - 1.0, r, 1.0, t.line);
        let body = crate::islecanvas::font(&t, crate::islecanvas::BODY, false);
        let small = crate::islecanvas::font(&t, 15.0, false);
        // The field: what is typed, with a cursor at its end.
        let fy = FIELD / 2.0;
        if q.is_empty() {
            c.text(PAD, fy, "Filter, or type a path (~/…)", body, t.faint);
            c.rect(PAD - 2.0, fy - 12.0, 1.5, 24.0, t.text);
        } else {
            let shown = crate::panel::fit(c, &q, body, w - 2.0 * PAD - 8.0);
            c.text(PAD, fy, &shown, body, t.text);
            let tw = c.measure(&shown, body);
            c.rect(PAD + tw + 1.0, fy - 12.0, 1.5, 24.0, t.text);
        }
        c.rect(PAD, FIELD - 1.0, w - 2.0 * PAD, 1.0, t.line);
        for (k, e) in rows.iter().enumerate().skip(top).take(ROWS) {
            let y = FIELD + (k - top) as f32 * ROW;
            if k == sel {
                c.rrect(6.0, y + 3.0, w - 12.0, ROW - 6.0, r - 2.0, Rgba(t.accent.0, t.accent.1, t.accent.2, 56));
                c.rect(6.0, y + 10.0, 3.0, ROW - 20.0, t.accent);
            }
            let glyph = e.glyph.unwrap_or("");
            let gc = if e.tag == Some("island") { t.accent } else { t.muted };
            c.text(PAD + 2.0, y + ROW / 2.0, glyph, body, gc);
            let x = PAD + 34.0;
            let title = crate::panel::fit(c, &e.title, body, w - x - PAD);
            c.text(x, y + 18.0, &title, body, if e.warn { t.warn } else { t.text });
            let detail = crate::panel::fit(c, &e.detail, small, w - x - PAD);
            c.text(x, y + 38.0, &detail, small, t.muted);
        }
        if rows.len() > ROWS {
            // Where the shown rows are in the list.
            let area = ROWS as f32 * ROW;
            let bar = (area * ROWS as f32 / rows.len() as f32).max(20.0);
            let y = FIELD + (area - bar) * top as f32 / (rows.len() - ROWS) as f32;
            c.rrect(w - 6.0, y + 4.0, 3.0, bar - 8.0, 1.5, t.line_strong);
        }
        let foot = crate::panel::fit(c, "enter pick · tab path · esc close", small, w - 2.0 * PAD);
        c.text(PAD, h - FOOT / 2.0, &foot, small, t.faint);
        Default::default()
    });
}

/// Keys, clicks and the keyboard leaving. False: not the picker's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if app.ui.canvas.pick.open.is_none() {
        return false;
    }
    match ev {
        Input::Key(k) if matches!(app.kb_role, Some(Role::IslePick(_))) => key(app, k),
        Input::KeyboardLeave => close(app),
        Input::Click(Role::IslePick(_), _, y) => {
            if let Some(k) = row_at(app, *y) {
                if let Some(p) = app.ui.canvas.pick.open.as_mut() {
                    p.sel = k;
                }
                pick(app);
            }
        }
        Input::Motion(Role::IslePick(_), _, y) => {
            if let Some(k) = row_at(app, *y)
                && let Some(p) = app.ui.canvas.pick.open.as_mut()
                && p.sel != k
            {
                p.sel = k;
                draw(app);
            }
        }
        Input::Scroll(Role::IslePick(_), dy) => {
            if let Some(p) = app.ui.canvas.pick.open.as_mut() {
                let max = p.rows.len().saturating_sub(ROWS);
                p.top = if *dy > 0.0 { (p.top + 1).min(max) } else { p.top.saturating_sub(1) };
                draw(app);
            }
        }
        Input::RightClick(Role::IslePick(_), ..)
        | Input::Enter(Role::IslePick(_))
        | Input::Leave(Role::IslePick(_))
        | Input::Release(Role::IslePick(_), ..) => {}
        _ => return false,
    }
    true
}

fn row_at(app: &App, y: f32) -> Option<usize> {
    let p = app.ui.canvas.pick.open.as_ref()?;
    if y < FIELD {
        return None;
    }
    let k = p.top + ((y - FIELD) / ROW) as usize;
    (k < p.rows.len() && k < p.top + ROWS).then_some(k)
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(p) = app.ui.canvas.pick.open.as_mut() else { return };
    match k.sym {
        Keysym::Escape => return close(app),
        Keysym::Return | Keysym::KP_Enter => return pick(app),
        Keysym::Up => p.sel = p.sel.saturating_sub(1),
        Keysym::Down => p.sel = (p.sel + 1).min(p.rows.len().saturating_sub(1)),
        Keysym::Page_Up => p.sel = p.sel.saturating_sub(ROWS),
        Keysym::Page_Down => p.sel = (p.sel + ROWS).min(p.rows.len().saturating_sub(1)),
        Keysym::Tab => {
            let Some(d) = p.rows.get(p.sel).and_then(crate::palette::row_dir) else { return };
            p.q = if d == crate::islandir::HOME { "~/".into() } else { format!("{}/", d.trim_end_matches('/')) };
            return refill(app);
        }
        Keysym::BackSpace if k.ctrl => {
            // A word, or back to the last `/`.
            let t = p.q.trim_end_matches('/');
            let cut = t.rfind(['/', ' ']).map_or(0, |i| i + 1);
            p.q.truncate(cut);
            return refill(app);
        }
        Keysym::BackSpace => {
            p.q.pop();
            return refill(app);
        }
        _ => match &k.text {
            Some(s) if !k.ctrl && !k.alt && !s.chars().any(char::is_control) && p.q.len() + s.len() <= MAX => {
                p.q.push_str(s);
                return refill(app);
            }
            _ => return,
        },
    }
    // Keep the selected row in view.
    if p.sel < p.top {
        p.top = p.sel;
    } else if p.sel >= p.top + ROWS {
        p.top = p.sel + 1 - ROWS;
    }
    draw(app);
}

/// Runs the selected row and closes.
fn pick(app: &mut App) {
    let Some(p) = app.ui.canvas.pick.open.as_ref() else { return };
    let Some(e) = p.rows.get(p.sel).cloned() else { return };
    let Run::Call(call) = e.run else { return };
    close(app);
    crate::palette::dir_picked(app, &e.key);
    if let Err(err) = crate::actions::run(app, call, false, false, true) {
        eprintln!("luneod: folder picker: {}", err.message);
    }
}

fn close(app: &mut App) {
    let Some(p) = app.ui.canvas.pick.open.take() else { return };
    app.destroy(&role(&p));
    app.ui.canvas.pick.closed = Some((p.island, Instant::now()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_goes_below_unless_no_room() {
        // Room below the card.
        assert_eq!(place([10.0, 100.0, 340.0, 60.0], 1440.0), 166.0);
        // None below but above.
        let y = place([10.0, 1300.0, 340.0, 60.0], 1440.0);
        assert_eq!(y, 1300.0 - 6.0 - height());
        // Neither: below (cut off rather than off the top).
        assert_eq!(place([10.0, 200.0, 340.0, 60.0], 400.0), 266.0);
    }
}
