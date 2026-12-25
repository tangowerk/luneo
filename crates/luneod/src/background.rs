//! The luneo surface (B-199, 2026-12-19: no wallpaper any more): one layer surface per output on
//! the background layer in the frame's colour, so the frame covers the whole screen and the apps
//! lie inside it. A theme switch crossfades from the old colour; otherwise nothing is committed.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Rgba;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};
use crate::hits::Hits;
use crate::surface::{SILENT, Surface};
use crate::theme::Theme;

/// The background of an output.
pub static SURFACE: Surface = Surface { draw: redraw, ..SILENT };

/// Repaint interval while fading (closer frames wait for the compositor's late buffer release).
const FADE_FRAME: Duration = Duration::from_millis(25);

/// Backdrop colours.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Proc {
    pub top: Rgba,
    pub bottom: Rgba,
    pub glow: Rgba,
    /// The chart of the world where no app is (coast and grid): the Wopr theme. Drawn by crate::panel::empty.
    pub chart: Option<(Rgba, Rgba)>,
}

#[derive(Default)]
pub struct Bg {
    cur: Option<Proc>,
    /// Shown underneath while `cur` fades in.
    prev: Option<Proc>,
    fade: Option<Instant>,
    anim: Option<RegistrationToken>,
}

/// The surface's colours for a theme: flat, the frame's colour (2026-12-19: the luneo frame
/// covers the whole screen, apps have their place inside it; no picture, no gradient).
pub fn procedural(t: &Theme) -> Proc {
    let base = Rgba(t.surface.0, t.surface.1, t.surface.2, 255);
    let chart = (t.name == crate::theme::ThemeName::Wopr).then(|| (t.line_strong.with_alpha(0.55), t.line.with_alpha(0.45)));
    Proc { top: base, bottom: base, glow: Rgba(0, 0, 0, 0), chart }
}

pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

fn roles(app: &App) -> Vec<Role> {
    app.roles().into_iter().filter(|r| matches!(r, Role::Background(_))).collect()
}

/// Matches surfaces to outputs and the colours to the theme. Cheap when nothing changed.
pub fn sync(app: &mut App) {
    if !app.ready() {
        return;
    }
    let outputs = app.user_output_names();
    for r in roles(app) {
        if let Role::Background(n) = &r
            && !outputs.contains(n)
        {
            app.destroy(&r);
        }
    }
    if outputs.is_empty() {
        stop_anim(app);
        let bg = &mut app.bg;
        (bg.cur, bg.prev, bg.fade) = (None, None, None);
        return;
    }
    for name in outputs {
        let role = Role::Background(name.clone());
        if app.has_surface(&role) {
            continue;
        }
        let spec = Spec {
            layer: Layer::Background,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            size: (0, 0),
            margin: [0; 4],
            keyboard: KeyboardInteractivity::None,
            input: false,
            namespace: "luneo-background",
            output: Some(name),
            // One colour: a 1x1 picture stretched over the output, not one of the output's size.
            tiny: true,
        };
        app.place(role.clone(), spec);
    }
    let want = procedural(&app.theme);
    if app.bg.cur == Some(want) {
        return;
    }
    stop_anim(app);
    let fade_ms = app.core.config.background.fade_ms;
    app.bg.prev = app.bg.cur.replace(want).filter(|_| fade_ms > 0);
    app.bg.fade = app.bg.prev.is_some().then(Instant::now);
    redraw_all(app);
    if app.bg.fade.is_some() {
        tick(app);
    }
}

fn fade_t(app: &App) -> f32 {
    let Some(start) = app.bg.fade else { return 1.0 };
    let ms = app.core.config.background.fade_ms.max(1) as f32;
    (start.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0)
}

fn tick(app: &mut App) {
    if fade_t(app) >= 1.0 {
        app.bg.fade = None;
        app.bg.prev = None;
        return;
    }
    app.bg.anim = app
        .handle()
        .insert_source(Timer::from_duration(FADE_FRAME), |_, _, app: &mut App| {
            app.bg.anim = None;
            redraw_all(app);
            tick(app);
            TimeoutAction::Drop
        })
        .ok();
}

fn stop_anim(app: &mut App) {
    if let Some(t) = app.bg.anim.take() {
        app.handle().remove(t);
    }
}

fn redraw_all(app: &mut App) {
    for r in roles(app) {
        if app.surface_px(&r).is_some() {
            redraw(app, &r);
        }
    }
}

/// Paints one output's luneo surface (configure, scale change, fade frame).
pub fn redraw(app: &mut App, role: &Role) {
    let Some(cur) = app.bg.cur else { return };
    let prev = app.bg.prev;
    let t = fade_t(app);
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    app.present(role, |_, c, w, h| {
        if let Some(p) = prev {
            c.rect(0.0, 0.0, w, h, p.top);
        }
        c.set_alpha(if prev.is_some() { ease } else { 1.0 });
        c.rect(0.0, 0.0, w, h, cur.top);
        c.set_alpha(1.0);
        Hits::default()
    });
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let bg = &app.bg;
    serde_json::json!({
        "shown": bg.cur.is_some(),
        "fading": bg.fade.is_some(),
        "outputs": roles(app).iter().filter_map(|r| match r { Role::Background(n) => Some(n.clone()), _ => None }).collect::<Vec<_>>(),
    })
}
