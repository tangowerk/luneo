//! Screensaver over the desktop (B-059): the theme's (`luneo_render::saver::Saver`) on an overlay layer
//! surface per output, shown by the idle chain (or "Show now" in Setup → Idle) and gone at the
//! first input. While the session is locked luneo-lock draws it instead (layer surfaces are
//! hidden under the lock).
//!
//! Pacing: a timer at the configured fps paints an output only after the compositor took its previous
//! frame (wl_surface.frame). An output that is off (DPMS) sends no frame events: when no output
//! takes frames for a second the timer stops, the next frame event starts it again, so a dark
//! screen costs nothing.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::saver::{Colors, Params, Saver};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, Role, Spec};
use crate::surface::{Cursor, SILENT, Surface};

/// Input right after showing is the click or key that asked for it ("Show now").
const GRACE: Duration = Duration::from_millis(700);
/// Without frame events this long (outputs off) the timer stops.
const STALL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct State {
    shown: Option<Instant>,
    outs: HashMap<String, Out>,
    timer: Option<RegistrationToken>,
    /// Frames painted since shown (introspect).
    frames: u64,
}

struct Out {
    sim: Option<Saver>,
    /// A frame callback is outstanding.
    waiting: bool,
    /// Last paint (simulation step size).
    last: Option<Instant>,
    /// Last frame event.
    seen: Instant,
}

fn roles(app: &App) -> Vec<Role> {
    app.roles().into_iter().filter(|r| matches!(r, Role::Saver(_))).collect()
}

pub fn params(app: &App) -> Params {
    let c = &app.core.config.screensaver;
    Params { activity: c.activity as f32 / 100.0, chaos: c.chaos as f32 / 100.0, density: c.density as f32 / 100.0 }
}

fn fps(app: &App) -> u32 {
    let c = &app.core.config.screensaver;
    (if crate::power::on_battery(app) { c.fps_battery } else { c.fps }).clamp(5, 60) as u32
}

pub fn shown(app: &App) -> bool {
    app.ui.saver.shown.is_some()
}

/// Shows the screensaver on every output (no-op when shown or while locked).
pub fn show(app: &mut App) {
    if shown(app) || app.core.lock.state != crate::lock::State::Unlocked || !app.ready() {
        return;
    }
    app.ui.saver.shown = Some(Instant::now());
    app.ui.saver.frames = 0;
    for name in app.user_output_names() {
        let spec = Spec {
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            size: (0, 0),
            margin: [0; 4],
            // The first key ends it and must not reach the window below.
            keyboard: KeyboardInteractivity::Exclusive,
            input: true,
            namespace: "luneo-saver",
            output: Some(name.clone()),
            tiny: false,
        };
        app.ui.saver.outs.insert(name.clone(), Out { sim: None, waiting: false, last: None, seen: Instant::now() });
        app.place(Role::Saver(name), spec);
    }
    start_timer(app);
}

/// Hides the screensaver shown at this moment after `d` (not a later one).
pub fn hide_after(app: &mut App, d: Duration) {
    let Some(at) = app.ui.saver.shown else { return };
    let _ = app.handle().insert_source(Timer::from_duration(d), move |_, _, app: &mut App| {
        if app.ui.saver.shown == Some(at) {
            hide(app);
        }
        TimeoutAction::Drop
    });
}

/// Hides it (input, unlock, config off).
pub fn hide(app: &mut App) {
    if app.ui.saver.shown.take().is_none() {
        return;
    }
    if let Some(t) = app.ui.saver.timer.take() {
        app.handle().remove(t);
    }
    for r in roles(app) {
        app.destroy(&r);
    }
    app.ui.saver.outs.clear();
}

/// The screensaver of an output. A (re)configured one paints at once; the timer keeps it going. No pointer shows on it
/// (Take 9 #47: it stood still over the picture).
pub static SURFACE: Surface = Surface {
    draw: |app, role| {
        if let Role::Saver(n) = role {
            configured(app, n);
        }
    },
    pointer: |app, ev| {
        if matches!(ev, Input::Motion(..) | Input::Click(..) | Input::Scroll(..)) {
            touched(app);
        }
    },
    cursor: Cursor::None,
    ..SILENT
};

/// A key while it shows and has the keyboard. False: not its.
pub fn key(app: &mut App) -> bool {
    let ours = app.ui.saver.shown.is_some() && matches!(app.kb_role, Some(Role::Saver(_)));
    if ours {
        touched(app);
    }
    ours
}

fn touched(app: &mut App) {
    if app.ui.saver.shown.is_some_and(|since| since.elapsed() >= GRACE) {
        hide(app);
    }
}

fn start_timer(app: &mut App) {
    if app.ui.saver.timer.is_some() {
        return;
    }
    let every = Duration::from_micros(1_000_000 / fps(app) as u64);
    app.ui.saver.timer = app
        .handle()
        .insert_source(Timer::from_duration(Duration::ZERO), move |_, _, app: &mut App| {
            if !shown(app) {
                app.ui.saver.timer = None;
                return TimeoutAction::Drop;
            }
            let names: Vec<String> = app.ui.saver.outs.keys().cloned().collect();
            let mut alive = false;
            for n in names {
                let o = &app.ui.saver.outs[&n];
                if !o.waiting {
                    paint(app, &n);
                }
                alive |= app.ui.saver.outs.get(&n).is_some_and(|o| !o.waiting || o.seen.elapsed() < STALL);
            }
            if !alive {
                // Outputs off: wait for a frame event.
                app.ui.saver.timer = None;
                return TimeoutAction::Drop;
            }
            TimeoutAction::ToDuration(every)
        })
        .ok();
}

/// The surface on `name` got its (new) size: paint now (a resize starts a new network).
fn configured(app: &mut App, name: &str) {
    if shown(app) && app.ui.saver.outs.get(name).is_some_and(|o| !o.waiting) {
        paint(app, name);
    }
}

/// The compositor took a frame of the screensaver on `name`.
pub fn frame_done(app: &mut App, name: &str) {
    if let Some(o) = app.ui.saver.outs.get_mut(name) {
        o.waiting = false;
        o.seen = Instant::now();
    }
    if shown(app) {
        start_timer(app);
    }
}

fn paint(app: &mut App, name: &str) {
    let role = Role::Saver(name.to_string());
    let Some((lw, lh)) = app.surface_logical(&role) else { return };
    let (w, h) = (lw as f32, lh as f32);
    let p = params(app);
    let Some(o) = app.ui.saver.outs.get_mut(name) else { return };
    let dt = o.last.map_or(33.0, |t| t.elapsed().as_secs_f32() * 1000.0);
    o.last = Some(Instant::now());
    let fresh = o.sim.as_ref().is_none_or(|s| s.size() != (w, h));
    if fresh {
        o.sim = Some(Saver::new(&app.theme, w, h, p, seed()));
    }
    let sim = o.sim.as_mut().expect("sim");
    sim.set_params(p);
    sim.step(dt);
    let sim = o.sim.take().expect("sim");
    let col = Colors::of(&app.theme);
    let clock = app.core.config.screensaver.clock.then(clock_text);
    app.request_frame(&role);
    let painted = app.present(&role, |_, c, w, h| {
        sim.draw(c, &col);
        if let Some((t, d)) = &clock {
            luneo_render::saver::clock(c, w, h, t, d, &col);
        }
        Default::default()
    });
    let o = app.ui.saver.outs.get_mut(name).expect("out");
    o.sim = Some(sim);
    if painted {
        o.waiting = true;
        app.ui.saver.frames += 1;
    }
}

fn seed() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)
}

/// Time (`14:32`) and date (`Monday 7 December`).
pub fn clock_text() -> (String, String) {
    // SAFETY: time/localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const MONTHS: [&str; 12] =
        ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    (
        format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
        format!("{} {} {}", DAYS[tm.tm_wday.clamp(0, 6) as usize], tm.tm_mday, MONTHS[tm.tm_mon.clamp(0, 11) as usize]),
    )
}

/// Offscreen frames for visual checks (`panel.snapshot`): the network after `secs` simulated
/// seconds, at `w` × `h`.
pub fn snapshot(app: &mut App, w: f32, h: f32, scale: f32, secs: f32) -> Result<(u32, u32, Vec<u8>), String> {
    let mut sim = Saver::new(&app.theme, w, h, params(app), 7);
    let mut t = 0.0;
    while t < secs * 1000.0 {
        sim.step(33.0);
        t += 33.0;
    }
    let col = Colors::of(&app.theme);
    let clock = app.core.config.screensaver.clock.then(clock_text);
    app.snapshot_with(w, h, scale, |_, c| {
        sim.draw(c, &col);
        if let Some((t, d)) = &clock {
            luneo_render::saver::clock(c, w, h, t, d, &col);
        }
    })
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.saver;
    json!({
        "shown": s.shown.is_some(),
        "outputs": s.outs.keys().collect::<Vec<_>>(),
        "running": s.timer.is_some(),
        "frames": s.frames,
        "fps": fps(app),
        "params": app.core.config.screensaver,
    })
}
