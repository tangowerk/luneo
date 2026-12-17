//! The map (Super+^, R4, SPEC 2026-12-16 "R4-Karte"): it opens at once on every monitor, each
//! showing its nine workspaces as a 3×3 grid of cards (empty ones too, guests of a gone monitor
//! after them), every window drawn live in its card. Click a window: land on it; click a card:
//! show that workspace; drag a window onto another card (over the monitor's edge too): it moves
//! there (onto a tile: it takes that place). ←↑→↓ choose a card (on to the next monitor at the
//! edge), Enter shows it, 1–9 the active monitor's workspace, Esc or ^ closes. luneod draws the
//! plates, numbers and names below the windows (map_card events); without it luneo-wm draws plain
//! plates. No camera moves: the cameras stay where they were.

use std::collections::HashMap;

use smithay::backend::input::ButtonState;
use smithay::backend::renderer::element::Id;
use smithay::input::keyboard::keysyms;
use smithay::input::pointer::AxisFrame;
use smithay::utils::{Logical, Point};

use crate::state::Wm;
use crate::wspaces::Rect;

/// Room around the grid, between two cards, and above each card for its label (logical px).
pub const MARGIN: f64 = 56.0;
pub const GAP: f64 = 28.0;
pub const LABEL: f64 = 30.0;
const COLS: usize = 3;
/// A press that moves less than this (px) is a click.
const CLICK: f64 = 6.0;
const BTN_LEFT: u32 = 0x110;

/// Card flags of the map_card event.
pub const SELECTED: u32 = 1;
pub const SHOWN: u32 = 2;
pub const DROP: u32 = 4;

/// A workspace's card: on screen `screen`, `rect` in that output's logical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    pub ws: u32,
    pub screen: usize,
    pub rect: Rect,
}

pub struct Drag {
    /// The window carried (None: a press on a card or beside them).
    pub win: Option<u32>,
    /// Where the press was (screen layout).
    pub start: Point<f64, Logical>,
    pub moved: bool,
    /// The window's top-left from the pointer, and the scale, of the card it was taken from.
    pub off: Point<f64, Logical>,
    pub k: f64,
}

pub struct MapState {
    /// The card chosen by pointer or keys (a workspace id).
    pub selected: Option<u32>,
    pub drag: Option<Drag>,
    /// Render ids of luneo-wm's own plates (damage tracking).
    pub plates: std::sync::Mutex<HashMap<u32, Id>>,
    /// The cards last told to the clients.
    sent: Vec<(String, u32, [i32; 4], u32)>,
}

/// The cards' rectangles of a monitor of `out` logical px whose work area is `view`, for `n`
/// workspaces: three columns, as large as fit with the label room above each, centred.
pub fn grid(out: (f64, f64), view: (i32, i32), n: usize) -> Vec<Rect> {
    if n == 0 || view.0 <= 0 || view.1 <= 0 {
        return Vec::new();
    }
    let rows = n.div_ceil(COLS);
    let aspect = view.0 as f64 / view.1 as f64;
    let w_max = (out.0 - 2.0 * MARGIN - (COLS - 1) as f64 * GAP) / COLS as f64;
    let h_max = (out.1 - 2.0 * MARGIN - rows as f64 * LABEL - (rows - 1) as f64 * GAP) / rows as f64;
    let w = w_max.min(h_max * aspect).max(8.0).floor();
    let h = (w / aspect).floor();
    let bw = COLS as f64 * w + (COLS - 1) as f64 * GAP;
    let bh = rows as f64 * (LABEL + h) + (rows - 1) as f64 * GAP;
    let (x0, y0) = (((out.0 - bw) / 2.0).round(), ((out.1 - bh) / 2.0).round());
    (0..n)
        .map(|i| {
            let (c, r) = ((i % COLS) as f64, (i / COLS) as f64);
            Rect { x: x0 + c * (w + GAP), y: y0 + r * (LABEL + h + GAP) + LABEL, w, h }
        })
        .collect()
}

/// Every monitor's cards.
pub fn cards(wm: &Wm) -> Vec<Card> {
    let mut v = Vec::new();
    for (i, s) in wm.screens.iter().enumerate() {
        let Some(k) = crate::screens::strip_of_screen(wm, i) else { continue };
        let row = wm.ws.row(k);
        let (w, h) = crate::screens::size_of(&s.output);
        let view = wm.ws.strips[k].view;
        for (ws, rect) in row.iter().zip(grid((w as f64, h as f64), view, row.len())) {
            v.push(Card { ws: *ws, screen: i, rect });
        }
    }
    v
}

/// A card's workspace in the world and the scale world → card.
fn frame(wm: &Wm, c: &Card) -> Option<(Rect, f64)> {
    let b = wm.ws.get(c.ws)?.bounds();
    (b.w > 0.0).then(|| (b, c.rect.w / b.w))
}

/// World point → output point on card `c`.
pub fn to_card(b: &Rect, k: f64, c: &Card, p: Point<f64, Logical>) -> Point<f64, Logical> {
    Point::from((c.rect.x + (p.x - b.x) * k, c.rect.y + (p.y - b.y) * k))
}

fn from_card(b: &Rect, k: f64, c: &Card, p: Point<f64, Logical>) -> Point<f64, Logical> {
    Point::from((b.x + (p.x - c.rect.x) / k, b.y + (p.y - c.rect.y) / k))
}

/// The card under an output point of screen `screen` (its label counts).
fn card_at(cards: &[Card], screen: usize, p: Point<f64, Logical>) -> Option<Card> {
    cards.iter().copied().find(|c| {
        c.screen == screen && p.x >= c.rect.x && p.x < c.rect.x + c.rect.w && p.y >= c.rect.y - LABEL && p.y < c.rect.y + c.rect.h
    })
}

/// Windows of a workspace, front first.
pub fn windows_of(wm: &Wm, ws: u32) -> Vec<smithay::desktop::Window> {
    wm.space
        .elements()
        .rev()
        .filter(|w| wm.win_by_window(w).is_some_and(|x| x.placed && wm.ws.id_of(x.id) == Some(ws)))
        .cloned()
        .collect()
}

/// The window under an output point of card `c` (topmost first).
fn window_at(wm: &Wm, c: &Card, p: Point<f64, Logical>) -> Option<u32> {
    let (b, k) = frame(wm, c)?;
    if !c.rect.contains((p.x, p.y)) {
        return None;
    }
    let world = from_card(&b, k, c, p);
    windows_of(wm, c.ws).iter().find_map(|window| {
        let w = wm.win_by_window(window)?;
        let mut g = wm.space.element_geometry(window)?.to_f64();
        let hh = wm.header_space(w) as f64;
        g.loc.y -= hh;
        g.size.h += hh;
        g.contains(world).then_some(w.id)
    })
}

/// Whether the map shows window `window` on screen `screen` (frame callbacks).
pub fn shows(wm: &Wm, screen: usize, window: &smithay::desktop::Window) -> bool {
    let Some(w) = wm.win_by_window(window) else { return false };
    if wm.map.as_ref().and_then(|m| m.drag.as_ref()).is_some_and(|d| d.moved && d.win == Some(w.id)) {
        return wm.active_screen() == Some(screen);
    }
    wm.ws.id_of(w.id).and_then(|ws| crate::screens::screen_of_ws(wm, ws)) == Some(screen)
}

/// The world point under the pointer on the map (query_pointer).
pub fn pointer_world(wm: &Wm) -> Option<Point<f64, Logical>> {
    let i = wm.active_screen()?;
    let c = card_at(&cards(wm), i, wm.pointer_screen)?;
    let (b, k) = frame(wm, &c)?;
    Some(from_card(&b, k, &c, wm.pointer_screen))
}

/// 0 close, 1 open, 2 toggle.
pub fn request(wm: &mut Wm, state: u32) {
    let open = match state {
        0 => false,
        1 => true,
        _ => wm.map.is_none(),
    };
    if open == wm.map.is_some() {
        return;
    }
    if open && wm.lock.locked {
        // Nothing opens behind the lock (it would be waiting after the unlock).
        return;
    }
    if !open {
        return land(wm, None);
    }
    // A window carried with the pointer lands where it is (the map takes the release).
    crate::grab::end(wm);
    // A camera on its way lands now: the map never moves them.
    if wm.camera.flying() {
        let t = wm.camera.target();
        wm.jump(t);
    }
    wm.map = Some(MapState { selected: wm.ws_now, drag: None, plates: Default::default(), sent: Vec::new() });
    // Pointer focus leaves the windows: they are pictures now.
    let pointer = wm.seat.get_pointer().expect("seat pointer");
    let loc = pointer.current_location();
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    let time = wm.start.elapsed().as_millis() as u32;
    pointer.motion(wm, None, &smithay::input::pointer::MotionEvent { location: loc, serial, time });
    pointer.frame(wm);
    hover(wm);
    crate::proto::map_state(wm, true);
    send(wm);
    wm.schedule_redraw();
}

/// Closes the map; with a window: its monitor shows its workspace and it takes the focus.
pub fn land(wm: &mut Wm, win: Option<u32>) {
    if wm.map.take().is_none() {
        return;
    }
    crate::proto::map_state(wm, false);
    if let Some(id) = win.filter(|w| wm.win(*w).is_some()) {
        if let Some(ws) = wm.ws.id_of(id) {
            wm.show_ws(ws);
        }
        wm.focus_id(id);
        crate::screens::follow_focus(wm, id);
    }
    pointer_back(wm);
    wm.schedule_redraw();
}

/// Closes the map showing workspace `ws` on its monitor.
fn go(wm: &mut Wm, ws: u32) {
    if wm.map.take().is_none() {
        return;
    }
    crate::proto::map_state(wm, false);
    wm.show_ws(ws);
    pointer_back(wm);
    wm.schedule_redraw();
}

/// The pointer is over windows again: the one under it hears it.
fn pointer_back(wm: &mut Wm) {
    let screen = wm.pointer_screen;
    crate::input::pointer_to(wm, screen, wm.start.elapsed().as_millis() as u32);
}

/// The selection follows the pointer over the cards.
fn hover(wm: &mut Wm) {
    let Some(i) = wm.active_screen() else { return };
    let Some(c) = card_at(&cards(wm), i, wm.pointer_screen) else { return };
    if let Some(m) = wm.map.as_mut() {
        m.selected = Some(c.ws);
    }
}

pub fn pointer(wm: &mut Wm, _screen: Point<f64, Logical>) {
    let at = crate::screens::pointer_global(wm);
    if let Some(d) = wm.map.as_mut().and_then(|m| m.drag.as_mut()) {
        if (at - d.start).x.hypot((at - d.start).y) > CLICK {
            d.moved = true;
        }
    }
    hover(wm);
    send(wm);
    wm.schedule_redraw();
}

pub fn button(wm: &mut Wm, button: u32, state: ButtonState) {
    if button != BTN_LEFT {
        return;
    }
    let Some(i) = wm.active_screen() else { return };
    let p = wm.pointer_screen;
    let cs = cards(wm);
    let card = card_at(&cs, i, p);
    match state {
        ButtonState::Pressed => {
            let win = card.as_ref().and_then(|c| window_at(wm, c, p));
            let (mut off, mut k) = (Point::default(), 1.0);
            if let (Some(w), Some(c)) = (win, card.as_ref()) {
                if let (Some((b, kk)), Some(window)) = (frame(wm, c), wm.win(w).map(|x| x.window.clone())) {
                    if let Some(loc) = wm.space.element_location(&window) {
                        let tl = to_card(&b, kk, c, (loc - window.geometry().loc).to_f64());
                        off = tl - p;
                        k = kk;
                    }
                }
            }
            let start = crate::screens::pointer_global(wm);
            if let Some(m) = wm.map.as_mut() {
                m.drag = Some(Drag { win, start, moved: false, off, k });
            }
        }
        ButtonState::Released => {
            let Some(d) = wm.map.as_mut().and_then(|m| m.drag.take()) else { return };
            match (d.win, d.moved, card) {
                (Some(w), false, _) => land(wm, Some(w)),
                (Some(w), true, Some(c)) => drop_window(wm, w, &c, p),
                (Some(_), true, None) => {}
                (None, false, Some(c)) => go(wm, c.ws),
                // A click beside the cards closes the map.
                (None, false, None) => land(wm, None),
                (None, true, _) => {}
            }
            send(wm);
            wm.schedule_redraw();
        }
    }
}

/// A window let go on card `c` at output point `p`: onto that workspace (over a tile: its place).
fn drop_window(wm: &mut Wm, win: u32, c: &Card, p: Point<f64, Logical>) {
    let Some((b, k)) = frame(wm, c) else { return };
    let world = from_card(&b, k, c, p);
    let old = wm.ws.id_of(win);
    if wm.win(win).is_some_and(|w| w.floating) {
        if old != Some(c.ws) {
            wm.move_to_ws(win, c.ws, false);
        }
    } else {
        wm.ws.drop_at(win, c.ws, (world.x, world.y));
        if old != Some(c.ws) {
            wm.windows_dirty.insert(win);
            wm.ws_dirty = true;
        }
    }
    wm.relayout();
}

pub fn axis(_wm: &mut Wm, _frame: &AxisFrame) {}

/// The card one step in direction (dx, dy) from the selected one: within its grid, else on the
/// monitor that way (same row or column, its near edge).
fn step(wm: &Wm, d: (i32, i32)) -> Option<u32> {
    let cs = cards(wm);
    let sel = wm.map.as_ref()?.selected;
    let cur = sel.and_then(|s| cs.iter().position(|c| c.ws == s)).or_else(|| (!cs.is_empty()).then_some(0))?;
    let c = cs[cur];
    let mine: Vec<&Card> = cs.iter().filter(|x| x.screen == c.screen).collect();
    let j = mine.iter().position(|x| x.ws == c.ws)?;
    let (col, row) = ((j % COLS) as i32, (j / COLS) as i32);
    let rows = mine.len().div_ceil(COLS) as i32;
    let (nc, nr) = (col + d.0, row + d.1);
    if (0..COLS as i32).contains(&nc) && (0..rows).contains(&nr) {
        let k = (nr * COLS as i32 + nc) as usize;
        return Some(mine.get(k.min(mine.len() - 1))?.ws);
    }
    // The next monitor that way: nearest by the centres of the screen layout.
    let (rects, _) = crate::screens::layout(wm);
    let here = rects.get(c.screen)?.to_f64();
    let (hx, hy) = (here.loc.x + here.size.w / 2.0, here.loc.y + here.size.h / 2.0);
    let next = (0..wm.screens.len())
        .filter(|&i| i != c.screen)
        .filter_map(|i| {
            let r = rects.get(i)?.to_f64();
            let (vx, vy) = (r.loc.x + r.size.w / 2.0 - hx, r.loc.y + r.size.h / 2.0 - hy);
            let along = vx * d.0 as f64 + vy * d.1 as f64;
            (along > 0.0).then(|| (along + (vx * d.1 as f64 - vy * d.0 as f64).abs() * 2.0, i))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))?
        .1;
    let theirs: Vec<&Card> = cs.iter().filter(|x| x.screen == next).collect();
    let trows = theirs.len().div_ceil(COLS) as i32;
    let (tc, tr) = match d {
        (1, 0) => (0, row.min(trows - 1)),
        (-1, 0) => (COLS as i32 - 1, row.min(trows - 1)),
        (0, 1) => (col, 0),
        _ => (col, trows - 1),
    };
    let k = (tr * COLS as i32 + tc) as usize;
    Some(theirs.get(k.min(theirs.len().checked_sub(1)?))?.ws)
}

pub fn key(wm: &mut Wm, sym: u32) {
    if wm.map.is_none() {
        return;
    }
    let dir = match sym {
        keysyms::KEY_Left | keysyms::KEY_h => Some((-1, 0)),
        keysyms::KEY_Right | keysyms::KEY_l => Some((1, 0)),
        keysyms::KEY_Up | keysyms::KEY_k => Some((0, -1)),
        keysyms::KEY_Down | keysyms::KEY_j => Some((0, 1)),
        _ => None,
    };
    if let Some(d) = dir {
        if let Some(ws) = step(wm, d) {
            if let Some(m) = wm.map.as_mut() {
                m.selected = Some(ws);
            }
            send(wm);
            wm.schedule_redraw();
        }
        return;
    }
    match sym {
        keysyms::KEY_Escape | keysyms::KEY_asciicircum | keysyms::KEY_grave | keysyms::KEY_dead_circumflex
        | keysyms::KEY_dead_grave => land(wm, None),
        keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space => {
            match wm.map.as_ref().and_then(|m| m.selected) {
                Some(ws) => go(wm, ws),
                None => land(wm, None),
            }
        }
        s if (keysyms::KEY_1..=keysyms::KEY_9).contains(&s) => {
            let slot = s - keysyms::KEY_1 + 1;
            let cs = cards(wm);
            let Some(i) = wm.active_screen() else { return };
            if let Some(c) = cs.iter().filter(|c| c.screen == i).nth(slot as usize - 1) {
                go(wm, c.ws);
            }
        }
        _ => {}
    }
}

/// Tells the clients the cards (map_card + done) when they changed.
pub fn send(wm: &mut Wm) {
    let Some(m) = wm.map.as_ref() else { return };
    let drop = m.drag.as_ref().filter(|d| d.moved && d.win.is_some()).and_then(|_| {
        let i = wm.active_screen()?;
        card_at(&cards(wm), i, wm.pointer_screen).map(|c| c.ws)
    });
    let selected = m.selected;
    let now: Vec<(String, u32, [i32; 4], u32)> = cards(wm)
        .iter()
        .map(|c| {
            let mut f = 0;
            if selected == Some(c.ws) {
                f |= SELECTED;
            }
            if crate::screens::shown(wm, c.ws) {
                f |= SHOWN;
            }
            if drop == Some(c.ws) {
                f |= DROP;
            }
            let r = c.rect;
            (wm.screens[c.screen].output.name(), c.ws, [r.x as i32, r.y as i32, r.w as i32, r.h as i32], f)
        })
        .collect();
    if wm.map.as_ref().is_some_and(|m| m.sent == now) {
        return;
    }
    crate::proto::map_cards(wm, &now);
    if let Some(m) = wm.map.as_mut() {
        m.sent = now;
    }
}

/// Whether a client draws the cards (luneod bound): else luneo-wm draws plain plates.
pub fn drawn_by_client(wm: &Wm) -> bool {
    wm.proto.clients.iter().any(|c| c.luneod)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_by_three_fits_and_keeps_the_aspect() {
        let r = grid((3440.0, 1440.0), (3440, 1440), 9);
        assert_eq!(r.len(), 9);
        let last = r[8];
        assert!(last.x + last.w <= 3440.0 - MARGIN + 1.0 && last.y + last.h <= 1440.0 - MARGIN + 1.0, "{last:?}");
        assert!(r[0].y - LABEL >= MARGIN - 1.0);
        for c in &r {
            assert!((c.w / c.h - 3440.0 / 1440.0).abs() < 0.02, "{c:?}");
        }
        // Rows and columns line up.
        assert_eq!(r[0].y, r[2].y);
        assert_eq!(r[0].x, r[3].x);
        assert!(r[1].x >= r[0].x + r[0].w + GAP - 0.5);
    }

    #[test]
    fn guests_add_a_row() {
        let r = grid((1600.0, 900.0), (1600, 900), 11);
        assert_eq!(r.len(), 11);
        assert!(r[9].y > r[6].y);
        assert!(r[10].y + r[10].h <= 900.0);
    }

    #[test]
    fn nothing_for_nothing() {
        assert!(grid((1600.0, 900.0), (0, 0), 9).is_empty());
        assert!(grid((1600.0, 900.0), (1600, 900), 0).is_empty());
    }
}
