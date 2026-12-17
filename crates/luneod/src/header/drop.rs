//! The drop-down under a header (R3, mockups/r3-header variant A): a click on a bar opens it below
//! the bar's right end (resting on the bar doesn't, KC 2026-12-17); it closes when the pointer has
//! left bar and drop-down for a moment, or with a click on the bar again. It shows the folder's
//! notes as small paper notes (a click edits one), then rows with their buttons: + Note, Folder ›,
//! Move ›, and the agent's
//! Session ›. A layer surface on the window's output that never takes the keyboard: resting the
//! pointer on a bar must not take the keys from the window below.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::draw::{self, Btn, H};
use crate::app::{App, Input, Role, Spec};
use crate::panel::Hit;
use crate::theme::Theme;

/// How long the pointer may be away from bar and drop-down before it closes.
const AWAY: Duration = Duration::from_millis(300);
const W: f32 = 330.0;
const PAD: f32 = 10.0;
const ROW: f32 = 26.0;
const NOTE_FS: f32 = 12.0;
const NOTE_LINE: f32 = 16.8;
/// Lines of a note shown at most (the editor shows all).
const NOTE_LINES: usize = 4;
const PAPER: Rgba = Rgba(0xe8, 0xd3, 0x6a, 255);
const INK: Rgba = Rgba(0x2b, 0x26, 0x10, 255);
const AGE: Rgba = Rgba(0x7a, 0x6c, 0x2a, 255);

#[derive(Default)]
pub struct State {
    /// The window whose drop-down is open, and the output it is on.
    open: Option<(u32, String)>,
    /// Where it lies on that output (logical: x, y) and its size.
    at: (f32, f32),
    size: (u32, u32),
    /// The pointer is on its bar / on it.
    on_bar: bool,
    on_drop: bool,
    hot: Option<Hit>,
    timer: Option<RegistrationToken>,
    /// The note editor (crate::header::note) replaced it.
    pub opens: u64,
}

fn role(out: &str) -> Role {
    Role::HeaderDrop(out.to_string())
}

fn st(app: &mut App) -> &mut State {
    &mut app.ui.header.drop
}

/// The output and camera (world x, y) that show window `id`, and its place.
fn screen_of(app: &App, id: u32) -> Option<(String, (i32, i32), (i32, i32, i32, i32))> {
    let w = app.core.wm.windows.iter().find(|w| w.id == id)?;
    let (x, y, ww, wh) = w.place;
    let (cx, cy) = (x + ww / 2, y + wh / 2);
    let cam = app.core.wm.cameras.iter().find(|c| cx >= c.1 && cy >= c.2 && cx < c.1 + c.3 && cy < c.2 + c.4)?;
    Some((cam.0.clone(), (cam.1, cam.2), w.place))
}

fn cancel_timer(app: &mut App) {
    if let Some(t) = st(app).timer.take() {
        app.handle().remove(t);
    }
}

fn after(app: &mut App, d: Duration, f: impl FnOnce(&mut App) + 'static) {
    cancel_timer(app);
    let mut f = Some(f);
    let tok = app.handle().insert_source(Timer::from_duration(d), move |_, _, app: &mut App| {
        st(app).timer = None;
        if let Some(f) = f.take() {
            f(app);
        }
        TimeoutAction::Drop
    });
    st(app).timer = tok.ok();
}

/// The pointer came onto (`on`) or left a bar.
pub fn hover(app: &mut App, id: u32, on: bool) {
    let open = st(app).open.as_ref().map(|o| o.0);
    if on {
        if open == Some(id) {
            st(app).on_bar = true;
            cancel_timer(app);
            return;
        }
        // It opens on a click only (KC 2026-12-17): resting on a bar does nothing.
        st(app).on_bar = true;
        if open.is_none() {
            cancel_timer(app);
        }
    } else {
        st(app).on_bar = false;
        if open == Some(id) {
            away(app);
        } else if open.is_none() {
            cancel_timer(app);
        }
    }
}

/// Neither bar nor drop-down has the pointer: close soon.
fn away(app: &mut App) {
    after(app, AWAY, |app| {
        let s = st(app);
        if !s.on_bar && !s.on_drop {
            close(app);
        }
    });
}

/// A click on a bar: its drop-down opens at once or closes.
pub fn toggle(app: &mut App, id: u32) {
    if st(app).open.as_ref().is_some_and(|o| o.0 == id) {
        close(app);
    } else {
        open_for(app, id);
    }
}

pub fn close(app: &mut App) {
    cancel_timer(app);
    let Some((_, out)) = st(app).open.take() else { return };
    let s = st(app);
    s.on_drop = false;
    s.hot = None;
    app.destroy(&role(&out));
}

/// The drop-down of window `id` as it would be drawn: its content, for size and paint.
struct Content {
    id: u32,
    folder: Option<String>,
    notes: Vec<crate::wsnotes::Note>,
    app: String,
    ws_slot: u32,
    agent: Option<(i64, crate::agents::Phase, String)>,
}

fn content(app: &mut App, id: u32) -> Option<Content> {
    let (bar, _) = super::bar_of(app, id)?;
    let notes = bar.folder.as_ref().map(|f| crate::wsnotes::notes_of(app, f).notes).unwrap_or_default();
    let st = &app.core.wm;
    let w = st.windows.iter().find(|w| w.id == id)?;
    let ws_slot = st.workspaces.iter().find(|x| x.id == w.workspace).map_or(0, |x| x.slot);
    let addr = format!("0x{id:x}");
    let agent = app.core.agents.list.iter().find(|s| s.window.as_deref() == Some(addr.as_str())).map(|s| (s.pid, s.phase, s.name.clone()));
    Some(Content { id, folder: bar.folder, notes, app: bar.app, ws_slot, agent })
}

fn note_lines(c: &mut Canvas, t: &Theme, text: &str, w: f32) -> Vec<String> {
    let f = crate::panel::ui(t, NOTE_FS, false);
    let lay = crate::textedit::Layout::build(text, w, |s| c.measure(s, f));
    let mut out: Vec<String> = lay.lines.iter().map(|&(s, e)| text[s..e].trim_end().to_string()).take(NOTE_LINES).collect();
    if lay.lines.len() > NOTE_LINES
        && let Some(l) = out.last_mut()
    {
        l.push('…');
    }
    out
}

fn rows(ct: &Content) -> usize {
    1 + 1 + ct.folder.is_some() as usize + ct.agent.is_some() as usize
}

/// The height the content needs (without a canvas: notes by a rough line count).
fn height(ct: &Content) -> f32 {
    let notes: f32 = ct.notes.iter().map(|n| 20.0 + NOTE_LINE * (n.text.len() / 40 + 1).min(NOTE_LINES) as f32 + 6.0).sum();
    PAD + notes + rows(ct) as f32 * ROW + PAD
}

fn open_for(app: &mut App, id: u32) {
    // Not on the map (the bars are small there) nor while the camera flies.
    if app.core.wm.map {
        return close(app);
    }
    let Some((out, cam, place)) = screen_of(app, id) else { return };
    let Some(ct) = content(app, id) else { return };
    if st(app).open.as_ref().is_some_and(|o| o.1 != out) {
        close(app);
    }
    let (sw, sh) = app.output_size(Some(&out)).unwrap_or((1920.0, 1080.0));
    let h = height(&ct).min(sh - 40.0);
    let right = (place.0 + place.2 - cam.0) as f32;
    let x = (right - W).clamp(0.0, (sw - W).max(0.0));
    // Under the bar: above the window it ends at the window's top, over it (hover) H lower.
    let top = (place.1 - cam.1) as f32 + if super::over(app) { H as f32 } else { 0.0 };
    let y = top.clamp(H as f32, (sh - h).max(0.0));
    let s = st(app);
    s.open = Some((id, out.clone()));
    s.at = (x, y);
    s.size = (W as u32, h.ceil() as u32);
    s.opens += 1;
    cancel_timer(app);
    app.place(
        role(&out),
        Spec {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::LEFT,
            size: (W as u32, h.ceil() as u32),
            margin: [y.round() as i32, 0, 0, x.round() as i32],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-header-drop",
            output: Some(out),
            tiny: false,
        },
    );
    paint(app);
}

/// The open drop-down follows its window and what it shows (after every header repaint).
pub fn refresh(app: &mut App) {
    let Some((id, _)) = st(app).open.clone() else { return };
    let ok = app.core.wm.windows.iter().any(|w| w.id == id && super::wants(w));
    if !ok {
        return close(app);
    }
    // Placed again only when its place or size changed (Spec compares).
    open_for(app, id);
}

pub fn configured(app: &mut App) {
    paint(app);
}

fn paint(app: &mut App) {
    let Some((id, out)) = st(app).open.clone() else { return };
    let Some(ct) = content(app, id) else { return };
    let t = app.theme;
    let hot = st(app).hot.clone();
    app.present(&role(&out), |_, c, w, h| draw_drop(c, &t, &ct, w, h, hot.as_ref()));
}

fn draw_drop(c: &mut Canvas, t: &Theme, ct: &Content, w: f32, h: f32, hot: Option<&Hit>) -> crate::panel::Hits {
    let mut hits = crate::panel::Hits::default();
    c.rrect(0.0, 0.0, w, h, 8.0, t.surface);
    c.border(0.5, 0.5, w - 1.0, h - 1.0, 8.0, 1.0, t.line_strong);
    hits.push_under(0.0, 0.0, w, h, Hit::Open);
    let regular = crate::panel::ui(t, 12.0, false);
    let nf = crate::panel::ui(t, NOTE_FS, false);
    let mut y = PAD;
    for n in &ct.notes {
        let lines = note_lines(c, t, &n.text, w - 2.0 * PAD - 20.0);
        let nh = 20.0 + NOTE_LINE * lines.len() as f32;
        if y + nh + 6.0 > h - rows(ct) as f32 * ROW - PAD {
            break;
        }
        c.rrect(PAD, y, w - 2.0 * PAD, nh, 2.0, PAPER);
        for (k, l) in lines.iter().enumerate() {
            c.text(PAD + 10.0, y + 12.0 + k as f32 * NOTE_LINE, l, nf, INK);
        }
        let age = crate::header::note::ago(n.t);
        c.text(PAD + 10.0, y + nh - 8.0, &age, crate::panel::ui(t, 10.0, false), AGE);
        hits.push(PAD, y, w - 2.0 * PAD, nh, Hit::HeaderNote(ct.id, n.id));
        y += nh + 6.0;
    }
    let row = |c: &mut Canvas, hits: &mut crate::panel::Hits, y: f32, first: bool, label: &str, b: Btn| {
        if !first {
            c.rect(PAD, y, w - 2.0 * PAD, 1.0, t.line);
        }
        let cy = y + ROW / 2.0;
        let fb = crate::panel::ui(t, 11.0, false);
        let bl = draw::btn_label(b, 0);
        let bw = c.measure(&bl, fb) + 14.0;
        let lw = w - 2.0 * PAD - bw - 8.0;
        let l = draw::fit(c, label, regular, lw);
        c.text(PAD, cy, &l, regular, t.text);
        let on = hot == Some(&Hit::Header(ct.id, b));
        let bx = w - PAD - bw;
        draw::button(c, t, bx, cy, &bl, on, None);
        hits.push(bx, y, bw, ROW, Hit::Header(ct.id, b));
    };
    let mut first = true;
    if let Some(folder) = &ct.folder {
        row(c, &mut hits, y, first, &format!("Notes · {}", ct.notes.len()), Btn::AddNote);
        y += ROW;
        first = false;
        row(c, &mut hits, y, first, &format!("Folder {folder}"), Btn::Folder);
    } else {
        row(c, &mut hits, y, first, "Folder: none found", Btn::Folder);
    }
    y += ROW;
    first = false;
    let ws = if ct.ws_slot > 0 { format!("workspace {}", ct.ws_slot) } else { "floating".into() };
    row(c, &mut hits, y, first, &format!("Window {} · {ws}", ct.app), Btn::Move);
    y += ROW;
    if let Some((pid, phase, name)) = &ct.agent {
        c.rect(PAD, y, w - 2.0 * PAD, 1.0, t.line);
        let cy = y + ROW / 2.0;
        let word = draw::agent_word(*phase).unwrap_or("agent");
        let col = match phase {
            crate::agents::Phase::Working => t.accent,
            crate::agents::Phase::NeedsYou => draw::wait(t),
            _ => t.muted,
        };
        c.rrect(PAD, cy - 3.5, 7.0, 7.0, 3.5, col);
        let x = PAD + 12.0 + c.text(PAD + 12.0, cy, word, regular, col) + 8.0;
        let fb = crate::panel::ui(t, 11.0, false);
        let bw = c.measure("Session ›", fb) + 14.0;
        let l = draw::fit(c, name, regular, w - PAD - bw - 8.0 - x);
        c.text(x, cy, &l, regular, t.muted);
        let bx = w - PAD - bw;
        draw::button(c, t, bx, cy, "Session ›", hot == Some(&Hit::HeaderSession(*pid)), None);
        hits.push(bx, y, bw, ROW, Hit::HeaderSession(*pid));
    }
    hits
}

/// A button of a bar or of the drop-down.
pub fn run(app: &mut App, id: u32, b: Btn) {
    let folder = super::bar_of(app, id).and_then(|(b, _)| b.folder);
    match b {
        Btn::Notes => open_for(app, id),
        Btn::AddNote => {
            let Some(f) = folder else { return };
            note_at(app, id, &f, None);
        }
        Btn::Folder => {
            let out = screen_of(app, id).map(|s| s.0);
            close(app);
            crate::palette::open_folders(app, out, crate::palette::DirFor::WinFolder(id));
        }
        Btn::Move => {
            let out = screen_of(app, id).map(|s| s.0);
            close(app);
            crate::palette::open_folders(app, out, crate::palette::DirFor::Window(id));
        }
        Btn::Float | Btn::Full | Btn::Close => window_button(app, id, b),
        Btn::Hide => {
            close(app);
            if let Some(wm) = app.core.wm.wm.as_ref().filter(|w| wayland_client::Proxy::version(*w) >= 22) {
                wm.show_headers(id, 0);
            }
        }
    }
}

/// The window buttons at a bar's right end: float or tile it, fullscreen, close (luneo-wm asks
/// the app; one with unsaved data asks itself). Through the actions: undoable, journaled.
fn window_button(app: &mut App, id: u32, b: Btn) {
    close(app);
    let Some(w) = app.core.wm.windows.iter().find(|w| w.id == id) else { return };
    let address = format!("0x{id:x}");
    let (name, params) = match b {
        Btn::Float => ("window.set", json!({ "address": address, "floating": !w.floating })),
        Btn::Full => ("window.set", json!({ "address": address, "fullscreen": "fullscreen" })),
        _ => ("window.close", json!({ "address": address })),
    };
    let call = luneo_proto::Call { name: name.into(), params };
    if let Err(e) = crate::actions::run(app, call, false, true, true) {
        eprintln!("luneod: header {b:?}: {}", e.message);
    }
}

/// Opens the note editor where the drop-down is (or under the bar).
fn note_at(app: &mut App, id: u32, folder: &str, note: Option<u64>) {
    let Some((out, cam, place)) = screen_of(app, id) else { return };
    let (x, y) = match st(app).open.as_ref() {
        Some(_) => st(app).at,
        None => (((place.0 + place.2 - cam.0) as f32 - W).max(0.0), (place.1 - cam.1) as f32),
    };
    close(app);
    super::note::open(app, &out, folder, note, [x, y, W, 0.0]);
}

/// Pointer and keys on the drop-down. False: not its.
pub fn input(app: &mut App, ev: &Input) -> bool {
    let Some((id, _)) = st(app).open.clone() else { return false };
    match ev {
        Input::Enter(Role::HeaderDrop(_)) => {
            st(app).on_drop = true;
            cancel_timer(app);
        }
        Input::Leave(Role::HeaderDrop(_)) => {
            st(app).on_drop = false;
            if st(app).hot.take().is_some() {
                paint(app);
            }
            away(app);
        }
        Input::Motion(r @ Role::HeaderDrop(_), x, y) => {
            let h = app.hits(r).and_then(|h| h.at(*x, *y)).cloned().filter(|h| !matches!(h, Hit::Open));
            if st(app).hot != h {
                st(app).hot = h;
                paint(app);
            }
        }
        Input::Click(r @ Role::HeaderDrop(_), x, y) => {
            match app.hits(r).and_then(|h| h.at(*x, *y)).cloned() {
                Some(Hit::Header(_, b)) => run(app, id, b),
                Some(Hit::HeaderNote(_, n)) => {
                    if let Some(f) = super::bar_of(app, id).and_then(|(b, _)| b.folder) {
                        note_at(app, id, &f, Some(n));
                    }
                }
                Some(Hit::HeaderSession(pid)) => {
                    close(app);
                    crate::agents::jump(app, pid);
                }
                _ => {}
            }
        }
        Input::RightClick(Role::HeaderDrop(_), ..) | Input::Release(Role::HeaderDrop(_), ..) | Input::Scroll(Role::HeaderDrop(_), _) => {}
        _ => return false,
    }
    true
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.header.drop;
    json!({
        "open": s.open.as_ref().map(|(id, out)| json!({ "window": format!("0x{id:x}"), "output": out, "at": [s.at.0, s.at.1], "size": [s.size.0, s.size.1] })),
        "opens": s.opens,
    })
}
