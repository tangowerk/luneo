//! Headers that show on hover (`[look] header = "hover"`, SPEC 2026-12-17): a window's header
//! lies over its top and is hidden; touching the window's top edge (`header_zone` px) shows it
//! for `header_hold_ms` at least, and as long as the pointer stays on it (or on a top layer such
//! as luneod's drop-down under it). Only the window under the pointer shows its header.

use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point};

use crate::state::Wm;

#[derive(Debug, Clone, Copy)]
pub struct Reveal {
    pub win: u32,
    pub until: Instant,
    /// The pointer is on the header (or on what opened from it).
    pub over: bool,
}

#[derive(Default)]
pub struct Hover {
    pub shown: Option<Reveal>,
    timer: Option<calloop::RegistrationToken>,
}

impl Wm {
    /// Headers lie over their window and show on hover.
    pub fn header_hover(&self) -> bool {
        self.conf.cur.look.header == "hover"
    }

    /// The header of window `id` is shown now (always in "always" mode).
    pub fn header_shown(&self, id: u32) -> bool {
        !self.header_hover() || self.hdr.shown.is_some_and(|r| r.win == id)
    }
}

/// The window whose top edge is at `pos`: the topmost window there that has a header.
fn edge_window(wm: &Wm, pos: Point<f64, Logical>) -> Option<u32> {
    let zone = wm.conf.cur.look.header_zone.max(1) as f64;
    wm.space.elements().rev().find_map(|e| {
        let g = wm.space.element_geometry(e)?.to_f64();
        if !g.contains(pos) {
            return None;
        }
        // The topmost window under the pointer decides; one lower down never shows through.
        let w = wm.win_by_window(e)?;
        Some((pos.y < g.loc.y + zone && wm.header_full(w) > 0).then_some(w.id))
    })?
}

/// The pointer is on a top or overlay layer surface (luneod's drop-down, a menu).
fn on_top_layer(wm: &Wm, pos: Point<f64, Logical>) -> bool {
    let Some(output) = wm.output.as_ref() else { return false };
    let Some(out) = wm.space.output_geometry(output) else { return false };
    let map = smithay::desktop::layer_map_for_output(output);
    [smithay::wayland::shell::wlr_layer::Layer::Top, smithay::wayland::shell::wlr_layer::Layer::Overlay]
        .into_iter()
        .any(|l| crate::layers::under(&map, l, pos - out.loc.to_f64(), &wm.mapped_layers).is_some())
}

/// The pointer moved to `pos` (global): shows, keeps or lets go of a header. Before the pointer's
/// focus is found, so a header that appears takes the pointer at once.
pub fn pointer(wm: &mut Wm, pos: Point<f64, Logical>) {
    if !wm.header_hover() {
        if wm.hdr.shown.take().is_some() {
            changed(wm);
        }
        return;
    }
    let hold = Duration::from_millis(wm.conf.cur.look.header_hold_ms as u64);
    let now = Instant::now();
    let before = wm.hdr.shown.map(|r| r.win);
    if let Some(id) = edge_window(wm, pos) {
        let keep = wm.hdr.shown.filter(|r| r.win == id).map_or(now, |r| r.until);
        wm.hdr.shown = Some(Reveal { win: id, until: keep.max(now + hold), over: true });
    } else if let Some(r) = wm.hdr.shown {
        let on_bar = wm.header_of(r.win).is_some_and(|(_, rect)| rect.to_f64().contains(pos));
        let over = on_bar || (r.over && on_top_layer(wm, pos));
        wm.hdr.shown = Some(Reveal { over, ..r });
        if !over && now >= r.until {
            wm.hdr.shown = None;
        }
    }
    if wm.hdr.shown.map(|r| r.win) != before {
        changed(wm);
    }
    arm(wm);
}

/// A timer for the moment the shown header may go (while the pointer isn't on it).
fn arm(wm: &mut Wm) {
    if let Some(t) = wm.hdr.timer.take() {
        wm.handle.remove(t);
    }
    let Some(r) = wm.hdr.shown.filter(|r| !r.over) else { return };
    let wait = r.until.saturating_duration_since(Instant::now()) + Duration::from_millis(5);
    let t = wm.handle.insert_source(Timer::from_duration(wait), |_, _, wm| {
        wm.hdr.timer = None;
        if wm.hdr.shown.is_some_and(|r| !r.over && Instant::now() >= r.until) {
            wm.hdr.shown = None;
            changed(wm);
            // What lay under the header gets the pointer again.
            let time = wm.start.elapsed().as_millis() as u32;
            crate::input::pointer_to(wm, wm.pointer_screen, time);
        }
        TimeoutAction::Drop
    });
    wm.hdr.timer = t.ok();
}

fn changed(wm: &mut Wm) {
    wm.schedule_redraw();
}

/// A window went away or the mode changed: forget its header.
pub fn forget(wm: &mut Wm, id: u32) {
    if wm.hdr.shown.is_some_and(|r| r.win == id) {
        wm.hdr.shown = None;
        changed(wm);
    }
}
