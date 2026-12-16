//! Several outputs (W5, SPEC 2026-12-15): every monitor has a strip of the world of its own
//! (isles.rs `Strip`) and its camera never leaves it; an island lies on its monitor's strip only.
//!
//! `Wm::output` and `Wm::camera` stay what they were in W1–W4: the output the pointer is on and
//! its camera; flights, the map and fullscreen happen there. Every other output keeps its own
//! camera parked here, resting on an island of its strip. Moving the pointer onto another output
//! swaps the cameras. Keys and new windows act on `Wm::active_key`, the monitor of the focused
//! window (or the one clicked or switched to last): `to_active` makes that output `Wm::output`
//! first (the pointer goes along). Focusing a window on another monitor's strip makes that
//! monitor the active one.
//!
//! Outputs sit in the screen layout where their `[[output]]` position puts them (W8), the others
//! side by side left to right in the order they came; the pointer crosses between them there. In
//! the world they lie wherever their camera looks.

use std::time::Duration;

use smithay::desktop::layer_map_for_output;
use smithay::desktop::utils::send_frames_surface_tree;
use smithay::input::pointer::CursorImageStatus;
use smithay::output::Output;
use smithay::utils::{Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::camera::{Camera, View};
use crate::state::Wm;

pub struct Screen {
    pub output: Output,
    /// The camera while this output isn't the active one (the active one's lives in `Wm::camera`).
    pub camera: Camera,
    /// The island this camera rests on (the active one's: `Wm::island_now`); None: its strip
    /// has no island (yet).
    pub island: Option<u32>,
}

impl Wm {
    /// Index of the active output in `screens`.
    pub fn active_screen(&self) -> Option<usize> {
        let out = self.output.as_ref()?;
        self.screens.iter().position(|s| &s.output == out)
    }
}

/// Size of an output in logical pixels.
pub fn size_of(output: &Output) -> (i32, i32) {
    let Some(mode) = output.current_mode() else { return (0, 0) };
    let scale = output.current_scale().fractional_scale();
    let size = output.current_transform().transform_size(mode.size).to_f64().to_logical(scale);
    (size.w.round() as i32, size.h.round() as i32)
}

/// The key islands know a monitor by (`Island::home`): `desc:make model serial` when the
/// monitor has a serial number, else its connector.
pub fn key_of(output: &Output) -> String {
    let p = output.physical_properties();
    let serial = output.user_data().get::<Serial>().map_or("", |s| s.0.as_str());
    if serial.is_empty() { output.name() } else { format!("desc:{}", luneo_wmconf::description(&p.make, &p.model, serial)) }
}

/// The screen of a monitor key.
pub fn screen_of_key(wm: &Wm, key: &str) -> Option<usize> {
    wm.screens.iter().position(|s| key_of(&s.output) == key)
}

/// The strip output `i` shows.
fn strip_of_screen(wm: &Wm, i: usize) -> Option<usize> {
    wm.isles.strip_index(&key_of(&wm.screens.get(i)?.output))
}

/// The screen that shows island `id` (its home's, else the fallback's: a guest).
pub fn screen_of_island(wm: &Wm, id: u32) -> Option<usize> {
    let k = wm.isles.strip_of(id)?;
    screen_of_key(wm, &wm.isles.strips.get(k)?.key)
}

/// The strip of the output the pointer is on (`Wm::output`).
pub fn active_screen_strip(wm: &Wm) -> Option<usize> {
    strip_of_screen(wm, wm.active_screen()?)
}

/// The screen keys and new windows act on.
pub fn active_key_screen(wm: &Wm) -> Option<usize> {
    screen_of_key(wm, &wm.active_key).or_else(|| wm.active_screen())
}

/// Keys and new windows act on the active monitor: it becomes `Wm::output` (the pointer goes to
/// its middle) when the pointer is on another one.
pub fn to_active(wm: &mut Wm) {
    let Some(i) = screen_of_key(wm, &wm.active_key) else { return };
    if Some(i) != wm.active_screen() {
        activate(wm, i);
        warp_center(wm);
    }
}

/// The monitor under the pointer was clicked: it is the active one now.
pub fn clicked(wm: &mut Wm) {
    if let Some(o) = &wm.output {
        wm.active_key = key_of(o);
        wm.isles.home_now = wm.active_key.clone();
    }
}

/// Makes the monitor of screen `i` the active one (keys, new windows).
fn set_active(wm: &mut Wm, i: usize) {
    if let Some(s) = wm.screens.get(i) {
        wm.active_key = key_of(&s.output);
        wm.isles.home_now = wm.active_key.clone();
    }
}

/// A monitor's serial number (EDID), kept on its Output for `desc:` matching (W8).
struct Serial(String);

pub fn set_serial(output: &Output, serial: &str) {
    output.user_data().insert_if_missing(|| Serial(serial.to_string()));
}

/// The `[[output]]` entry of an output (connector name first, else `desc:` make model serial).
pub fn output_conf<'a>(wm: &'a Wm, output: &Output) -> Option<&'a luneo_wmconf::Output> {
    let p = output.physical_properties();
    let serial = output.user_data().get::<Serial>().map_or("", |s| s.0.as_str());
    wm.conf.cur.output_for(&output.name(), &p.make, &p.model, serial)
}

/// Whether `[[output]]` selector `sel` (connector or desc:…) names this output.
pub fn output_named(output: &Output, sel: &str) -> bool {
    let p = output.physical_properties();
    let serial = output.user_data().get::<Serial>().map_or("", |s| s.0.as_str());
    luneo_wmconf::output_matches(sel, &output.name(), &p.make, &p.model, serial)
}

/// Each output's rectangle in the screen layout (logical px, screen order) and the rectangle
/// around all of them (W8: `[[output]]` position; outputs without one follow left to right).
pub fn layout(wm: &Wm) -> (Vec<Rectangle<i32, Logical>>, Rectangle<i32, Logical>) {
    let items: Vec<((i32, i32), Option<(i32, i32)>)> = wm
        .screens
        .iter()
        .map(|s| (size_of(&s.output), output_conf(wm, &s.output).and_then(|o| o.position).map(|p| (p.x, p.y))))
        .collect();
    layout_in(&items)
}

/// `layout` over (size, configured position): positioned outputs where they are put, the others
/// in order right of the rightmost edge so far, top at 0.
fn layout_in(items: &[((i32, i32), Option<(i32, i32)>)]) -> (Vec<Rectangle<i32, Logical>>, Rectangle<i32, Logical>) {
    let mut right = items.iter().filter_map(|((w, _), p)| p.map(|p| p.0 + w)).max().unwrap_or(0);
    let rects: Vec<Rectangle<i32, Logical>> = items
        .iter()
        .map(|&((w, h), p)| {
            let at = p.unwrap_or_else(|| {
                let at = (right, 0);
                right += w;
                at
            });
            Rectangle::new(at.into(), (w, h).into())
        })
        .collect();
    let bbox = rects.iter().copied().reduce(|a, b| a.merge(b)).unwrap_or_default();
    (rects, bbox)
}

/// Left edge of each output in the nested host window: side by side in screen order (the split
/// test bed draws them there, whatever the screen layout says).
pub fn window_lefts(wm: &Wm) -> (Vec<i32>, (i32, i32)) {
    let mut x = 0;
    let mut lefts = Vec::new();
    let mut h = 0;
    for s in &wm.screens {
        lefts.push(x);
        let (w, sh) = size_of(&s.output);
        x += w;
        h = h.max(sh);
    }
    (lefts, (x, h))
}

/// A point of the nested host window (`at` maps the window's size to it) in the screen layout.
pub fn window_point(wm: &Wm, at: impl Fn((i32, i32)) -> Point<f64, Logical>) -> Point<f64, Logical> {
    let (lefts, size) = window_lefts(wm);
    let p = at(size);
    let i = lefts.iter().rposition(|l| p.x >= *l as f64).unwrap_or(0);
    let (rects, _) = layout(wm);
    match rects.get(i) {
        Some(r) => p - Point::from((lefts[i] as f64, 0.0)) + r.loc.to_f64(),
        None => p,
    }
}

/// The output under a point of the screen layout and the point relative to it.
pub fn locate(wm: &Wm, p: Point<f64, Logical>) -> Option<(usize, Point<f64, Logical>)> {
    let (rects, _) = layout(wm);
    locate_in(&rects, p)
}

/// `locate` over the outputs' rectangles.
fn locate_in(rects: &[Rectangle<i32, Logical>], p: Point<f64, Logical>) -> Option<(usize, Point<f64, Logical>)> {
    let mut best = None;
    for (i, r) in rects.iter().enumerate() {
        let r = r.to_f64();
        if r.contains(p) {
            return Some((i, p - r.loc));
        }
        // Off every output (below a shorter one, past the ends, in a gap): the nearest edge.
        let cx = p.x.clamp(r.loc.x, r.loc.x + r.size.w - 1.0);
        let cy = p.y.clamp(r.loc.y, r.loc.y + r.size.h - 1.0);
        let d = (cx - p.x).powi(2) + (cy - p.y).powi(2);
        if best.as_ref().is_none_or(|(bd, _, _)| d < *bd) {
            best = Some((d, i, Point::from((cx, cy)) - r.loc));
        }
    }
    best.map(|(_, i, p)| (i, p))
}

/// Where the pointer is in the screen layout.
pub fn pointer_global(wm: &Wm) -> Point<f64, Logical> {
    let (rects, _) = layout(wm);
    let at = wm.active_screen().and_then(|i| rects.get(i)).map_or(Point::default(), |r| r.loc.to_f64());
    wm.pointer_screen + at
}

/// The pointer moves to a point of the screen layout: onto another output it takes that
/// output's camera along.
pub fn pointer_to_global(wm: &mut Wm, p: Point<f64, Logical>, time: u32) {
    let Some((i, local)) = locate(wm, p) else { return };
    if wm.udev.is_some() {
        // luneo-wm draws the cursor itself.
        wm.schedule_redraw();
    }
    if Some(i) != wm.active_screen() {
        if wm.drag.is_some() || wm.map.is_some() {
            // A drag or the map keeps the pointer on its output.
            let geo = wm.output.as_ref().map(|o| size_of(o)).unwrap_or_default();
            let (rects, _) = layout(wm);
            let o = wm.active_screen().and_then(|a| rects.get(a)).map_or(Point::default(), |r| r.loc.to_f64());
            let local = Point::from(((p.x - o.x).clamp(0.0, geo.0 as f64 - 1.0), (p.y - o.y).clamp(0.0, geo.1 as f64 - 1.0)));
            crate::input::pointer_to(wm, local, time);
            return;
        }
        activate(wm, i);
    }
    crate::input::pointer_to(wm, local, time);
}

/// Relative pointer motion (mice, touchpads).
pub fn pointer_moved(wm: &mut Wm, delta: Point<f64, Logical>, time: u32) {
    let p = pointer_global(wm) + delta;
    pointer_to_global(wm, p, time);
}

/// Top-left of an output in the world for a camera view (zoom 1), as `Wm::apply_camera`.
fn world_loc(output: &Output, v: View) -> Point<i32, Logical> {
    let z = layer_map_for_output(output).non_exclusive_zone();
    Point::from((
        (v.x - z.loc.x as f64 - z.size.w as f64 / 2.0).round() as i32,
        (v.y - z.loc.y as f64 - z.size.h as f64 / 2.0).round() as i32,
    ))
}

/// Puts a parked output where its camera looks.
fn place(wm: &mut Wm, i: usize) {
    let s = &wm.screens[i];
    let loc = world_loc(&s.output, s.camera.view);
    if wm.space.output_geometry(&s.output).map(|g| g.loc) != Some(loc) {
        let output = s.output.clone();
        wm.space.map_output(&output, loc);
    }
}

/// Makes output `i` the active one: the active camera lands where it was going and parks, the
/// new output's camera takes over.
pub fn activate(wm: &mut Wm, i: usize) {
    let Some(cur) = wm.active_screen() else { return };
    if cur == i || i >= wm.screens.len() {
        return;
    }
    if wm.map.is_some() {
        crate::map::land(wm, None);
    }
    let target = wm.camera.target();
    wm.camera.set(target);
    wm.apply_camera();
    wm.screens[cur].camera.set(target);
    wm.screens[cur].island = wm.island_now;
    wm.screens[i].island = parked_island(wm, i);
    let next = &wm.screens[i];
    wm.camera.set(next.camera.view);
    wm.island_now = next.island;
    wm.output = Some(next.output.clone());
    wm.apply_camera();
    // Mixed scales: windows hear the scale of the output that shows them now.
    if mixed_scales(wm) {
        wm.send_scale_all();
    }
    wm.camera_dirty = true;
    wm.focus_dirty = true;
    crate::proto::changed(wm);
    wm.schedule_redraw();
}

/// A window rule names output `sel`: that output becomes the active one (pointer in its middle).
/// Returns None when no output has that name, else the island it shows (None: none yet).
pub fn show_output(wm: &mut Wm, sel: &str) -> Option<Option<u32>> {
    let i = wm.screens.iter().position(|s| output_named(&s.output, sel))?;
    set_active(wm, i);
    if Some(i) != wm.active_screen() {
        activate(wm, i);
        warp_center(wm);
    }
    Some(wm.island_now.filter(|id| wm.isles.island(*id).is_some()))
}

/// Before the keyboard goes to window `id`: its monitor (the strip its island lies on) becomes
/// the active one, and `Wm::output` (the pointer goes there), so only that monitor's camera moves.
pub fn follow_focus(wm: &mut Wm, id: u32) {
    let i = match wm.isles.island_of(id).map(|i| i.id) {
        Some(island) => screen_of_island(wm, island),
        // A floating window without an island: the output that shows it.
        None => wm.win(id).and_then(|w| showing_output(wm, &w.window)).and_then(|o| wm.screens.iter().position(|s| s.output == o)),
    };
    let Some(i) = i else { return };
    set_active(wm, i);
    if Some(i) != wm.active_screen() {
        activate(wm, i);
        warp_center(wm);
    }
}

/// The pointer to the middle of the active output.
pub fn warp_center(wm: &mut Wm) {
    let Some(output) = wm.output.clone() else { return };
    let (w, h) = size_of(&output);
    let time = wm.start.elapsed().as_millis() as u32;
    crate::input::pointer_to(wm, Point::from((w as f64 / 2.0, h as f64 / 2.0)), time);
}

/// The island a parked output shows: its own when it still lies on the output's strip, else the
/// first island of that strip (None: the strip has none).
fn parked_island(wm: &Wm, i: usize) -> Option<u32> {
    let k = strip_of_screen(wm, i)?;
    let s = &wm.screens[i];
    s.island.filter(|id| wm.isles.strip_of(*id) == Some(k)).or_else(|| wm.isles.row(k).first().copied())
}

/// Where a camera rests on a strip without islands: its start.
fn empty_view(wm: &Wm, i: usize) -> View {
    let y = strip_of_screen(wm, i).and_then(|k| wm.isles.strips.get(k)).map_or(0.0, |s| s.y);
    View { x: 0.0, y, zoom: 1.0 }
}

/// The view a camera on island `id` rests at: its front window in the middle.
fn island_view(wm: &Wm, id: u32) -> Option<View> {
    let front = wm.isles.island(id)?.front()?;
    let (x, y) = wm.view_point(front)?;
    Some(View { x, y, zoom: 1.0 })
}

/// After a relayout: every camera stays on an island of its own strip (its front window in the
/// middle for parked ones), or rests on the strip's start when it has none. Returns the view the
/// active camera must go to when its island left its strip (moved to another monitor, closed).
pub fn refit_parked(wm: &mut Wm) -> Option<View> {
    let cur = wm.active_screen();
    for i in 0..wm.screens.len() {
        if Some(i) == cur {
            continue;
        }
        wm.screens[i].island = parked_island(wm, i);
        let v = match wm.screens[i].island {
            Some(id) => island_view(wm, id),
            None => Some(empty_view(wm, i)),
        };
        if let Some(v) = v {
            wm.screens[i].camera.set(v);
        }
        place(wm, i);
    }
    let cur = cur?;
    let k = strip_of_screen(wm, cur)?;
    if wm.island_now.is_some_and(|id| wm.isles.strip_of(id) == Some(k)) {
        return None;
    }
    wm.screens[cur].island = wm.island_now;
    wm.island_now = parked_island(wm, cur);
    match wm.island_now {
        Some(id) => island_view(wm, id),
        None => Some(empty_view(wm, cur)),
    }
}

/// A new output: the first becomes the active one; later ones show an island no output shows
/// yet, else an empty place of their own (KC 2026-12-14: no mirrored island unasked).
pub fn add(wm: &mut Wm, output: Output) {
    if wm.screens.iter().any(|s| s.output == output) {
        return;
    }
    wm.screens.push(Screen { output: output.clone(), camera: Camera::new(), island: None });
    if wm.output.is_none() {
        wm.output = Some(output.clone());
        wm.active_key = key_of(&output);
        wm.space.map_output(&output, (0, 0));
    } else {
        wm.send_scale_all();
    }
    // A new strip: windows of islands that come home take this monitor's size; the camera
    // rests on its first island, else on the empty strip.
    wm.arrange();
    let i = wm.screens.len() - 1;
    let k = strip_of_screen(wm, i);
    let island = k.and_then(|k| wm.isles.row(k).first().copied());
    let v = island.and_then(|id| island_view(wm, id)).unwrap_or_else(|| empty_view(wm, i));
    if Some(i) == wm.active_screen() {
        wm.island_now = island;
        wm.camera.set(v);
        wm.apply_camera();
    } else {
        wm.screens[i].island = island;
        wm.screens[i].camera.set(v);
        place(wm, i);
    }
    advertise(wm);
    wm.camera_dirty = true;
    crate::proto::changed(wm);
    wm.schedule_redraw();
}

/// An output went away: its islands are guests on the largest remaining monitor's strip (they
/// go home when it comes back); when it was the active one, another output takes over (with the
/// pointer).
pub fn remove(wm: &mut Wm, output: &Output) {
    let Some(i) = wm.screens.iter().position(|s| &s.output == output) else { return };
    let was_active = wm.output.as_ref() == Some(output);
    if was_active && wm.screens.len() > 1 {
        let other = if i == 0 { 1 } else { 0 };
        activate(wm, other);
        warp_center(wm);
    }
    wm.screens.remove(i);
    crate::zoom::output_gone(wm, &output.name());
    // Layer surfaces on it go with it (their clients hear the wl_output leave).
    {
        let mut map = layer_map_for_output(output);
        let layers: Vec<_> = map.layers().cloned().collect();
        for l in layers {
            l.layer_surface().send_close();
            map.unmap_layer(&l);
        }
    }
    wm.space.unmap_output(output);
    if wm.screens.is_empty() {
        wm.output = None;
    } else {
        if was_active || key_of(output) == wm.active_key {
            wm.active_key = wm.output.as_ref().map(key_of).unwrap_or_default();
        }
        wm.arrange();
        // The window being worked on stays in view: its monitor's camera goes to it.
        if let Some(id) = wm.focused {
            follow_focus(wm, id);
            if let Some(island) = wm.isles.island_of(id).map(|i| i.id) {
                wm.island_now = Some(island);
            }
            if let Some(v) = wm.focus_view() {
                wm.fly(v, crate::camera::FLY);
            }
        }
    }
    advertise(wm);
    wm.camera_dirty = true;
    crate::proto::changed(wm);
    wm.schedule_redraw();
}

/// luneo.toml's `[[output]]` changed: positions take effect at once (the layout is computed
/// each time), mode, scale, VRR and on/off on DRM (udev.rs).
pub fn config_changed(wm: &mut Wm) {
    if wm.udev.is_some() {
        crate::udev::outputs_changed(wm);
    } else {
        // Nested: LUNEO-2 of the split test bed on or off, the outputs for luneod (A-08).
        crate::split::apply(wm);
    }
    advertise(wm);
    // The pointer keeps its place on its output; crossing over follows the new layout.
    wm.camera_dirty = true;
    crate::proto::changed(wm);
    wm.schedule_redraw();
}

/// An output's mode or scale changed: its layers, the lock, window sizes and scales follow.
pub fn output_resized(wm: &mut Wm, output: &Output) {
    layer_map_for_output(output).arrange();
    wm.send_scale_all();
    crate::lock::output_changed(wm, output);
    wm.arrange();
    if wm.output.as_ref() == Some(output) {
        wm.apply_camera();
    } else if let Some(i) = wm.screens.iter().position(|s| &s.output == output) {
        place(wm, i);
    }
    advertise(wm);
    wm.camera_dirty = true;
    crate::proto::changed(wm);
    wm.schedule_redraw();
}

/// Tells clients (wl_output geometry, xdg_output) where each output sits in the screen layout.
pub fn advertise(wm: &Wm) {
    let (rects, bbox) = layout(wm);
    for (s, r) in wm.screens.iter().zip(rects) {
        if s.output.current_location() != r.loc {
            s.output.change_current_state(None, None, None, Some(r.loc));
        }
    }
    // Virtual outputs (A-13) right of all of them, out of the pointer's reach.
    crate::vout::advertise(wm, bbox.loc.x + bbox.size.w);
    // Xwayland's scale follows the outputs (W10a).
    crate::xwm::update_scale(wm);
}

/// The output next to output `from` in direction `d` (x, y) in the screen layout: the nearest
/// whose middle lies that way.
fn neighbour(wm: &Wm, from: usize, d: (i32, i32)) -> Option<usize> {
    let (rects, _) = layout(wm);
    let mid = |r: &Rectangle<i32, Logical>| (r.loc.x as f64 + r.size.w as f64 / 2.0, r.loc.y as f64 + r.size.h as f64 / 2.0);
    let (fx, fy) = mid(rects.get(from)?);
    let (dx, dy) = (d.0 as f64, d.1 as f64);
    rects
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != from)
        .filter_map(|(i, r)| {
            let (x, y) = mid(r);
            let (vx, vy) = (x - fx, y - fy);
            let along = vx * dx + vy * dy;
            (along > 0.0).then(|| (along + 2.0 * (vx * dy - vy * dx).abs(), i))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, i)| i)
}

/// Focus to the monitor in direction `d` of the active one (luneo-wm's Super+Alt+arrows): its
/// camera's island gets the keyboard; on an empty strip the keyboard stays, new windows open there.
pub fn focus_dir(wm: &mut Wm, d: (i32, i32)) {
    let Some(cur) = active_key_screen(wm) else { return };
    let Some(i) = neighbour(wm, cur, d) else { return };
    set_active(wm, i);
    to_active(wm);
    let front = wm.island_now.and_then(|id| wm.isles.island(id)).and_then(|i| i.front());
    if let Some(f) = front {
        wm.focus_id(f);
    }
}

/// The focused window to the island the monitor in direction `d` shows (a new island there when
/// it shows none); focus and pointer go with it (Super+Alt+Shift+arrows).
pub fn send_dir(wm: &mut Wm, d: (i32, i32)) {
    let Some(cur) = active_key_screen(wm) else { return };
    let Some(i) = neighbour(wm, cur, d) else { return };
    let Some(id) = wm.focused else { return };
    if wm.win(id).is_none_or(|w| w.floating || w.fullscreen) {
        return;
    }
    set_active(wm, i);
    to_active(wm);
    let island = match wm.island_now.filter(|id| wm.isles.island(*id).is_some()) {
        Some(island) => island,
        // An empty strip: the window starts an island there.
        None => {
            let island = wm.isles.create("");
            wm.islands_dirty = true;
            island
        }
    };
    if wm.isles.island_of(id).is_some_and(|i| i.id == island) {
        return;
    }
    // Onto that island by id: islands without a name can't be found by name.
    move_to_island_id(wm, id, island);
    wm.island_now = Some(island);
    let serial = SERIAL_COUNTER.next_serial();
    let window = wm.win(id).map(|w| w.window.clone());
    wm.focus_window(window, serial);
    if let Some(v) = wm.focus_view() {
        wm.fly(v, crate::camera::HOP);
    }
}

/// The island of the focused window moves to the monitor in direction `d`; focus and pointer go
/// with it (Super+Ctrl+Alt+arrows).
pub fn island_dir(wm: &mut Wm, d: (i32, i32)) {
    let Some(cur) = active_key_screen(wm) else { return };
    let Some(i) = neighbour(wm, cur, d) else { return };
    let Some(island) = wm.focused.and_then(|id| wm.isles.island_of(id)).map(|i| i.id).or(wm.island_now) else { return };
    let key = key_of(&wm.screens[i].output);
    island_to(wm, island, &key);
}

/// Island `id` belongs to monitor `key` now; when it has the focus, focus and pointer go with it.
pub fn island_to(wm: &mut Wm, id: u32, key: &str) {
    if !wm.isles.set_home(id, key) {
        return;
    }
    wm.islands_dirty = true;
    wm.relayout();
    let focused_here = wm.focused.is_some_and(|f| wm.isles.island_of(f).is_some_and(|i| i.id == id));
    if focused_here {
        let f = wm.focused.unwrap_or_default();
        follow_focus(wm, f);
        wm.island_now = Some(id);
        if let Some(v) = wm.focus_view() {
            wm.fly(v, crate::camera::FLY);
        }
    }
    crate::proto::changed(wm);
}

/// `Wm::move_to_island` for an island known by id.
fn move_to_island_id(wm: &mut Wm, id: u32, target: u32) {
    let old = wm.isles.island_of(id).map(|i| i.id);
    if let Some(gone) = wm.isles.remove(id) {
        wm.removed_islands.push(gone);
    }
    wm.isles.add(target, id);
    if old == wm.island_now {
        wm.island_now = Some(target);
    }
    wm.windows_dirty.insert(id);
    wm.islands_dirty = true;
    wm.focus_dirty = true;
    wm.relayout();
}

/// The output that shows `window`: the active one when it does, else the one showing most of
/// it, else the active one.
pub fn showing_output(wm: &Wm, window: &smithay::desktop::Window) -> Option<Output> {
    let active = wm.output.clone();
    let Some(bbox) = wm.space.element_bbox(window) else { return active };
    let overlap = |o: &Output| {
        wm.space.output_geometry(o).and_then(|g| g.intersection(bbox)).map_or(0, |r| r.size.w as i64 * r.size.h as i64)
    };
    if active.as_ref().is_some_and(|o| overlap(o) > 0) {
        return active;
    }
    wm.screens.iter().map(|s| &s.output).filter(|o| overlap(o) > 0).max_by_key(|o| overlap(o)).cloned().or(active)
}

/// Outputs with different scales (a window's scale depends on where it is shown).
pub fn mixed_scales(wm: &Wm) -> bool {
    let mut it = wm.screens.iter().map(|s| s.output.current_scale().fractional_scale());
    let Some(first) = it.next() else { return false };
    it.any(|s| (s - first).abs() > 1e-6)
}

/// The output whose scale a surface should render at: a layer surface's own output; for a
/// window the output with the highest scale among those that show it (sharp everywhere), else
/// the active one.
pub fn output_for_surface(
    wm: &Wm,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<Output> {
    if let Some(o) = layer_output(wm, surface) {
        return Some(o);
    }
    let window = wm.window_for_surface(surface);
    let bbox = window.as_ref().and_then(|w| wm.space.element_bbox(w));
    let showing = wm
        .screens
        .iter()
        .map(|s| &s.output)
        .filter(|o| bbox.zip(wm.space.output_geometry(o)).is_some_and(|(b, g)| b.overlaps(g)))
        .max_by(|a, b| a.current_scale().fractional_scale().total_cmp(&b.current_scale().fractional_scale()));
    showing.cloned().or_else(|| wm.output.clone())
}

/// The output a layer surface lives on.
pub fn layer_output(
    wm: &Wm,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<Output> {
    use smithay::desktop::WindowSurfaceType;
    wm.screens
        .iter()
        .map(|s| &s.output)
        .find(|o| layer_map_for_output(o).layer_for_surface(surface, WindowSurfaceType::TOPLEVEL).is_some())
        .cloned()
}

/// Frame callbacks for what `output` shows; windows no output shows draw about once a second
/// (sent with the active output). Under a fullscreen window shown alone nothing else draws.
pub fn send_frames(wm: &mut Wm, output: &Output) {
    let now = wm.start.elapsed();
    let throttle = Some(Duration::from_millis(995));
    let active = wm.output.as_ref() == Some(output);
    let view = wm.space.output_geometry(output).unwrap_or_default();
    let all = active && (wm.map.is_some() || wm.camera.view.zoom < 1.0);
    let fs = if active { wm.fullscreen_shown().map(|w| w.window.clone()) } else { None };
    let mut released = crate::games::Released::for_output(output);
    let others: Vec<smithay::utils::Rectangle<i32, smithay::utils::Logical>> =
        wm.screens.iter().filter(|s| &s.output != output).filter_map(|s| wm.space.output_geometry(&s.output)).collect();
    for window in wm.space.elements() {
        let bbox = wm.space.element_bbox(window);
        let seen = match &fs {
            Some(f) => f == window,
            None => all || bbox.is_some_and(|b| b.overlaps(view)),
        };
        // A window another output shows gets its frames there; one no output shows, here (when
        // active), throttled.
        let elsewhere = bbox.is_some_and(|b| others.iter().any(|o| b.overlaps(*o)));
        if !seen && (elsewhere || !active) {
            continue;
        }
        // Seen here and on another output too (two cameras on one island, a window across the
        // edge): only one of them paces it.
        if seen && bbox.is_some_and(|b| paced_elsewhere(wm, output, window, b)) {
            continue;
        }
        window.send_frame(output, now, throttle, |_, _| seen.then(|| output.clone()));
        if let Some(s) = smithay::wayland::seat::WaylandFocus::wl_surface(window) {
            released.tree(&s, now, seen);
        }
    }
    if fs.is_none() {
        crate::worldsurf::send_frames(wm, output, now, view, all, &mut released);
    }
    let map = layer_map_for_output(output);
    for layer in map.layers() {
        layer.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        released.tree(layer.wl_surface(), now, true);
    }
    drop(map);
    if active {
        if let CursorImageStatus::Surface(s) = &wm.cursor {
            send_frames_surface_tree(s, output, now, throttle, |_, _| Some(output.clone()));
            released.tree(s, now, true);
        }
    }
    released.flush(wm);
}

/// How strongly an output claims the frame callbacks of a window several outputs show; the
/// greatest wins: an output that is on, then the faster refresh, then the active one, then the
/// one added first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct FrameRank {
    on: bool,
    refresh: i32,
    active: bool,
    first: std::cmp::Reverse<usize>,
}

fn frame_rank(wm: &Wm, i: usize) -> FrameRank {
    let o = &wm.screens[i].output;
    FrameRank {
        on: !wm.power.is_off(&o.name()),
        refresh: o.current_mode().map_or(0, |m| m.refresh),
        active: wm.output.as_ref() == Some(o),
        first: std::cmp::Reverse(i),
    }
}

/// Whether another output that shows `bbox` paces it instead of `here`. Callbacks from both
/// would let the client draw on either one's beat (W8 probe: a window on an island both
/// monitors showed took a third of its frames from eDP-1's 60 Hz and stuttered on DP-2).
fn paced_elsewhere(wm: &Wm, here: &Output, window: &smithay::desktop::Window, bbox: Rectangle<i32, Logical>) -> bool {
    let Some(me) = wm.screens.iter().position(|s| &s.output == here) else { return false };
    let mine = frame_rank(wm, me);
    // The active output shows every window in the map (or zoomed out), only the fullscreen one
    // under a fullscreen window.
    let all = wm.map.is_some() || wm.camera.view.zoom < 1.0;
    let fs_other = wm.fullscreen_shown().is_some_and(|f| &f.window != window);
    (0..wm.screens.len()).filter(|&i| i != me).any(|i| {
        let o = &wm.screens[i].output;
        let active = wm.output.as_ref() == Some(o);
        let shows = (active && all)
            || (!(active && fs_other) && wm.space.output_geometry(o).is_some_and(|g| g.overlaps(bbox)));
        shows && frame_rank(wm, i) > mine
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Scale, Subpixel};

    fn output(name: &str, w: i32, h: i32, scale: f64) -> Output {
        let o = Output::new(
            name.into(),
            PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "t".into(), model: "t".into() },
        );
        let mode = Mode { size: (w, h).into(), refresh: 60_000 };
        o.change_current_state(Some(mode), Some(smithay::utils::Transform::Normal), Some(Scale::Fractional(scale)), None);
        o
    }

    #[test]
    fn frame_rank_order() {
        let r = |on, refresh, active, i| FrameRank { on, refresh, active, first: std::cmp::Reverse(i) };
        // The faster output paces, active or not.
        assert!(r(true, 120_000, false, 1) > r(true, 60_000, true, 0));
        // An output that is off never does while another one is on.
        assert!(r(true, 60_000, false, 1) > r(false, 120_000, true, 0));
        // Same refresh: the active one, then the first.
        assert!(r(true, 60_000, true, 1) > r(true, 60_000, false, 0));
        assert!(r(true, 60_000, false, 0) > r(true, 60_000, false, 1));
    }

    #[test]
    fn logical_size_follows_scale() {
        assert_eq!(size_of(&output("eDP-1", 1920, 1200, 1.5)), (1280, 800));
        assert_eq!(size_of(&output("DP-2", 3440, 1440, 1.0)), (3440, 1440));
    }

    #[test]
    fn locate_in_layout() {
        let (rects, _) = layout_in(&[((1280, 800), None), ((3440, 1440), None)]);
        let at = |x: f64, y: f64| locate_in(&rects, (x, y).into()).map(|(i, p)| (i, p.x, p.y));
        assert_eq!(at(100.0, 100.0), Some((0, 100.0, 100.0)));
        assert_eq!(at(1300.0, 1000.0), Some((1, 20.0, 1000.0)));
        // Below the laptop's 800 px: its bottom edge, not the big screen beside it.
        assert_eq!(at(100.0, 1000.0), Some((0, 100.0, 799.0)));
        // Past the right end: the big screen's right edge.
        assert_eq!(at(9000.0, 10.0), Some((1, 3439.0, 10.0)));
        assert_eq!(locate_in(&[], (0.0, 0.0).into()), None);
    }

    #[test]
    fn configured_positions() {
        // A desk: an ultrawide at 0x0, the laptop (1280x800 logical) below it at 1080x1440.
        let (rects, bbox) = layout_in(&[((1280, 800), Some((1080, 1440))), ((3440, 1440), Some((0, 0)))]);
        assert_eq!(rects[0], Rectangle::new((1080, 1440).into(), (1280, 800).into()));
        assert_eq!(rects[1], Rectangle::new((0, 0).into(), (3440, 1440).into()));
        assert_eq!(bbox, Rectangle::new((0, 0).into(), (3440, 2240).into()));
        let at = |x: f64, y: f64| locate_in(&rects, (x, y).into()).map(|(i, p)| (i, p.x, p.y));
        // Down from the ultrawide's bottom edge above the laptop: onto the laptop.
        assert_eq!(at(1500.0, 1440.0), Some((0, 420.0, 0.0)));
        assert_eq!(at(1500.0, 1439.0), Some((1, 1500.0, 1439.0)));
        // Beside the laptop (nothing below the ultrawide there): the ultrawide's bottom edge.
        assert_eq!(at(100.0, 1500.0), Some((1, 100.0, 1439.0)));
        // One without a position goes right of the rightmost edge.
        let (rects, _) = layout_in(&[((1000, 500), None), ((800, 600), Some((-800, 0)))]);
        assert_eq!(rects[0].loc, (0, 0).into());
        let (rects, _) = layout_in(&[((800, 600), Some((0, 0))), ((1000, 500), None), ((640, 480), None)]);
        assert_eq!((rects[1].loc, rects[2].loc), ((800, 0).into(), (1800, 0).into()));
    }
}
