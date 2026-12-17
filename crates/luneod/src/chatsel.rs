//! Text selection in a chat's messages (C-03): drag inside a message selects part of it, across
//! messages in reading order; double click a word, triple click the whole message, Ctrl+A every
//! loaded message while the message area has the focus. Ctrl+C copies the selected text (several
//! messages as `Name: text` lines). The view scrolls while the pointer is held past the top or
//! bottom edge of the message area.
//!
//! Click vs drag: a press on a message waits. Moving more than `DRAG_PX` with the button held
//! starts a text selection at the press point; letting go before that is a click, which picks
//! the whole message as before (Shift+click extends the pick, Alt+↑↓ picks from the keyboard).
//! Shift+press while text is selected extends the text selection instead.
//!
//! Positions are (message id, byte offset in the text the bubble shows), so a selection survives
//! scrolling and loading older messages.

use std::time::{Duration, Instant};

use crate::app::App;
use crate::whatsapp::Msg;

/// Pointer movement (logical px) after which a press on a message selects text instead of picking it.
pub const DRAG_PX: f32 = 4.0;
/// Presses closer in time than this count as a double / triple click.
const MULTI_CLICK: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pos {
    pub id: String,
    pub at: usize,
}

/// One wrapped line of a message as last painted: text x, line centre y, line height, byte range.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: String,
    pub x: f32,
    pub y: f32,
    pub lh: f32,
    pub s: usize,
    pub e: usize,
}

#[derive(Default, Debug)]
pub struct Sel {
    /// The selection: where it started and where it ends now (either order).
    anchor: Option<Pos>,
    head: Option<Pos>,
    /// A press on a message waiting to become a click (pick) or a drag (text selection).
    press: Option<(f32, f32, Pos)>,
    /// The button is held and the head follows the pointer.
    dragging: bool,
    /// The last pointer position while dragging (for auto-scroll ticks).
    ptr: (f32, f32),
    /// Auto-scroll timer running.
    scrolling: bool,
    /// The last press on a message: time, where, presses in a row.
    last: Option<(Instant, f32, f32, u8)>,
    /// The message area has the focus (the last press was on a message): Ctrl+A selects messages.
    pub focus: bool,
    /// Lines of the messages on screen and the message area's top/bottom, from the last paint.
    pub rows: std::cell::RefCell<Vec<Row>>,
    pub area: std::cell::Cell<(f32, f32)>,
}

impl Sel {
    pub fn clear(&mut self) {
        self.anchor = None;
        self.head = None;
    }
}

/// The open chat's loaded messages (empty when another chat shows).
fn msgs(app: &App) -> &[Msg] {
    app.core.whatsapp.open.as_ref().filter(|o| o.chat == app.ui.chats.sel).map_or(&[], |o| o.msgs.as_slice())
}

fn snap(t: &str, mut i: usize) -> usize {
    i = i.min(t.len());
    while !t.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The selection in reading order as (message index, byte) pairs, if it covers any text.
fn ordered(app: &App) -> Option<((usize, usize), (usize, usize))> {
    let s = &app.ui.chats.msel;
    let (a, h) = (s.anchor.as_ref()?, s.head.as_ref()?);
    let m = msgs(app);
    let idx = |p: &Pos| m.iter().position(|x| x.id == p.id);
    let pa = (idx(a)?, a.at);
    let ph = (idx(h)?, h.at);
    let (lo, hi) = if pa <= ph { (pa, ph) } else { (ph, pa) };
    (lo != hi).then_some((lo, hi))
}

/// The selected byte range of message `k` (index in the open chat) whose bubble shows `text`.
pub fn range_in(app: &App, k: usize, text: &str) -> Option<(usize, usize)> {
    let ((lk, lb), (hk, hb)) = ordered(app)?;
    if k < lk || k > hk {
        return None;
    }
    let a = if k == lk { snap(text, lb) } else { 0 };
    let b = if k == hk { snap(text, hb) } else { text.len() };
    (b > a).then_some((a, b))
}

/// Something is selected.
pub fn active(app: &App) -> bool {
    selected_text(app).is_some_and(|t| !t.is_empty())
}

/// The selected text: one message as its selected part, several as `Name: part` lines.
pub fn selected_text(app: &App) -> Option<String> {
    let ((lk, _), (hk, _)) = ordered(app)?;
    let m = msgs(app);
    let parts: Vec<(usize, String)> = (lk..=hk)
        .filter_map(|k| {
            let t = crate::chats::bubble_text(app, &m[k]);
            range_in(app, k, &t).map(|(a, b)| (k, t[a..b].to_string()))
        })
        .collect();
    if lk == hk {
        return parts.into_iter().next().map(|(_, t)| t);
    }
    let lines: Vec<String> = parts.iter().map(|(k, t)| format!("{}: {}", crate::chats::sender_name(app, &m[*k]), t.trim())).collect();
    Some(lines.join("\n"))
}

/// For introspect: counts only (messages touched, selected characters).
pub fn state(app: &App) -> serde_json::Value {
    let (n, chars) = match ordered(app) {
        Some(((lk, _), (hk, _))) => {
            let m = msgs(app);
            let chars = (lk..=hk)
                .map(|k| {
                    let t = crate::chats::bubble_text(app, &m[k]);
                    range_in(app, k, &t).map_or(0, |(a, b)| t[a..b].chars().count())
                })
                .sum::<usize>();
            (hk - lk + 1, chars)
        }
        None => (0, 0),
    };
    serde_json::json!({ "messages": n, "chars": chars, "focus": app.ui.chats.msel.focus, "dragging": app.ui.chats.msel.dragging })
}

/// Ctrl+A in the message area: every loaded message.
pub fn select_all(app: &mut App) {
    let m = msgs(app);
    let (Some(first), Some(last)) = (m.first(), m.last()) else { return };
    let (a, b) = (first.id.clone(), last.id.clone());
    let len = crate::chats::bubble_text(app, last).len();
    let s = &mut app.ui.chats.msel;
    s.anchor = Some(Pos { id: a, at: 0 });
    s.head = Some(Pos { id: b, at: len });
}

/// Ctrl+C: copies the selection. False: nothing selected.
pub fn copy(app: &mut App) -> bool {
    let Some(text) = selected_text(app).filter(|t| !t.is_empty()) else { return false };
    if let Err(e) = crate::clipboard::copy_text(app, &text) {
        eprintln!("luneod: copy: {e}");
    }
    true
}

/// The text position nearest to (x, y) among the lines on screen (last paint).
fn pos_at(app: &mut App, x: f32, y: f32) -> Option<Pos> {
    let rows = app.ui.chats.msel.rows.borrow().clone();
    let first = rows.iter().min_by(|a, b| a.y.total_cmp(&b.y))?;
    let last = rows.iter().max_by(|a, b| a.y.total_cmp(&b.y))?;
    // Above every line: the start of the top one; below every line: the end of the bottom one.
    if y < first.y - first.lh / 2.0 {
        return Some(Pos { id: first.id.clone(), at: first.s });
    }
    if y > last.y + last.lh / 2.0 {
        return Some(Pos { id: last.id.clone(), at: last.e });
    }
    let r = rows.iter().min_by(|a, b| (a.y - y).abs().total_cmp(&(b.y - y).abs()))?;
    let m = msgs(app).iter().find(|m| m.id == r.id)?;
    let text = crate::chats::bubble_text(app, m);
    let (s, e) = (snap(&text, r.s), snap(&text, r.e));
    let line = text[s..e.max(s)].trim_end_matches(' ');
    let f = crate::panel::ui(&app.theme, app.theme.fs_body, false);
    let at = app.measure(1.0, |_, c| {
        let mut best = (f32::MAX, s);
        for (i, _) in line.char_indices().chain(std::iter::once((line.len(), ' '))) {
            let dx = (r.x + c.measure(&line[..i], f) - x).abs();
            if dx < best.0 {
                best = (dx, s + i);
            }
        }
        best.1
    });
    Some(Pos { id: r.id.clone(), at })
}

/// A press on message `id` (card coordinates). True: handled here.
pub fn press(app: &mut App, id: &str, x: f32, y: f32) -> bool {
    // Shift without a text selection: the pick grows (handled by the caller).
    if app.mods.shift && app.ui.chats.msel.anchor.is_none() {
        return false;
    }
    // The chat takes the keys (Ctrl+C, Ctrl+A, Esc), as a click on a message always did.
    app.ui.chats.focus = crate::chats::Focus::Chat;
    app.ui.chats.msel.focus = true;
    let p = pos_at(app, x, y).filter(|p| p.id == id).unwrap_or(Pos { id: id.to_string(), at: 0 });
    let now = Instant::now();
    let s = &mut app.ui.chats.msel;
    let n = match s.last {
        Some((t, lx, ly, n)) if now.duration_since(t) < MULTI_CLICK && (lx - x).hypot(ly - y) < DRAG_PX => n % 3 + 1,
        _ => 1,
    };
    s.last = Some((now, x, y, n));
    // Shift with text selected: the selection grows to here (and follows a drag).
    if app.mods.shift && s.anchor.is_some() {
        s.head = Some(p);
        s.dragging = true;
        s.ptr = (x, y);
        return true;
    }
    match n {
        2 | 3 => {
            let Some(m) = msgs(app).iter().find(|m| m.id == id) else { return true };
            let text = crate::chats::bubble_text(app, m);
            let (a, b) = if n == 2 { crate::chats::word_at(&text, snap(&text, p.at)) } else { (0, text.len()) };
            app.ui.chats.pick_clear();
            let s = &mut app.ui.chats.msel;
            s.press = None;
            s.anchor = Some(Pos { id: id.to_string(), at: a });
            s.head = Some(Pos { id: id.to_string(), at: b });
        }
        _ => s.press = Some((x, y, p)),
    }
    true
}

pub fn pressing(app: &App) -> bool {
    let s = &app.ui.chats.msel;
    s.press.is_some() || s.dragging
}

/// Pointer moved with the button held.
pub fn motion(app: &mut App, x: f32, y: f32) {
    let s = &mut app.ui.chats.msel;
    if let Some((px, py, p)) = s.press.clone() {
        if (x - px).hypot(y - py) <= DRAG_PX {
            return;
        }
        // Far enough: a text selection from the press point.
        s.press = None;
        s.dragging = true;
        s.anchor = Some(p);
        app.ui.chats.pick_clear();
    }
    let s = &mut app.ui.chats.msel;
    if !s.dragging {
        return;
    }
    s.ptr = (x, y);
    follow(app);
    auto_scroll(app);
}

/// The head goes to the pointer.
fn follow(app: &mut App) {
    let (x, y) = app.ui.chats.msel.ptr;
    if let Some(p) = pos_at(app, x, y)
        && app.ui.chats.msel.head.as_ref() != Some(&p)
    {
        app.ui.chats.msel.head = Some(p);
        crate::card::refresh_soon(app);
    }
}

/// How far (px per 16 ms) the view scrolls with the pointer at `y`: positive towards older messages.
fn scroll_speed(area: (f32, f32), y: f32) -> f32 {
    let (top, bot) = area;
    let d = if y < top { top - y } else if y > bot { -(y - bot) } else { 0.0 };
    if d == 0.0 { 0.0 } else { d.signum() * (d.abs() * 0.35).clamp(3.0, 40.0) }
}

/// While dragging past the top or bottom edge of the message area the view scrolls, one step per frame.
fn auto_scroll(app: &mut App) {
    let s = &app.ui.chats.msel;
    if s.scrolling || scroll_speed(s.area.get(), s.ptr.1) == 0.0 {
        return;
    }
    app.ui.chats.msel.scrolling = true;
    let r = app.handle().insert_source(calloop::timer::Timer::immediate(), |_, _, app: &mut App| {
        let s = &app.ui.chats.msel;
        let v = scroll_speed(s.area.get(), s.ptr.1);
        if !s.dragging || v == 0.0 || !crate::card::is_open(app) {
            app.ui.chats.msel.scrolling = false;
            return calloop::timer::TimeoutAction::Drop;
        }
        crate::chats::scroll_now(app, v);
        follow(app);
        crate::card::refresh(app);
        calloop::timer::TimeoutAction::ToDuration(Duration::from_millis(16))
    });
    if r.is_err() {
        app.ui.chats.msel.scrolling = false;
    }
}

/// Button released: a press that didn't move is a click (picks the message as before).
pub fn release(app: &mut App) {
    let s = &mut app.ui.chats.msel;
    s.dragging = false;
    if let Some((_, _, p)) = s.press.take() {
        s.clear();
        // C1: a click on a link opens it (the panel stays) instead of picking the message.
        let link = msgs(app).iter().find(|m| m.id == p.id && m.kind == "text" && !m.deleted).and_then(|m| {
            let text = crate::chats::bubble_text(app, m);
            crate::chatmenu::link_at(&text, p.at)
        });
        match link {
            Some(url) => crate::chatmenu::open_link(app, &url),
            None => crate::chats::pick_message(app, &p.id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_only_past_the_edges() {
        let area = (100.0, 500.0);
        assert_eq!(scroll_speed(area, 300.0), 0.0);
        assert_eq!(scroll_speed(area, 100.0), 0.0);
        // Just past the top: slow towards older messages; far past: capped.
        assert_eq!(scroll_speed(area, 99.0), 3.0);
        assert_eq!(scroll_speed(area, -400.0), 40.0);
        assert!(scroll_speed(area, 540.0) < 0.0);
    }
}
