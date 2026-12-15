//! Desktop background: one layer surface per output on the background layer, the same image on
//! all of them, scaled to cover (decoded at each output's pixel size). A change crossfades from
//! the old image once the new one is decoded; otherwise nothing is committed. Themes without an
//! image (and failed files) get a procedural backdrop from the theme colours (shader, no file).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, ImageKey, Rgba};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};
use crate::panel::Hits;
use crate::theme::Theme;

/// Repaint interval while fading (closer frames wait for the compositor's late buffer release).
const FADE_FRAME: Duration = Duration::from_millis(25);

/// Procedural backdrop colours.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Proc {
    pub top: Rgba,
    pub bottom: Rgba,
    pub glow: Rgba,
}

/// What the background shows.
#[derive(Clone, PartialEq, Debug)]
pub enum Source {
    Image(PathBuf),
    Procedural(Proc),
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Source::Image(p) => p.display().to_string(),
            Source::Procedural(_) => "procedural".into(),
        }
    }
}

#[derive(Default)]
pub struct Bg {
    cur: Option<Source>,
    /// Shown underneath while `cur` loads and fades in.
    prev: Option<Source>,
    /// `cur` is still decoding: `prev` (or nothing) stays on screen.
    loading: bool,
    fade: Option<Instant>,
    anim: Option<RegistrationToken>,
    /// Background textures kept out of the image budget.
    pinned: Vec<ImageKey>,
}

impl Bg {
    /// The shown background as a picker choice.
    pub fn current_pick(&self) -> Option<crate::themes::Pick> {
        match self.cur.as_ref()? {
            Source::Image(p) => Some(crate::themes::Pick::File(p.clone())),
            Source::Procedural(_) => Some(crate::themes::Pick::Procedural),
        }
    }
}

/// Procedural colours for a theme.
pub fn procedural(t: &Theme) -> Proc {
    let base = Rgba(t.surface.0, t.surface.1, t.surface.2, 255);
    let mix = |c: Rgba, o: Rgba, f: f32| {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * f).round() as u8;
        Rgba(m(c.0, o.0), m(c.1, o.1), m(c.2, o.2), 255)
    };
    Proc {
        top: mix(base, Rgba(255, 255, 255, 255), 0.05),
        bottom: mix(base, Rgba(0, 0, 0, 255), 0.5),
        glow: Rgba(t.accent.0, t.accent.1, t.accent.2, 34),
    }
}

/// The background the shown theme picks (last pick, its default, else procedural).
pub fn theme_default(app: &App) -> Source {
    let pick = crate::themes::load(&app.theme_id).map(|d| crate::themes::background_for(&d));
    match pick {
        Ok(crate::themes::Pick::File(p)) => Source::Image(p),
        _ => Source::Procedural(procedural(&app.theme)),
    }
}

pub fn expand(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(rest),
        None => PathBuf::from(path),
    }
}

/// What the config and theme ask for now.
fn wanted(app: &App) -> Source {
    let path = &app.core.config.background.path;
    if !path.is_empty() {
        let p = expand(path);
        if p.is_file() {
            return Source::Image(p);
        }
        eprintln!("luneod: background.path {path}: not a file, using the theme's background");
    }
    theme_default(app)
}

fn roles(app: &App) -> Vec<Role> {
    app.roles().into_iter().filter(|r| matches!(r, Role::Background(_))).collect()
}

/// Matches surfaces to outputs and the shown source to config + theme. Cheap when nothing changed.
pub fn sync(app: &mut App) {
    if !app.ready() {
        return;
    }
    let outputs = if app.core.config.background.enabled { app.user_output_names() } else { Vec::new() };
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
        (bg.cur, bg.prev, bg.loading, bg.fade) = (None, None, false, None);
        repin(app);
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
            tiny: false,
        };
        app.place(role, spec);
    }
    let want = wanted(app);
    if app.bg.cur.as_ref() != Some(&want) {
        show(app, want);
    }
}

/// Switches to `src`: decodes it for every output, then crossfades (or shows it at once).
pub fn show(app: &mut App, src: Source) {
    let bg = &mut app.bg;
    if bg.cur.as_ref() == Some(&src) {
        return;
    }
    // Mid-load the old picture is still `prev`; mid-fade the new one becomes the old one.
    if !bg.loading {
        bg.prev = bg.cur.take();
    }
    bg.cur = Some(src);
    bg.loading = true;
    bg.fade = None;
    stop_anim(app);
    request(app);
    check(app);
}

fn key_for(app: &App, src: &Source, role: &Role) -> Option<ImageKey> {
    let Source::Image(p) = src else { return None };
    let (w, h) = app.surface_px(role)?;
    Some((app.images.file(p), w, h))
}

/// Asks the image worker for the current image at each output's size.
fn request(app: &mut App) {
    let Some(src) = app.bg.cur.clone() else { return };
    let missing: Vec<ImageKey> =
        roles(app).iter().filter_map(|r| key_for(app, &src, r)).filter(|k| !app.has_image(*k)).collect();
    if !missing.is_empty() {
        app.request_images(missing);
    }
}

/// Finishes loading once every sized surface has its image (a failed file falls back to the
/// procedural backdrop).
fn check(app: &mut App) {
    if !app.bg.loading {
        return;
    }
    let Some(src) = app.bg.cur.clone() else { return };
    let rs = roles(app);
    let keys: Vec<ImageKey> = rs.iter().filter_map(|r| key_for(app, &src, r)).collect();
    if keys.iter().any(|k| app.images.is_failed(*k)) {
        if let Source::Image(p) = &src {
            eprintln!("luneod: background {}: cannot load, using a procedural one", p.display());
        }
        app.bg.cur = Some(Source::Procedural(procedural(&app.theme)));
        return check(app);
    }
    let sized = rs.iter().filter(|r| app.surface_px(r).is_some()).count();
    if sized == 0 || !keys.iter().all(|k| app.has_image(*k)) {
        return;
    }
    let bg = &mut app.bg;
    bg.loading = false;
    let fade_ms = app.core.config.background.fade_ms;
    if bg.prev.is_some() && fade_ms > 0 {
        bg.fade = Some(Instant::now());
    } else {
        bg.prev = None;
    }
    repin(app);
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
        repin(app);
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

/// Pins the textures of what is shown, drops the background textures nothing shows any more.
fn repin(app: &mut App) {
    let rs = roles(app);
    let mut keep = Vec::new();
    for src in [app.bg.cur.clone(), app.bg.prev.clone()].into_iter().flatten() {
        keep.extend(rs.iter().filter_map(|r| key_for(app, &src, r)));
    }
    let old = std::mem::take(&mut app.bg.pinned);
    for k in old.iter().filter(|k| !keep.contains(k)) {
        app.drop_image(*k);
    }
    for k in &keep {
        app.pin_image(*k);
    }
    app.bg.pinned = keep;
}

fn redraw_all(app: &mut App) {
    for r in roles(app) {
        if app.surface_px(&r).is_some() {
            redraw(app, &r);
        }
    }
}

fn paint_src(app: &App, c: &mut Canvas, src: &Source, w: f32, h: f32) -> bool {
    match src {
        Source::Image(p) => c.image(0.0, 0.0, w, h, 0.0, app.images.file(p)),
        Source::Procedural(pr) => {
            c.backdrop(0.0, 0.0, w, h, pr.top, pr.bottom, pr.glow);
            true
        }
    }
}

/// The shown background at output size into another surface of that size (the island map's
/// sea). False when there is none yet.
pub fn paint_backdrop(app: &App, c: &mut Canvas, w: f32, h: f32) -> bool {
    match &app.bg.cur {
        Some(src) if !app.bg.loading => paint_src(app, c, src, w, h),
        _ => false,
    }
}

/// Paints one output's background (configure, scale change, fade frame).
pub fn redraw(app: &mut App, role: &Role) {
    let bg = &app.bg;
    if bg.cur.is_none() || (bg.loading && bg.prev.is_none()) {
        // Nothing to show yet: stay unmapped; the image request goes out now that the size is known.
        request(app);
        check(app);
        return;
    }
    let t = fade_t(app);
    let ease = 1.0 - (1.0 - t) * (1.0 - t);
    app.present(role, |app, c, w, h| {
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
        let bg = &app.bg;
        if let Some(p) = &bg.prev {
            paint_src(app, c, p, w, h);
        }
        if !bg.loading
            && let Some(cur) = &bg.cur
        {
            c.set_alpha(if bg.prev.is_some() { ease } else { 1.0 });
            paint_src(app, c, cur, w, h);
            c.set_alpha(1.0);
        }
        Hits::default()
    });
    if app.bg.loading {
        request(app);
        check(app);
    }
}

/// An image finished decoding (`ok`: it is uploaded).
pub fn image_done(app: &mut App, key: ImageKey) {
    let Some(src) = app.bg.cur.clone() else { return };
    let rs = roles(app);
    let mine = rs.iter().find(|r| key_for(app, &src, r) == Some(key)).cloned();
    let Some(role) = mine else { return };
    if app.has_image(key) && !app.bg.pinned.contains(&key) {
        app.pin_image(key);
        app.bg.pinned.push(key);
    }
    if app.bg.loading {
        check(app);
    } else {
        redraw(app, &role); // a size change re-decoded it
    }
}

/// Introspection.
pub fn state(app: &App) -> serde_json::Value {
    let bg = &app.bg;
    serde_json::json!({
        "enabled": app.core.config.background.enabled,
        "source": bg.cur.as_ref().map(Source::describe),
        "previous": bg.prev.as_ref().map(Source::describe),
        "loading": bg.loading,
        "fading": bg.fade.is_some(),
        "outputs": roles(app).iter().filter_map(|r| match r { Role::Background(n) => Some(n.clone()), _ => None }).collect::<Vec<_>>(),
        "pinned": bg.pinned.len(),
    })
}
