//! Window headers shown on demand (`[look] header = "hidden"`, SPEC 2026-12-17, mockup
//! r7-header-handle A): a window's header lies over its top and is hidden. A small grip at the
//! middle of each window's top shows that window's header on a click; show_headers (v22, luneod's
//! Super+H) shows the headers of every window. A shown header stays until show_headers hides it
//! (its hide button, Super+H again), Esc, or a click anywhere but on a header (or on what opened
//! from it, such as luneod's drop-down).

use std::collections::HashMap;

use smithay::backend::input::ButtonState;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::utils::CommitCounter;
use smithay::utils::{Logical, Physical, Point, Rectangle, Size};

use crate::state::Wm;

/// The grip's click area (logical px), centred on the window's top.
const HIT: (i32, i32) = (72, 16);
/// The pill drawn in it: width, width under the pointer, height, distance from the top.
const PILL_W: i32 = 34;
const PILL_HOT_W: i32 = 46;
const PILL_H: i32 = 4;
const PILL_Y: i32 = 6;
/// The paper colour of the headers (I1) and the outline that keeps the pill visible on light content.
const PAPER: [f32; 3] = [0xe9 as f32 / 255.0, 0xe3 as f32 / 255.0, 0xd6 as f32 / 255.0];
const OUTLINE_ALPHA: f32 = 0.35;
const BTN_LEFT: u32 = 0x110;

#[derive(Default)]
pub struct Headers {
    /// Every window shows its header (show_headers window 0).
    pub all: bool,
    /// This window shows its header (its grip, or show_headers with its id).
    pub one: Option<u32>,
    /// The window whose grip has the pointer.
    hot: Option<u32>,
    /// A button whose press the grip took: its release goes nowhere either.
    eat: Option<u32>,
    /// Render element ids of each window's grip.
    ids: HashMap<u32, Vec<Id>>,
}

impl Wm {
    /// Headers lie over their window and show on demand ("hidden"); "always" puts them above it.
    pub fn header_over(&self) -> bool {
        self.conf.cur.look.header != "always"
    }

    /// The header of window `id` is shown now (always in "always" mode, on every window but the
    /// focused one in "unfocused" mode).
    pub fn header_shown(&self, id: u32) -> bool {
        !self.header_over()
            || self.hdr.all
            || self.hdr.one == Some(id)
            || (self.conf.cur.look.header == "unfocused" && self.focused != Some(id))
    }
}

/// Some header is shown on demand.
pub fn open(wm: &Wm) -> bool {
    wm.header_over() && (wm.hdr.all || wm.hdr.one.is_some())
}

/// show_headers (v22): `window` 0 means every window; `state` 0 hide, 1 show, 2 toggle.
pub fn set(wm: &mut Wm, window: u32, state: u32) {
    let h = &mut wm.hdr;
    let before = (h.all, h.one);
    let shown = if window == 0 { h.all || h.one.is_some() } else { h.all || h.one == Some(window) };
    let show = match state {
        0 => false,
        1 => true,
        _ => !shown,
    };
    match (window, show) {
        (0, true) => (h.all, h.one) = (true, None),
        (_, true) => h.one = Some(window),
        // Hiding one while all show hides all: the set has no holes.
        (0, false) => (h.all, h.one) = (false, None),
        (_, false) if h.all || h.one == Some(window) => (h.all, h.one) = (false, None),
        _ => {}
    }
    if (h.all, h.one) != before {
        changed(wm);
    }
}

/// The header set changed: redraw, and what lies under the pointer now gets it.
fn changed(wm: &mut Wm) {
    wm.hdr.hot = None;
    wm.schedule_redraw();
    let time = wm.start.elapsed().as_millis() as u32;
    crate::input::pointer_to(wm, wm.pointer_screen, time);
}

/// A window's grip click area in the world, when it has one now.
fn grip_rect(wm: &Wm, w: &crate::world::Win) -> Option<Rectangle<i32, Logical>> {
    if !wm.header_over() || wm.header_shown(w.id) || wm.header_full(w) <= 0 {
        return None;
    }
    let g = wm.space.element_geometry(&w.window)?;
    let (hw, hh) = (HIT.0.min(g.size.w), HIT.1.min(g.size.h));
    Some(Rectangle::new((g.loc.x + (g.size.w - hw) / 2, g.loc.y).into(), (hw, hh).into()))
}

/// The window whose grip is at `pos`: only the topmost window there counts.
fn grip_at(wm: &Wm, pos: Point<f64, Logical>) -> Option<u32> {
    wm.space.elements().rev().find_map(|e| {
        let g = wm.space.element_geometry(e)?;
        if !g.to_f64().contains(pos) {
            return None;
        }
        let w = wm.win_by_window(e)?;
        Some(grip_rect(wm, w).filter(|r| r.to_f64().contains(pos)).map(|_| w.id))
    })?
}

/// The pointer is on a top or overlay layer surface (luneod's drop-down, a menu).
pub(crate) fn on_top_layer(wm: &Wm, pos: Point<f64, Logical>) -> bool {
    let Some(output) = wm.output.as_ref() else { return false };
    let Some(out) = wm.space.output_geometry(output) else { return false };
    let map = smithay::desktop::layer_map_for_output(output);
    [smithay::wayland::shell::wlr_layer::Layer::Top, smithay::wayland::shell::wlr_layer::Layer::Overlay]
        .into_iter()
        .any(|l| crate::layers::under(&map, l, pos - out.loc.to_f64(), &wm.mapped_layers).is_some())
}

/// The pointer moved to `pos` (global): a grip under it grows.
pub fn pointer(wm: &mut Wm, pos: Point<f64, Logical>) {
    let hot = grip_at(wm, pos);
    if hot != wm.hdr.hot {
        wm.hdr.hot = hot;
        wm.schedule_redraw();
    }
}

/// A button went down or up at `pos` (global). True when it is the grip's: the window shows its
/// header (the caller gives it the keyboard), the app hears nothing. A press elsewhere than on a shown header
/// (or a top layer) hides the shown headers and goes on to what it hit.
pub fn button(wm: &mut Wm, button: u32, state: ButtonState, pos: Point<f64, Logical>) -> bool {
    if state == ButtonState::Released {
        return wm.hdr.eat.take_if(|b| *b == button).is_some();
    }
    if !wm.header_over() {
        return false;
    }
    if button == BTN_LEFT
        && let Some(id) = grip_at(wm, pos)
    {
        wm.hdr.eat = Some(button);
        set(wm, id, 1);
        return true;
    }
    if open(wm) {
        let on_header = wm.wins.iter().any(|w| {
            wm.header_shown(w.id) && wm.header_of(w.id).is_some_and(|(_, r)| r.to_f64().contains(pos))
        });
        if !on_header && !on_top_layer(wm, pos) {
            set(wm, 0, 0);
        }
    }
    false
}

/// A window went away: forget its header and grip.
pub fn forget(wm: &mut Wm, id: u32) {
    wm.hdr.ids.remove(&id);
    if wm.hdr.hot == Some(id) {
        wm.hdr.hot = None;
    }
    if wm.hdr.one == Some(id) {
        wm.hdr.one = None;
        wm.schedule_redraw();
    }
}

/// `[look] header` changed: nothing stays shown on demand.
pub fn mode_changed(wm: &mut Wm) {
    if wm.hdr.all || wm.hdr.one.is_some() {
        (wm.hdr.all, wm.hdr.one) = (false, None);
        changed(wm);
    }
}

/// The grip of `window` on an output at `out_loc` (scale `os`), front to back: a pill with
/// rounded ends in paper colour, faint, stronger on the focused window, wider and solid under
/// the pointer, ringed by a thin dark line.
pub fn grip_elements(
    wm: &mut Wm,
    window: &smithay::desktop::Window,
    out_loc: Point<i32, Logical>,
    os: f64,
) -> Vec<SolidColorRenderElement> {
    let Some(w) = wm.win_by_window(window) else { return Vec::new() };
    let id = w.id;
    let Some(hit) = grip_rect(wm, w) else { return Vec::new() };
    let hot = wm.hdr.hot == Some(id);
    let (pw, alpha) = if hot {
        (PILL_HOT_W, 0.95)
    } else if wm.focused == Some(id) {
        (PILL_W, 0.6)
    } else {
        (PILL_W, 0.38)
    };
    let pw = pw.min(hit.size.w - 2);
    if pw <= 2 {
        return Vec::new();
    }
    let x = hit.loc.x + (hit.size.w - pw) / 2 - out_loc.x;
    let y = hit.loc.y + PILL_Y.min(hit.size.h - PILL_H - 1).max(1) - out_loc.y;
    let r = |x: i32, y: i32, w: i32, h: i32| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
    let pill = [r(x + 1, y, pw - 2, 1), r(x, y + 1, pw, PILL_H - 2), r(x + 1, y + PILL_H - 1, pw - 2, 1)];
    let ring = [
        r(x + 1, y - 1, pw - 2, 1),
        r(x + 1, y + PILL_H, pw - 2, 1),
        r(x - 1, y + 1, 1, PILL_H - 2),
        r(x + pw, y + 1, 1, PILL_H - 2),
        // The rounded ends' corners.
        r(x, y, 1, 1),
        r(x + pw - 1, y, 1, 1),
        r(x, y + PILL_H - 1, 1, 1),
        r(x + pw - 1, y + PILL_H - 1, 1, 1),
    ];
    let ids = wm.hdr.ids.entry(id).or_insert_with(|| (0..pill.len() + ring.len()).map(|_| Id::new()).collect());
    // The look's state is the commit: a change of colour damages the grip.
    let commit = CommitCounter::from((hot as usize) * 2 + (wm.focused == Some(id)) as usize);
    let pm = |c: [f32; 3], a: f32| [c[0] * a, c[1] * a, c[2] * a, a];
    let phys = |r: Rectangle<i32, Logical>| -> Rectangle<i32, Physical> {
        let loc: Point<i32, Physical> = r.loc.to_f64().to_physical(os).to_i32_round();
        let end: Point<i32, Physical> = (r.loc + Point::from((r.size.w, r.size.h))).to_f64().to_physical(os).to_i32_round();
        Rectangle::new(loc, Size::from((end.x - loc.x, end.y - loc.y)))
    };
    let mut out = Vec::with_capacity(ids.len());
    for (i, rect) in pill.iter().enumerate() {
        out.push(SolidColorRenderElement::new(ids[i].clone(), phys(*rect), commit, pm(PAPER, alpha), Kind::Unspecified));
    }
    for (i, rect) in ring.iter().enumerate() {
        let a = if i >= 4 { OUTLINE_ALPHA / 2.0 } else { OUTLINE_ALPHA };
        out.push(SolidColorRenderElement::new(ids[pill.len() + i].clone(), phys(*rect), commit, pm([0.0; 3], a), Kind::Unspecified));
    }
    out
}
