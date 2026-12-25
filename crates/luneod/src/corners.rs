//! Hot corners (B-098): a 2×2 px transparent layer surface in each configured screen corner;
//! the pointer entering it opens the panel (or one of its modes). Only real screen corners get
//! one: a corner on an edge shared with another monitor would fire when crossing over. Nothing
//! is ever committed after the first frame, so idle corners cost nothing.

use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, Role, Spec};
use crate::search::{self, Mode};
use crate::surface::{SILENT, Surface};

/// The invisible spot in a corner of an output.
pub static SURFACE: Surface = Surface {
    draw: redraw,
    pointer: |app, ev| match ev {
        Input::Enter(r) => enter(app, r.clone()),
        Input::Leave(r) => leave(app, r),
        _ => {}
    },
    ..SILENT
};

/// Corner size (logical px).
const SIZE: u32 = 2;
pub const NAMES: [&str; 4] = ["top-left", "top-right", "bottom-left", "bottom-right"];
/// Choices in Setup, in order ("panel" = the dashboard with the overview).
pub const ACTIONS: [&str; 12] = ["off", "panel", "music", "clipboard", "emoji", "menu", "network", "audio", "bluetooth", "setup", "keys", "themes"];

#[derive(Default)]
pub struct State {
    /// A delayed corner waiting for the pointer to stay.
    pending: Option<(RegistrationToken, Role)>,
    /// Until then corners don't fire: a panel mode was just asked for explicitly (an agent's
    /// panel:show while its pointer rests in a corner must not be replaced by the corner's mode).
    quiet_until: Option<std::time::Instant>,
    /// Outputs with a fullscreen window, as `sync` last saw them.
    fullscreen: Vec<String>,
}

/// An explicit request opened the panel: a waiting corner is dropped and none fires for a moment.
pub fn explicit_open(app: &mut App) {
    cancel(app);
    app.ui.corners.quiet_until = Some(std::time::Instant::now() + Duration::from_millis(1500));
}

/// The panel mode a corner action opens (None: off or unknown).
pub fn mode(action: &str) -> Option<Mode> {
    match action {
        "panel" | "all" => Some(Mode::All),
        "off" | "" => None,
        m => Mode::parse(m),
    }
}

/// A screen in the layout: name, logical x, y, width, height.
#[derive(Debug, Clone, PartialEq)]
struct Screen {
    name: String,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

/// Whether corner `i` of `m` is a real screen corner (no other screen right beside or above /
/// below it).
fn free(m: &Screen, i: usize, all: &[Screen]) -> bool {
    let (right, bottom) = (i % 2 == 1, i >= 2);
    let x = if right { m.x + m.w - 1 } else { m.x };
    let y = if bottom { m.y + m.h - 1 } else { m.y };
    let probes = [(x, if bottom { y + 1 } else { y - 1 }), (if right { x + 1 } else { x - 1 }, y)];
    !all.iter().filter(|o| o.name != m.name).any(|o| probes.iter().any(|&(px, py)| px >= o.x && px < o.x + o.w && py >= o.y && py < o.y + o.h))
}

/// Every screen in the layout: the wl_outputs (their xdg-output layout).
fn screens(app: &App) -> Vec<Screen> {
    app.output_layout()
        .into_iter()
        .map(|(name, (x, y), (w, h))| Screen { name, x: x as i64, y: y as i64, w: w as i64, h: h as i64 })
        .collect()
}

/// Outputs showing a fullscreen window whose corners are off (`corners.fullscreen` false).
fn fullscreen_outputs(app: &App) -> Vec<String> {
    if app.core.config.corners.fullscreen {
        return Vec::new();
    }
    app.user_output_names().into_iter().filter(|o| fullscreen_on(app, o)).collect()
}

/// The window model changed: corners go while a fullscreen window covers their output and come
/// back after it. A corner surface above a fullscreen window keeps it off the primary plane (the
/// compositor would compose every game frame for a transparent 2×2 px surface).
pub fn wm_changed(app: &mut App) {
    if fullscreen_outputs(app) != app.ui.corners.fullscreen {
        sync(app);
    }
}

/// The feature a corner opens, while it is on.
fn own(action: &str) -> Option<&'static crate::optional::Manifest> {
    crate::optional::by_mode(action).filter(|m| crate::optional::is_on(&m.id))
}

/// Creates / removes corner surfaces to match monitors, config and fullscreen windows.
pub fn sync(app: &mut App) {
    let mut want = Vec::new();
    let cfg = app.core.config.corners.clone();
    let all = screens(app);
    let users = app.user_output_names();
    let fullscreen = fullscreen_outputs(app);
    for m in all.iter().filter(|m| users.contains(&m.name) && !fullscreen.contains(&m.name)) {
        for i in 0..4 {
            if (mode(cfg.get(i)).is_some() || own(cfg.get(i)).is_some()) && free(m, i, &all) {
                want.push(Role::Corner(m.name.clone(), i as u8));
            }
        }
    }
    for r in app.roles() {
        if matches!(r, Role::Corner(..)) && !want.contains(&r) {
            app.destroy(&r);
        }
    }
    app.ui.corners.fullscreen = fullscreen;
    for r in want {
        if app.has_surface(&r) {
            continue;
        }
        let Role::Corner(name, i) = &r else { continue };
        let v = if *i >= 2 { Anchor::BOTTOM } else { Anchor::TOP };
        let hz = if i % 2 == 1 { Anchor::RIGHT } else { Anchor::LEFT };
        let spec = Spec {
            layer: Layer::Overlay,
            anchor: v | hz,
            size: (SIZE, SIZE),
            margin: [0; 4],
            keyboard: KeyboardInteractivity::None,
            input: true,
            namespace: "luneo-corner",
            output: Some(name.clone()),
            tiny: true,
        };
        app.place(r, spec);
    }
}

/// First frame of a corner surface: one transparent pixel.
pub fn redraw(app: &mut App, role: &Role) {
    app.present(role, |_, _, _, _| Default::default());
}

/// The pointer entered a corner.
fn enter(app: &mut App, role: Role) {
    cancel(app);
    let delay = app.core.config.corners.delay_ms;
    if delay == 0 {
        fire(app, &role);
        return;
    }
    let r = role.clone();
    let tk = app.handle().insert_source(Timer::from_duration(Duration::from_millis(delay as u64)), move |_, _, app: &mut App| {
        app.ui.corners.pending = None;
        fire(app, &r);
        TimeoutAction::Drop
    });
    if let Ok(tk) = tk {
        app.ui.corners.pending = Some((tk, role));
    }
}

/// The pointer left a corner before its delay ran out.
fn leave(app: &mut App, role: &Role) {
    if app.ui.corners.pending.as_ref().is_some_and(|(_, r)| r == role) {
        cancel(app);
    }
}

fn cancel(app: &mut App) {
    if let Some((tk, _)) = app.ui.corners.pending.take() {
        app.handle().remove(tk);
    }
}

/// A fullscreen window on the output.
fn fullscreen_on(app: &App, output: &str) -> bool {
    crate::wmc::fullscreen_on(&app.core.wm, output)
}

fn fire(app: &mut App, role: &Role) {
    let Role::Corner(output, i) = role else { return };
    let action = app.core.config.corners.get(*i as usize).to_string();
    let own = own(&action);
    let mode = mode(&action);
    if mode.is_none() && own.is_none() {
        return;
    }
    if app.ui.corners.quiet_until.is_some_and(|t| std::time::Instant::now() < t) {
        return;
    }
    if !app.core.config.corners.fullscreen && fullscreen_on(app, output) {
        return;
    }
    let Some(mode) = mode else {
        if let Some(m) = own {
            let _ = crate::optional::show(app, m, false, false);
        }
        return;
    };
    // Already showing that mode: leave it (a second hit would only flicker).
    if (search::is_open(app) && app.ui.search.open.as_ref().is_some_and(|p| p.mode == mode)) || crate::pages::focused(app) == Some(mode) {
        return;
    }
    search::open_mode(app, Some(output.clone()), mode);
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    let c = &app.core.config.corners;
    serde_json::json!({
        "config": { "top_left": c.top_left, "top_right": c.top_right, "bottom_left": c.bottom_left, "bottom_right": c.bottom_right, "delay_ms": c.delay_ms, "fullscreen": c.fullscreen },
        "surfaces": app.roles().iter().filter_map(|r| match r {
            Role::Corner(o, i) => Some(format!("{o}:{}", NAMES[*i as usize])),
            _ => None,
        }).collect::<Vec<_>>(),
        "pending": app.ui.corners.pending.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screen of `w` × `h` physical pixels at `scale` (its logical size counts).
    fn mon(name: &str, x: i64, y: i64, w: i64, h: i64, scale: f64) -> Screen {
        Screen { name: name.into(), x, y, w: (w as f64 / scale).round() as i64, h: (h as f64 / scale).round() as i64 }
    }

    #[test]
    fn corners_on_shared_edges_are_skipped() {
        // The author's layout: DP-2 3440x1440 on top, eDP-1 (1280x800 logical) below at x 1080.
        let all = [mon("DP-2", 0, 0, 3440, 1440, 1.0), mon("eDP-1", 1080, 1440, 1920, 1200, 1.5)];
        let f = |m: usize, i: usize| free(&all[m], i, &all);
        assert!(f(0, 0) && f(0, 1) && f(0, 2) && f(0, 3));
        // eDP-1's top corners touch DP-2's bottom edge.
        assert!(!f(1, 0) && !f(1, 1));
        assert!(f(1, 2) && f(1, 3));
        // Side by side: the inner corners are skipped.
        let side = [mon("A", 0, 0, 1920, 1080, 1.0), mon("B", 1920, 0, 1920, 1080, 1.0)];
        assert!(free(&side[0], 0, &side) && !free(&side[0], 1, &side) && !free(&side[0], 3, &side));
        assert!(!free(&side[1], 0, &side) && free(&side[1], 1, &side));
    }
}
