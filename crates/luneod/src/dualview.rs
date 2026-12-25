//! Dual view in luneod (B-199 step 3, mockup b199-views): the split's ratio shown at the divider
//! while it changes (luneo-wm drags the divider, divider.rs there), and an app dragged from the
//! frame's app list into the app area: the half it would take shows as a drop zone, letting go
//! puts it there (beside the shown app, or in place of the half under the pointer). A shown half
//! dragged back onto the list leaves the other alone; a double click on an app in the list shows
//! it alone (2026-12-19: ending the dual view with the mouse; the divider's × is luneo-wm's).
//! A website app dropped on another in the list joins it as tabs; a tab row dragged out of the
//! frame (crate::tabdrag) lands here as an app of its own (B-217 step 2).

use std::collections::HashMap;
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Rgba;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::draw;
use crate::app::{App, Role, Spec};
use crate::hits::Hits;
use crate::surface::{SILENT, Surface};

/// The ratio at the divider while it changes, and the drop zone of an app dragged from the frame's list.
pub static SURFACE: Surface = Surface { draw: redraw, ..SILENT };

/// How long the ratio stays after the last change.
const TAG_SHOW: Duration = Duration::from_millis(900);
const TAG_W: u32 = 84;
const TAG_H: u32 = 24;
/// Below the middle of the divider (mockup: +50).
const TAG_DY: f32 = 50.0;
/// A press on an app in the list becomes a drag once the pointer moved this far (px).
const DRAG_START: f32 = 8.0;
/// A lone app: the outer 30 % on either side put the dragged app beside it, the middle replaces it.
const EDGE: f32 = 0.3;
/// Two clicks on the same app in the list within this time show it alone.
const DOUBLE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub struct State {
    /// Each output's last seen split: left app, right app, left share, both widths together.
    seen: HashMap<String, (u32, u32, f64, f32)>,
    /// The ratio shown: output, text, left edge and top in the app area.
    tag: Option<(String, String, f32, f32)>,
    tag_timer: Option<RegistrationToken>,
    /// A press on an app in the list (its output, app, where).
    press: Option<(String, u32, f32, f32)>,
    drag: Option<Drag>,
    /// The last plain click on an app in the list (output, app, when).
    click: Option<(String, u32, std::time::Instant)>,
}

struct Drag {
    out: String,
    id: u32,
    /// The pointer in the app area (None: over the list or outside).
    at: Option<(f32, f32)>,
    target: Option<Target>,
    /// A tab row (crate::tabdrag): it leaves its app when dropped.
    tab: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// Beside the lone app (left or right).
    Beside(bool),
    /// In place of this tile of a dual view (or of the lone app).
    Replace(u32),
    /// It is the other half already: the halves change sides.
    Swap,
    /// A shown half back onto the list: this other half stays alone.
    Alone(u32),
    /// Onto this website app in the list: it joins its tabs (B-217 step 2).
    Merge(u32),
}

/// The app area of `out` in output pixels: left, top, width, height.
fn area(app: &App, out: &str) -> Option<(f32, f32, f32, f32)> {
    let o = crate::capture::outputs(app).into_iter().find(|o| o.name == out)?;
    let (zw, zh) = app.frame_zone(Some(out));
    Some((zw, zh, o.w as f32 - zw, o.h as f32 - zh))
}

/// The tiles of `out` with their rectangles in the app area (left first).
fn tiles(app: &App, out: &str) -> Vec<(u32, [f32; 4])> {
    let Some((_, _, w, h)) = area(app, out) else { return Vec::new() };
    let st = &app.core.wm;
    crate::wmc::tiles(st, out)
        .into_iter()
        .filter_map(|id| {
            let p = crate::wmc::window(st, id)?.place;
            Some((id, [w / 2.0 + p.0 as f32, h / 2.0 + p.1 as f32, p.2 as f32, p.3 as f32]))
        })
        .collect()
}

/// The window model changed: a split that moved shows its ratio at the divider.
pub fn wm_changed(app: &mut App) {
    let outs: Vec<String> = app.core.wm.workspaces.iter().filter(|w| w.shown).map(|w| w.output.clone()).collect();
    for out in outs {
        let t = tiles(app, &out);
        let [(l, a), (r, b)] = t.as_slice() else {
            app.ui.dual.seen.remove(&out);
            continue;
        };
        // Places arrive window by window: a half-told change (overlapping halves, another total
        // width) is no split of its own.
        if a[0] + a[2] > b[0] + 0.5 {
            continue;
        }
        let total = a[2] + b[2];
        let ratio = (a[2] / total.max(1.0)) as f64;
        let before = app.ui.dual.seen.insert(out.clone(), (*l, *r, ratio, total));
        let moved = before.is_some_and(|(pl, pr, pr_, pt)| {
            pl == *l && pr == *r && (pt - total).abs() < 2.0 && (pr_ - ratio).abs() > 0.004
        });
        if moved {
            let (lp, rp) = ((ratio * 100.0).round() as u32, 100 - (ratio * 100.0).round() as u32);
            let x = (a[0] + a[2] + b[0]) / 2.0;
            show_tag(app, &out, format!("{lp} : {rp}"), x - TAG_W as f32 / 2.0, a[1] + a[3] / 2.0 + TAG_DY);
        }
    }
}

/// `x`, `y`: the tag's top-left in the app area (layer margins count from the output's edge).
fn show_tag(app: &mut App, out: &str, text: String, x: f32, y: f32) {
    let (zw, zh, ..) = area(app, out).unwrap_or_default();
    let (x, y) = (x + zw, y + zh);
    let role = Role::DualTag(out.to_string());
    let moved = app.ui.dual.tag.as_ref().is_none_or(|(o, _, ox, oy)| o != out || (ox - x).abs() >= 1.0 || (oy - y).abs() >= 1.0);
    app.ui.dual.tag = Some((out.to_string(), text, x, y));
    for r in app.roles() {
        if matches!(&r, Role::DualTag(o) if o != out) {
            app.destroy(&r);
        }
    }
    if moved || !app.has_surface(&role) {
        app.place(
            role.clone(),
            Spec {
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::LEFT,
                size: (TAG_W, TAG_H),
                margin: [y.max(0.0) as i32, 0, 0, x.max(0.0) as i32],
                keyboard: KeyboardInteractivity::None,
                input: false,
                namespace: "luneo-dual-tag",
                output: Some(out.to_string()),
                tiny: false,
            },
        );
    }
    redraw(app, &role);
    if let Some(t) = app.ui.dual.tag_timer.take() {
        app.handle().remove(t);
    }
    app.ui.dual.tag_timer = app
        .handle()
        .insert_source(Timer::from_duration(TAG_SHOW), |_, _, app: &mut App| {
            app.ui.dual.tag_timer = None;
            app.ui.dual.tag = None;
            for r in app.roles() {
                if matches!(r, Role::DualTag(_)) {
                    app.destroy(&r);
                }
            }
            TimeoutAction::Drop
        })
        .ok();
}

/// A press on app `id` in `out`'s list at list-local x, y: a click unless it becomes a drag.
pub fn press(app: &mut App, out: &str, id: u32, x: f32, y: f32) {
    app.ui.dual.press = Some((out.to_string(), id, x, y));
    app.ui.dual.drag = None;
}

/// The pointer moved over (or, held, beyond) `out`'s list at list-local x, y. True: a drag goes on.
pub fn motion(app: &mut App, out: &str, x: f32, y: f32) -> bool {
    if app.ui.dual.drag.is_none() {
        let Some((o, id, px, py)) = app.ui.dual.press.clone() else { return false };
        if o != out || (x - px).hypot(y - py) < DRAG_START {
            return false;
        }
        app.ui.dual.drag = Some(Drag { out: o, id, at: None, target: None, tab: false });
    }
    let Some(d) = app.ui.dual.drag.as_ref() else { return false };
    let (out, id, tab) = (d.out.clone(), d.id, d.tab);
    let Some((zw, zh, w, h)) = area(app, &out) else { return true };
    // The column spans the monitor's height: its y is the app area's.
    let (ax, ay) = (x - zw, y);
    let at = (ax >= 0.0 && ax < w && ay >= 0.0 && ay < h).then_some((ax, ay));
    let target = match at {
        Some((ax, ay)) => target(app, &out, id, ax, ay),
        // Over the list (a tab row: crate::tabdrag's): onto a website app it joins it, a half
        // of a dual view leaves it.
        None if ax < 0.0 && tab => None,
        None if ax < 0.0 => merge_target(app, &out, id, x, y).or_else(|| alone_target(app, &out, id)),
        None => None,
    };
    let d = app.ui.dual.drag.as_mut().expect("drag");
    let changed = d.at != at || d.target != target;
    let merge = d.target != target && (matches!(d.target, Some(Target::Merge(_))) || matches!(target, Some(Target::Merge(_))));
    d.at = at;
    d.target = target;
    if merge {
        crate::frame::touch(app);
    }
    let role = Role::DualDrop(out.clone());
    if !app.has_surface(&role) {
        app.place(
            role.clone(),
            Spec {
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                size: (0, 0),
                // Over the app area only (margins count from the output's edge).
                margin: [zh as i32, 0, 0, zw as i32],
                keyboard: KeyboardInteractivity::None,
                input: false,
                namespace: "luneo-dual-drop",
                output: Some(out.clone()),
                tiny: false,
            },
        );
    }
    if changed {
        redraw(app, &role);
    }
    true
}

/// A tab row dragged out of the frame's list into `out`'s app area (crate::tabdrag): from now on
/// it is dragged as an app.
pub fn start_tab(app: &mut App, out: &str, id: u32) {
    app.ui.dual.press = None;
    app.ui.dual.drag = Some(Drag { out: out.to_string(), id, at: None, target: None, tab: true });
}

/// Whether a drag goes on.
pub fn dragging(app: &App) -> bool {
    app.ui.dual.drag.is_some()
}

/// The website app in `out`'s list a dragged app would join (the frame marks its entry).
pub fn merging(app: &App, out: &str) -> Option<u32> {
    let d = app.ui.dual.drag.as_ref().filter(|d| d.out == out)?;
    match d.target {
        Some(Target::Merge(o)) => Some(o),
        _ => None,
    }
}

/// App `id` held over list point x, y: onto another website app's entry it would join it.
fn merge_target(app: &App, out: &str, id: u32, x: f32, y: f32) -> Option<Target> {
    let role = Role::FrameList(out.to_string());
    let Some(crate::hits::Hit::Frame(crate::frame::FHit::App(o) | crate::frame::FHit::Close(o) | crate::frame::FHit::Pip(o))) =
        app.hits(&role).and_then(|h| h.at(x, y)).cloned()
    else {
        return None;
    };
    crate::browser::tabs::can_merge(app, o, id).then_some(Target::Merge(o))
}

/// App `id` dropped on the list: when it is a half of `out`'s dual view, the other stays alone.
fn alone_target(app: &App, out: &str, id: u32) -> Option<Target> {
    let t = crate::wmc::tiles(&app.core.wm, out);
    (t.len() == 2 && t.contains(&id)).then(|| t.into_iter().find(|x| *x != id)).flatten().map(Target::Alone)
}

/// What letting go at app-area point ax, ay does with app `id`.
fn target(app: &App, out: &str, id: u32, ax: f32, ay: f32) -> Option<Target> {
    let t = tiles(app, out);
    let (_, _, w, _) = area(app, out)?;
    match t.as_slice() {
        [] => Some(Target::Replace(0)),
        [(one, _)] => {
            if ax < w * EDGE {
                (*one != id).then_some(Target::Beside(true))
            } else if ax > w * (1.0 - EDGE) {
                (*one != id).then_some(Target::Beside(false))
            } else {
                (*one != id).then_some(Target::Replace(*one))
            }
        }
        _ => {
            let under = t.iter().find(|(_, r)| ax >= r[0] && ax < r[0] + r[2] && ay >= r[1] && ay < r[1] + r[3]).or_else(|| {
                // The gap: the nearer half.
                t.iter().min_by(|a, b| (a.1[0] + a.1[2] / 2.0 - ax).abs().total_cmp(&(b.1[0] + b.1[2] / 2.0 - ax).abs()))
            })?;
            if under.0 == id {
                None
            } else if t.iter().any(|(tid, _)| *tid == id) {
                Some(Target::Swap)
            } else {
                Some(Target::Replace(under.0))
            }
        }
    }
}

/// The left button came up. A drag ends (dropped, or let go where nothing happens: None);
/// without one it was a plain click: the pressed app's output and id (the caller shows it).
pub fn release(app: &mut App) -> Option<(String, u32)> {
    let press = app.ui.dual.press.take();
    let Some(d) = app.ui.dual.drag.take() else {
        let (out, id, ..) = press?;
        let now = std::time::Instant::now();
        let double = app.ui.dual.click.take().is_some_and(|(o, i, t)| o == out && i == id && now - t < DOUBLE);
        if !double {
            app.ui.dual.click = Some((out.clone(), id, now));
            return Some((out, id));
        }
        drop_at(app, &out, id, Target::Alone(id));
        return None;
    };
    app.ui.dual.click = None;
    for r in app.roles() {
        if matches!(r, Role::DualDrop(_)) {
            app.destroy(&r);
        }
    }
    if matches!(d.target, Some(Target::Merge(_))) {
        crate::frame::touch(app);
    }
    let t = d.target?;
    if crate::search::is_open(app) {
        crate::panel::close(app);
    }
    // A tab row leaves its app first (luneo-wm takes the requests in order).
    if d.tab {
        crate::browser::tabs::detach(app, d.id, None);
    }
    drop_at(app, &d.out, d.id, t);
    None
}

/// Puts app `id` where it was dropped (luneo-wm requests in order: show, then swap).
fn drop_at(app: &mut App, out: &str, id: u32, t: Target) {
    if let Target::Merge(o) = t {
        return crate::browser::tabs::merge(app, id, o, out);
    }
    let Some(wm) = app.core.wm.wm.clone() else { return };
    match t {
        Target::Beside(left) => {
            wm.show_app(id, out.to_string(), 1);
            if left {
                // The new app is focused, on the right: the halves change sides.
                wm.swap("l".into());
            }
        }
        Target::Replace(0) => wm.show_app(id, out.to_string(), 0),
        Target::Replace(tile) => {
            // The tile becomes the one focused here last; showing the app replaces it.
            wm.show_app(tile, out.to_string(), 0);
            wm.show_app(id, out.to_string(), 0);
        }
        Target::Swap => {
            wm.show_app(id, out.to_string(), 0);
            wm.swap("l".into());
        }
        Target::Merge(_) => {}
        Target::Alone(keep) => {
            // Shown (and focused, the view's last), it stays when the dual view ends.
            wm.show_app(keep, out.to_string(), 0);
            wm.set_dual(0);
        }
    }
}

/// Repaints a tag or drop zone (configure, scale change, a new target).
pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::DualTag(_) => {
            let Some((_, text, ..)) = app.ui.dual.tag.clone() else { return };
            app.present(role, |app, c, w, h| {
                let t = &app.theme;
                c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 0));
                c.rrect(0.0, 0.0, w, h, 6.0, t.accent);
                let f = draw::num(t, 12.0, true);
                let tw = c.measure(&text, f);
                c.text((w - tw) / 2.0, h / 2.0, &text, f, t.on_accent);
                Hits::default()
            });
        }
        Role::DualDrop(out) => {
            let out = out.clone();
            let Some(d) = app.ui.dual.drag.as_ref() else { return };
            let (id, at, target, tab) = (d.id, d.at, d.target.clone(), d.tab);
            let name = app.core.wm.windows.iter().find(|w| w.id == id).cloned().map(|w| crate::frame::name_of(app, &w)).unwrap_or_default();
            // A tab row by its page's title.
            let name = crate::browser::tab_of(app, id).map(|(_, t)| t.title.clone()).filter(|t| tab && !t.trim().is_empty()).unwrap_or(name);
            let tiles = tiles(app, &out);
            let other = |app: &mut App, tid: u32| {
                app.core.wm.windows.iter().find(|w| w.id == tid).cloned().map(|w| crate::frame::name_of(app, &w)).unwrap_or_default()
            };
            let label = match &target {
                Some(Target::Replace(0)) => format!("Drop {name} here"),
                Some(Target::Replace(tid)) => format!("Drop {name} here: replaces {}", other(app, *tid)),
                Some(Target::Beside(_)) => format!("Drop {name} here: beside {}", tiles.first().map(|t| other(app, t.0)).unwrap_or_default()),
                Some(Target::Swap) => "Drop here: the halves change sides".to_string(),
                Some(Target::Alone(keep)) => format!("Let go: {} stays alone", other(app, *keep)),
                Some(Target::Merge(_)) | None => String::new(),
            };
            app.present(role, |app, c, w, h| {
                let t = &app.theme;
                c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 0));
                let zone = match &target {
                    Some(Target::Beside(left)) => {
                        let hw = (w - 8.0) / 2.0;
                        Some(if *left { [0.0, 0.0, hw, h] } else { [w - hw, 0.0, hw, h] })
                    }
                    Some(Target::Replace(0)) => Some([0.0, 0.0, w, h]),
                    Some(Target::Replace(tid)) => tiles.iter().find(|x| x.0 == *tid).map(|x| x.1).or(Some([0.0, 0.0, w, h])),
                    Some(Target::Swap) => at.and_then(|(ax, _)| tiles.iter().find(|x| ax >= x.1[0] && ax < x.1[0] + x.1[2]).map(|x| x.1)),
                    Some(Target::Alone(keep)) => tiles.iter().find(|x| x.0 == *keep).map(|x| x.1),
                    Some(Target::Merge(_)) | None => None,
                };
                if let Some([x, y, zw, zh]) = zone {
                    let (x, y, zw, zh) = (x + 6.0, y + 6.0, zw - 12.0, zh - 12.0);
                    let a = t.accent;
                    c.rrect(x, y, zw, zh, 12.0, Rgba(a.0, a.1, a.2, 26));
                    c.border(x, y, zw, zh, 12.0, 2.0, a);
                    let f = draw::ui(t, t.fs_body, true);
                    let lw = c.measure(&label, f).min(zw - 40.0);
                    let s = draw::fit(c, &label, f, zw - 40.0);
                    c.rrect(x + (zw - lw) / 2.0 - 14.0, y + zh / 2.0 - 18.0, lw + 28.0, 36.0, 10.0, t.surface);
                    c.text(x + (zw - lw) / 2.0, y + zh / 2.0, &s, f, t.text);
                }
                if let Some((ax, ay)) = at {
                    // The dragged app follows the pointer.
                    let f = draw::ui(t, t.fs_small, true);
                    let s = draw::fit(c, &name, f, 220.0);
                    let gw = c.measure(&s, f) + 24.0;
                    c.rrect(ax + 12.0, ay + 12.0, gw, 30.0, 8.0, t.surface);
                    c.border(ax + 12.0, ay + 12.0, gw, 30.0, 8.0, 1.0, t.accent);
                    c.text(ax + 24.0, ay + 27.0, &s, f, t.text);
                }
                Hits::default()
            });
        }
        _ => {}
    }
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let d = &app.ui.dual;
    serde_json::json!({
        "tag": d.tag.as_ref().map(|(o, s, ..)| format!("{o}: {s}")),
        "dragging": d.drag.as_ref().map(|d| format!("0x{:x}", d.id)),
        "target": d.drag.as_ref().and_then(|d| d.target.as_ref()).map(|t| format!("{t:?}")),
    })
}
