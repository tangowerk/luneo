//! Native capture (M8e): live selection overlay, screenshots, colour picker, OCR, ask AI, and
//! screen images for agents.
//!
//! Print opens one overlay per output (no frozen image: the capture runs after the selection,
//! with the overlay hidden). Click = window, drag = region, Enter = monitor under the pointer,
//! 3 / 5 = that monitor after a countdown, Esc = cancel; S/T/A/C switch between screenshot,
//! text (OCR), ask AI and colour. The colour mode grabs the outputs once when it starts and
//! picks from that image (magnifier with pixel grid).

pub mod agent;
pub mod clip;
pub mod convert;
pub mod launch;
pub mod preview;
pub mod testmon;
pub mod testwm;
pub mod testseat;
pub mod control;
pub mod edit;
pub mod out;
pub mod video;
pub mod watch;
pub mod wl;
pub mod portal;
pub mod portalcast;
pub mod wmlayout;

use std::collections::HashMap;
use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::{Canvas, Font, Rgba};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::panel::{Hit, Hits};
use wl::{Shot, Source};

/// After the overlay is unmapped: time for the compositor to draw a frame without it.
const SETTLE: Duration = Duration::from_millis(90);
/// Pointer travel (logical px) below which a press + release is a click.
const CLICK_SLOP: f64 = 4.0;
/// Overlay repaints at most this often (frames closer together wait for a buffer release).
const FRAME: Duration = Duration::from_millis(16);
/// Magnifier: source pixels per side and the size of one magnified pixel (physical).
const MAG_N: u32 = 11;
const MAG_CELL: u32 = 12;
const MAG_KEY: u64 = 0x3c41_5054_5552_4501;

/// What a capture is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Shot,
    /// Screenshot straight into the annotation editor (M8i).
    Edit,
    Text,
    Ask,
    /// Ask AI with a fixed question: explain what the picture shows (B-032).
    Explain,
    /// Ask AI with a fixed question: translate the text in the picture (B-032).
    Translate,
    Color,
    /// Video recording (M8g).
    Rec,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "screenshot" | "shot" => Some(Mode::Shot),
            "edit" | "annotate" => Some(Mode::Edit),
            "text" | "ocr" => Some(Mode::Text),
            "ask" => Some(Mode::Ask),
            "explain" => Some(Mode::Explain),
            "translate" => Some(Mode::Translate),
            "color" | "colour" => Some(Mode::Color),
            "record" | "video" => Some(Mode::Rec),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Mode::Shot => "Screenshot",
            Mode::Edit => "Edit",
            Mode::Text => "Text",
            Mode::Ask => "Ask AI",
            Mode::Explain => "Explain",
            Mode::Translate => "Translate",
            Mode::Color => "Colour",
            Mode::Rec => "Record",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Mode::Shot => "S",
            Mode::Edit => "E",
            Mode::Text => "T",
            Mode::Ask => "A",
            Mode::Explain => "X",
            Mode::Translate => "L",
            Mode::Color => "C",
            Mode::Rec => "R",
        }
    }
}

/// An output as the overlay sees it (global logical layout).
#[derive(Clone, Debug)]
pub(crate) struct Out {
    pub(crate) name: String,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) w: f64,
    pub(crate) h: f64,
    pub(crate) scale: f64,
}

impl Out {
    pub(crate) fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// A window on a visible workspace (global logical).
#[derive(Clone, Debug)]
pub struct Win {
    pub stable: String,
    pub address: String,
    pub class: String,
    pub title: String,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Win {
    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// x, y, w, h (global logical).
type Rect = (f64, f64, f64, f64);

/// The open selection overlay.
struct Sel {
    mode: Mode,
    outs: Vec<Out>,
    /// Topmost first.
    wins: Vec<Win>,
    /// Pointer (global logical).
    ptr: Option<(f64, f64)>,
    press: Option<(f64, f64)>,
    /// Colour format shown (hex, rgb(), hsl()).
    fmt: u8,
    /// Colour mode: the outputs grabbed when it started.
    frozen: HashMap<String, Shot>,
    /// Colour mode: grabs still running.
    freezing: usize,
    /// Record mode: desktop audio / microphone / webcam.
    audio: video::AudioChoice,
    /// A video device exists (W offered).
    has_cam: bool,
    /// Delay chosen in the bar (0, 3 or 5 s) for screenshot, edit and text.
    delay: u32,
    /// Webcam box held: grab offset and the frame it sits in (global logical).
    cam_grab: Option<((f64, f64), Rect)>,
    last_frame: Option<Instant>,
    frame_timer: Option<RegistrationToken>,
    dirty: Vec<String>,
}

/// A finished selection.
#[derive(Clone, Debug)]
pub enum Area {
    Output(String),
    /// Output and a rectangle in its physical pixels (x, y, w, h).
    Region(String, (u32, u32, u32, u32)),
    Window(Win),
}

/// Countdown before a delayed capture.
struct Pill {
    left: u32,
    timer: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct Cap {
    pub wl: wl::Wl,
    sel: Option<Sel>,
    pill: Option<Pill>,
    /// Pending capture after a countdown: mode and area.
    delayed: Option<(Mode, Area)>,
    /// Audio choice for the next recording (from the overlay).
    rec_audio: video::AudioChoice,
    /// Screenshot toasts: notification id → file.
    pub shots: HashMap<u32, std::path::PathBuf>,
    pub agent: agent::Agent,
    pub ctl: control::Control,
    pub video: video::Video,
    pub convert: convert::Convert,
    pub launch: launch::Launch,
    pub testmon: testmon::TestMon,
    pub preview: preview::Previews,
    pub edit: edit::Edits,
    pub a11y: crate::a11y::A11y,
    /// Takes the next picked colour instead of the clipboard (the setup's colour editor).
    pub on_color: Option<Box<dyn FnOnce(&mut App, [u8; 3])>>,
    /// Takes the next selected area instead of capturing it (the portal's region choice).
    pub on_area: Option<Box<dyn FnOnce(&mut App, Area)>>,
    /// Runs when the overlay closes without a pick (the portal answers "cancelled").
    pub on_cancel: Option<Box<dyn FnOnce(&mut App)>>,
    pub portal: portal::Portal,
    pub portal_casts: portalcast::Casts,
}

impl Cap {
    pub fn new(wl: wl::Wl, ctl: control::Control) -> Cap {
        Cap { wl, ctl, rec_audio: video::audio_choice(), ..Default::default() }
    }

    pub fn open(&self) -> bool {
        self.sel.is_some() || self.pill.is_some()
    }
}

// ---------------------------------------------------------------------------------------------
// Layout from Hyprland

pub(crate) fn outputs(app: &App) -> Vec<Out> {
    if wmlayout::on(app) {
        return wmlayout::outputs(app);
    }
    let names = app.output_names();
    app.core
        .hypr
        .as_ref()
        .map(|h| h.model.monitors.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|m| names.contains(&m.name) && (m.mirror_of.is_empty() || m.mirror_of == "none"))
        .map(|m| {
            let (w, h) = app.output_size(Some(&m.name)).map_or(
                (m.width as f64 / m.scale.max(0.1), m.height as f64 / m.scale.max(0.1)),
                |(w, h)| (w as f64, h as f64),
            );
            Out { name: m.name, x: m.x as f64, y: m.y as f64, w, h, scale: m.scale.max(0.1) }
        })
        .collect()
}

/// The output `name`: one of the layout's, else luneo-wm's virtual test output of that name (it lies
/// outside the layout). Never falls back to another output.
pub(crate) fn output_named(app: &App, name: &str) -> Option<Out> {
    pick_output(outputs(app), name, || testwm::out(app, name))
}

fn pick_output(outs: Vec<Out>, name: &str, virt: impl FnOnce() -> Option<Out>) -> Option<Out> {
    outs.into_iter().find(|o| o.name == name).or_else(virt)
}

/// [`outputs`] the user looks at: without agents' test monitors (B-039: the selection overlay
/// and recording pills must not land there).
pub(crate) fn user_outputs(app: &App) -> Vec<Out> {
    let mut v = outputs(app);
    v.retain(|o| !testmon::is_test(&o.name));
    v
}

/// Windows on the visible workspaces, topmost first (B-074). Hyprland lists its windows in
/// stacking order, bottom first (a raise moves a window to the end, also without focus); an
/// open special workspace lies above the normal one, and within a workspace fullscreen, pinned
/// and floating windows above tiled ones.
pub fn windows(app: &App) -> Vec<Win> {
    if wmlayout::on(app) {
        return wmlayout::windows(app);
    }
    let Some(h) = app.core.hypr.as_ref() else { return Vec::new() };
    let visible: Vec<i64> = h.model.monitors.iter().map(|m| m.active_workspace.id).collect();
    let special: Vec<&str> =
        h.model.monitors.iter().map(|m| m.special_workspace.name.as_str()).filter(|n| !n.is_empty()).collect();
    let cl = h.clients().unwrap_or_default();
    let mut cl: Vec<(usize, crate::wintypes::Client)> = cl
        .into_iter()
        .enumerate()
        .filter(|(_, c)| {
            let on_special = matches!(&c.place, crate::wintypes::Place::Special(n) if special.contains(&n.as_str()));
            c.mapped && !c.hidden && (on_special || c.place.id().is_some_and(|i| visible.contains(&i))) && c.size.0 > 0 && c.size.1 > 0
        })
        .collect();
    cl.sort_by_key(|(i, c)| {
        let on_special = matches!(&c.place, crate::wintypes::Place::Special(n) if special.contains(&n.as_str()));
        (!on_special, !c.full.on(), !c.pinned, !c.floating, std::cmp::Reverse(*i))
    });
    cl.into_iter()
        .map(|(_, c)| c)
        .map(|c| Win {
            stable: c.stable_id,
            address: c.address,
            class: c.class,
            title: c.title,
            x: c.at.0 as f64,
            y: c.at.1 as f64,
            w: c.size.0 as f64,
            h: c.size.1 as f64,
        })
        .collect()
}

fn focused_output(app: &App) -> Option<String> {
    app.output.clone().or_else(|| app.user_output_names().into_iter().next())
}

// ---------------------------------------------------------------------------------------------
// Start

/// What `capture.start` asks for.
#[derive(Clone, Debug)]
pub enum Target {
    /// The selection overlay.
    Select,
    /// An output (None: the focused one).
    Monitor(Option<String>),
    /// The active window.
    Window,
}

/// Starts a capture (overlay, or directly) in `mode`, optionally after `delay` seconds.
pub fn start(app: &mut App, mode: Mode, target: Target, delay: u32) -> Result<(), String> {
    if !app.cap.wl.available() {
        return Err("the compositor offers no ext-image-copy-capture".into());
    }
    if mode == Mode::Rec && video::running(app) {
        video::stop(app);
        return Ok(());
    }
    if app.cap.open() {
        cancel(app);
    }
    // An open panel stays (screenshots of it); captures started from the panel close it there.
    match target {
        Target::Select => open_overlay(app, mode),
        Target::Monitor(name) => {
            let name = name.or_else(|| focused_output(app)).ok_or("no output")?;
            if !app.output_names().contains(&name) {
                return Err(format!("no output {name}"));
            }
            take(app, mode, Area::Output(name), delay);
        }
        Target::Window => {
            let addr = wmlayout::active_window(app);
            let win = windows(app).into_iter().find(|w| Some(&w.address) == addr.as_ref()).ok_or("no active window")?;
            take(app, mode, Area::Window(win), delay);
        }
    }
    Ok(())
}

fn overlay_spec(name: &str, keyboard: bool) -> Spec {
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        size: (0, 0),
        margin: [0; 4],
        keyboard: if keyboard { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None },
        input: true,
        namespace: "luneo-capture",
        output: Some(name.to_string()),
        tiny: false,
    }
}

fn open_overlay(app: &mut App, mode: Mode) {
    let outs = user_outputs(app);
    let focus = focused_output(app);
    let wins = windows(app);
    app.cap.sel = Some(Sel {
        mode: Mode::Shot,
        outs: outs.clone(),
        wins,
        ptr: None,
        press: None,
        fmt: 0,
        frozen: HashMap::new(),
        freezing: 0,
        audio: video::audio_choice(),
        has_cam: video::has_camera(app),
        delay: 0,
        cam_grab: None,
        last_frame: None,
        frame_timer: None,
        dirty: Vec::new(),
    });
    if mode == Mode::Color {
        // Grab first, then show the overlay (it would be in the image otherwise).
        freeze(app, true);
        return;
    }
    set_mode(app, mode);
    map_overlay(app, focus.as_deref());
}

fn map_overlay(app: &mut App, focus: Option<&str>) {
    let Some(sel) = &app.cap.sel else { return };
    let names: Vec<String> = sel.outs.iter().map(|o| o.name.clone()).collect();
    let focus = focus.map(String::from).or_else(|| names.first().cloned());
    for n in names {
        let kb = Some(&n) == focus.as_ref();
        app.place(Role::Capture(n.clone()), overlay_spec(&n, kb));
    }
}

/// The overlay shows the webcam box: run the camera preview helper, else stop it.
fn sync_preview(app: &mut App) {
    let want = app.cap.sel.as_ref().is_some_and(|s| s.mode == Mode::Rec && s.audio.camera && s.has_cam);
    video::preview_want(app, want);
}

/// A new webcam preview frame for the overlay.
pub(super) fn cam_pic_changed(app: &mut App) {
    if app.cap.sel.as_ref().is_some_and(|s| s.mode == Mode::Rec && s.audio.camera) {
        redraw_all(app);
    }
}

fn set_mode(app: &mut App, mode: Mode) {
    let Some(sel) = &mut app.cap.sel else { return };
    if sel.mode == mode {
        return;
    }
    sel.mode = mode;
    sync_preview(app);
    let Some(sel) = &mut app.cap.sel else { return };
    if mode == Mode::Color && sel.frozen.is_empty() && sel.freezing == 0 {
        // Hide, grab every output, show again.
        unmap_overlay(app);
        let t = app.handle().insert_source(Timer::from_duration(SETTLE), |_, _, app: &mut App| {
            freeze(app, true);
            TimeoutAction::Drop
        });
        if t.is_err() {
            cancel(app);
        }
        return;
    }
    redraw_all(app);
}

/// Grabs every output for the colour picker; maps the overlay when all are in.
fn freeze(app: &mut App, show: bool) {
    let Some(sel) = &mut app.cap.sel else { return };
    sel.mode = Mode::Color;
    let names: Vec<String> = sel.outs.iter().map(|o| o.name.clone()).collect();
    sel.freezing = names.len();
    for n in names {
        let name = n.clone();
        wl::grab(
            app,
            Source::Output(n),
            false,
            Box::new(move |app: &mut App, r| {
                let Some(sel) = &mut app.cap.sel else { return };
                sel.freezing = sel.freezing.saturating_sub(1);
                match r {
                    Ok(s) => {
                        sel.frozen.insert(name, s);
                    }
                    Err(e) => eprintln!("luneod: colour picker: {e}"),
                }
                if sel.freezing == 0 && show {
                    let focus = focused_output(app);
                    map_overlay(app, focus.as_deref());
                }
            }),
        );
    }
}

fn unmap_overlay(app: &mut App) {
    for r in app.roles() {
        if matches!(r, Role::Capture(_)) {
            app.unmap(&r);
        }
    }
}

/// Closes the overlay and any countdown without capturing.
pub fn cancel(app: &mut App) {
    app.cap.on_color = None;
    app.cap.on_area = None;
    if let Some(f) = app.cap.on_cancel.take() {
        f(app);
    }
    video::preview_want(app, false);
    if let Some(mut sel) = app.cap.sel.take()
        && let Some(t) = sel.frame_timer.take()
    {
        app.handle().remove(t);
    }
    if let Some(mut p) = app.cap.pill.take()
        && let Some(t) = p.timer.take()
    {
        app.handle().remove(t);
    }
    app.cap.delayed = None;
    unmap_overlay(app);
    app.unmap(&Role::CapturePill);
    app.drop_image((MAG_KEY, MAG_N * MAG_CELL, MAG_N * MAG_CELL));
}

// ---------------------------------------------------------------------------------------------
// Taking the picture

/// Captures `area` for `mode` (after `delay` seconds with a countdown).
fn take(app: &mut App, mode: Mode, area: Area, delay: u32) {
    if let Some(f) = app.cap.on_area.take() {
        app.cap.sel = None;
        app.cap.on_cancel = None;
        unmap_overlay(app);
        f(app, area);
        return;
    }
    // Frees the camera for luneo-rec (it retries while the helper lets go).
    video::preview_want(app, false);
    let sel = app.cap.sel.take();
    if let Some(s) = &sel {
        app.cap.rec_audio = s.audio;
    }
    let had_overlay = sel.is_some();
    unmap_overlay(app);
    if delay > 0 {
        let output = match &area {
            Area::Output(n) | Area::Region(n, _) => n.clone(),
            Area::Window(_) => focused_output(app).unwrap_or_default(),
        };
        app.cap.delayed = Some((mode, area));
        app.cap.pill = Some(Pill { left: delay, timer: None });
        app.place(Role::CapturePill, pill_spec(app, &output));
        tick_pill(app);
        return;
    }
    let wait = if had_overlay { SETTLE } else { Duration::ZERO };
    let t = app.handle().insert_source(Timer::from_duration(wait), move |_, _, app: &mut App| {
        grab_area(app, mode, area.clone());
        TimeoutAction::Drop
    });
    if let Err(e) = t {
        eprintln!("luneod: capture timer: {e}");
    }
}

fn pill_spec(app: &App, output: &str) -> Spec {
    let t = &app.theme;
    let h = (t.fs_large * 2.6).round() as u32;
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP,
        size: (h * 2, h),
        margin: [(t.pad * 3.0) as i32, 0, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: false,
        namespace: "luneo-capture",
        output: Some(output.to_string()),
        tiny: false,
    }
}

fn tick_pill(app: &mut App) {
    let Some(p) = &mut app.cap.pill else { return };
    if p.left == 0 {
        app.cap.pill = None;
        app.unmap(&Role::CapturePill);
        if let Some((mode, area)) = app.cap.delayed.take() {
            let t = app.handle().insert_source(Timer::from_duration(SETTLE), move |_, _, app: &mut App| {
                grab_area(app, mode, area.clone());
                TimeoutAction::Drop
            });
            if let Err(e) = t {
                eprintln!("luneod: capture timer: {e}");
            }
        }
        return;
    }
    if app.is_mapped(&Role::CapturePill) {
        draw_pill(app);
    }
    let t = app.handle().insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, app: &mut App| {
        if let Some(p) = &mut app.cap.pill {
            p.timer = None;
            p.left -= 1;
            tick_pill(app);
        }
        TimeoutAction::Drop
    });
    if let Some(p) = &mut app.cap.pill {
        p.timer = t.ok();
    }
}

/// Grabs the pixels of `area` and hands them on (or records it).
fn grab_area(app: &mut App, mode: Mode, area: Area) {
    if mode == Mode::Rec {
        let audio = app.cap.rec_audio;
        if let Err(e) = video::start(app, area, audio, None, None, None, None) {
            out::failed(app, &e);
        }
        return;
    }
    let (src, crop) = match &area {
        Area::Output(n) => (Source::Output(n.clone()), None),
        Area::Region(n, r) => (Source::Output(n.clone()), Some(*r)),
        Area::Window(w) => (Source::Window(w.stable.clone()), None),
    };
    let class = match &area {
        Area::Window(w) => Some(w.class.clone()),
        _ => None,
    };
    let fallback = area.clone();
    wl::grab(
        app,
        src,
        false,
        Box::new(move |app: &mut App, r| match r {
            Ok(shot) => {
                let shot = match crop {
                    Some(c) => crop_shot(&shot, c),
                    None => shot,
                };
                out::deliver(app, mode, shot, class);
            }
            Err(e) => {
                // A window that can't be captured on its own: cut it out of its output.
                if let Area::Window(w) = &fallback
                    && let Some((n, r)) = window_on_output(app, w)
                {
                    eprintln!("luneod: window capture: {e}; cropping from {n}");
                    grab_area(app, mode, Area::Region(n, r));
                    return;
                }
                out::failed(app, &e);
            }
        }),
    );
}

/// The output a window lies mostly on and its rectangle there (physical).
fn window_on_output(app: &App, w: &Win) -> Option<(String, (u32, u32, u32, u32))> {
    let outs = user_outputs(app);
    let (cx, cy) = (w.x + w.w / 2.0, w.y + w.h / 2.0);
    let o = outs.iter().find(|o| o.contains(cx, cy))?;
    let r = phys_rect(o, w.x - o.x, w.y - o.y, w.x - o.x + w.w, w.y - o.y + w.h);
    (r.2 > 0 && r.3 > 0).then(|| (o.name.clone(), r))
}

/// A rectangle from output-local logical corners to clamped physical pixels.
fn phys_rect(o: &Out, x0: f64, y0: f64, x1: f64, y1: f64) -> (u32, u32, u32, u32) {
    let (pw, ph) = ((o.w * o.scale).round(), (o.h * o.scale).round());
    let px = |v: f64, max: f64| (v * o.scale).round().clamp(0.0, max);
    let (a, b) = (px(x0.min(x1), pw), px(y0.min(y1), ph));
    let (c, d) = (px(x0.max(x1), pw), px(y0.max(y1), ph));
    (a as u32, b as u32, (c - a) as u32, (d - b) as u32)
}

pub fn crop_shot(s: &Shot, (x, y, w, h): (u32, u32, u32, u32)) -> Shot {
    let x = x.min(s.w);
    let y = y.min(s.h);
    let w = w.min(s.w - x).max(1);
    let h = h.min(s.h - y).max(1);
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * s.w + x) * 4) as usize;
        px.extend_from_slice(&s.px[start..start + (w * 4) as usize]);
    }
    Shot { w, h, px }
}

// ---------------------------------------------------------------------------------------------
// Input

/// Pointer / key events while the overlay is open. Returns whether they were ours.
pub fn input(app: &mut App, ev: &Input) -> bool {
    if control::input(app, ev) || video::input(app, ev) {
        return true;
    }
    if app.cap.sel.is_none() {
        return false;
    }
    match ev {
        Input::Enter(Role::Capture(n)) | Input::Motion(Role::Capture(n), ..) => {
            let (x, y) = match ev {
                Input::Motion(_, x, y) => (*x as f64, *y as f64),
                _ => match &app.pointer_at {
                    Some(p) => (p.x, p.y),
                    None => return true,
                },
            };
            motion(app, n, x, y);
        }
        Input::Click(Role::Capture(n), x, y) => {
            match app.hits(&Role::Capture(n.clone())).and_then(|h| h.at(*x, *y)).cloned() {
                Some(Hit::CapBar(b)) => {
                    bar_click(app, b);
                    return true;
                }
                Some(_) => return true,
                None => {}
            }
            let g = global(app, n, *x as f64, *y as f64);
            if let (Some(sel), Some(p)) = (&mut app.cap.sel, g)
                && let Some(f) = cam_frame(sel)
            {
                let (bx, by, bw, bh) = video::cam_box(f, sel.audio.cam_rect);
                if p.0 >= bx && p.0 < bx + bw && p.1 >= by && p.1 < by + bh {
                    sel.cam_grab = Some(((p.0 - bx, p.1 - by), f));
                    return true;
                }
            }
            if let Some(sel) = &mut app.cap.sel {
                sel.press = g;
                sel.ptr = g;
            }
            if app.cap.sel.as_ref().is_some_and(|s| s.mode == Mode::Color) {
                pick_color(app);
            }
        }
        Input::Release(Role::Capture(n), x, y) => {
            let g = global(app, n, *x as f64, *y as f64);
            if let Some(sel) = &mut app.cap.sel
                && sel.cam_grab.take().is_some()
            {
                video::save_audio_choice(sel.audio);
                redraw_all(app);
                return true;
            }
            release(app, g);
        }
        Input::Scroll(Role::Capture(_), dy) => {
            let Some(sel) = &mut app.cap.sel else { return true };
            if let Some(f) = cam_frame(sel) {
                sel.audio.cam_rect = video::cam_resized(f, sel.audio.cam_rect, *dy);
                video::save_audio_choice(sel.audio);
                redraw_all(app);
            }
        }
        Input::Key(k) => key(app, k),
        Input::KeyboardLeave => {}
        _ => return matches!(ev, Input::Leave(Role::Capture(_)) | Input::Scroll(Role::Capture(_), _)),
    }
    true
}

/// Output-local position → global logical.
fn global(app: &App, out: &str, x: f64, y: f64) -> Option<(f64, f64)> {
    let o = app.cap.sel.as_ref()?.outs.iter().find(|o| o.name == out)?;
    Some((o.x + x, o.y + y))
}

fn motion(app: &mut App, out: &str, x: f64, y: f64) {
    let Some(g) = global(app, out, x, y) else { return };
    let Some(sel) = &mut app.cap.sel else { return };
    if let Some(((dx, dy), f)) = sel.cam_grab {
        sel.ptr = Some(g);
        sel.audio.cam_rect = video::cam_moved(f, sel.audio.cam_rect, g.0 - dx, g.1 - dy);
        redraw_all(app);
        return;
    }
    let before = hover_of(sel);
    let old_out = sel.ptr.and_then(|p| sel.outs.iter().find(|o| o.contains(p.0, p.1)).map(|o| o.name.clone()));
    sel.ptr = Some(g);
    let new_out = sel.outs.iter().find(|o| o.contains(g.0, g.1)).map(|o| o.name.clone());
    let changed = sel.press.is_some() || sel.mode == Mode::Color || hover_of(sel) != before || old_out != new_out;
    if changed {
        let mut dirty: Vec<String> = sel.outs.iter().map(|o| o.name.clone()).collect();
        if sel.mode == Mode::Color && sel.press.is_none() {
            dirty.retain(|n| Some(n) == old_out.as_ref() || Some(n) == new_out.as_ref());
        }
        if sel.mode == Mode::Color {
            update_magnifier(app);
        }
        schedule(app, dirty);
    }
}

/// Index of the window under the pointer (no drag running).
fn hover_of(sel: &Sel) -> Option<usize> {
    let (x, y) = sel.ptr?;
    if sel.press.is_some() || sel.mode == Mode::Color {
        return None;
    }
    sel.wins.iter().position(|w| w.contains(x, y))
}

/// Record mode with the webcam on: the frame its box sits in (global logical): the held box's,
/// the dragged region, the window under the pointer, else the output under it.
fn cam_frame(sel: &Sel) -> Option<(f64, f64, f64, f64)> {
    if sel.mode != Mode::Rec || !sel.audio.camera || !sel.has_cam {
        return None;
    }
    if let Some((_, f)) = sel.cam_grab {
        return Some(f);
    }
    if let Some((a, b)) = dragging(sel) {
        let o = sel.outs.iter().find(|o| o.contains(a.0, a.1))?;
        let r = phys_rect(o, a.0 - o.x, a.1 - o.y, b.0 - o.x, b.1 - o.y);
        let s = o.scale;
        return Some((o.x + r.0 as f64 / s, o.y + r.1 as f64 / s, r.2 as f64 / s, r.3 as f64 / s));
    }
    if let Some(i) = hover_of(sel) {
        let w = &sel.wins[i];
        return Some((w.x, w.y, w.w, w.h));
    }
    let (x, y) = sel.ptr?;
    let o = sel.outs.iter().find(|o| o.contains(x, y))?;
    Some((o.x, o.y, o.w, o.h))
}

fn dragging(sel: &Sel) -> Option<((f64, f64), (f64, f64))> {
    let (a, b) = (sel.press?, sel.ptr?);
    ((a.0 - b.0).abs() >= CLICK_SLOP || (a.1 - b.1).abs() >= CLICK_SLOP).then_some((a, b))
}

fn release(app: &mut App, g: Option<(f64, f64)>) {
    let Some(sel) = &mut app.cap.sel else { return };
    if sel.mode == Mode::Color {
        return;
    }
    if let Some(g) = g {
        sel.ptr = Some(g);
    }
    let mode = sel.mode;
    if let Some((a, b)) = dragging(sel) {
        // Region on the output where the drag started.
        let Some(o) = sel.outs.iter().find(|o| o.contains(a.0, a.1)).cloned() else { return };
        let r = phys_rect(&o, a.0 - o.x, a.1 - o.y, b.0 - o.x, b.1 - o.y);
        sel.press = None;
        if r.2 < 2 || r.3 < 2 {
            redraw_all(app);
            return;
        }
        let d = delay_of(sel);
        take(app, mode, Area::Region(o.name, r), d);
        return;
    }
    let Some(p) = sel.press.take() else { return };
    let d = delay_of(sel);
    let area = match sel.wins.iter().find(|w| w.contains(p.0, p.1)) {
        Some(w) => Area::Window(w.clone()),
        None => match sel.outs.iter().find(|o| o.contains(p.0, p.1)) {
            Some(o) => Area::Output(o.name.clone()),
            None => return,
        },
    };
    take(app, mode, area, d);
}

/// Modes with a delay choice in the bar.
fn has_delay(mode: Mode) -> bool {
    matches!(mode, Mode::Shot | Mode::Edit | Mode::Text)
}

fn delay_of(sel: &Sel) -> u32 {
    if has_delay(sel.mode) { sel.delay } else { 0 }
}

/// A clickable spot of the mode bar (also reached by keys).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarHit {
    Mode(Mode),
    /// Take the whole monitor (like Enter).
    Monitor,
    /// 0 / 3 / 5 s; choosing the current one again turns it off.
    Delay(u32),
    /// Colour format: hex, rgb(), hsl().
    Format(u8),
    Desktop,
    Mic,
    Camera,
    Cancel,
}

fn bar_click(app: &mut App, b: BarHit) {
    let Some(sel) = &mut app.cap.sel else { return };
    match b {
        BarHit::Mode(m) => return set_mode(app, m),
        BarHit::Cancel => return cancel(app),
        BarHit::Monitor => {
            let (mode, d, here) = (sel.mode, delay_of(sel), pointer_output(sel));
            let Some(o) = here.or_else(|| focused_output(app)) else { return };
            return take(app, mode, Area::Output(o), d);
        }
        BarHit::Delay(d) => sel.delay = if sel.delay == d { 0 } else { d },
        BarHit::Format(f) => sel.fmt = f % 3,
        BarHit::Desktop | BarHit::Mic => {
            if b == BarHit::Desktop {
                sel.audio.desktop = !sel.audio.desktop;
            } else {
                sel.audio.mic = !sel.audio.mic;
            }
            video::save_audio_choice(sel.audio);
        }
        BarHit::Camera => {
            if !sel.has_cam {
                return;
            }
            sel.audio.camera = !sel.audio.camera;
            video::save_audio_choice(sel.audio);
            sync_preview(app);
        }
    }
    redraw_all(app);
}

fn pointer_output(sel: &Sel) -> Option<String> {
    let (x, y) = sel.ptr?;
    sel.outs.iter().find(|o| o.contains(x, y)).map(|o| o.name.clone())
}

fn key(app: &mut App, k: &KeyIn) {
    let Some(sel) = &app.cap.sel else { return };
    let mode = sel.mode;
    let out = pointer_output(sel).or_else(|| focused_output(app));
    match k.sym {
        Keysym::Escape => cancel(app),
        Keysym::Return | Keysym::KP_Enter if mode != Mode::Color => {
            if let Some(o) = out {
                let d = delay_of(sel);
                take(app, mode, Area::Output(o), d);
            }
        }
        Keysym::_3 | Keysym::_5 | Keysym::KP_3 | Keysym::KP_5 if has_delay(mode) => {
            let d = if matches!(k.sym, Keysym::_3 | Keysym::KP_3) { 3 } else { 5 };
            bar_click(app, BarHit::Delay(d));
        }
        Keysym::s | Keysym::S => set_mode(app, Mode::Shot),
        Keysym::e | Keysym::E => set_mode(app, Mode::Edit),
        Keysym::t | Keysym::T => set_mode(app, Mode::Text),
        Keysym::a | Keysym::A => set_mode(app, Mode::Ask),
        Keysym::x | Keysym::X => set_mode(app, Mode::Explain),
        Keysym::l | Keysym::L => set_mode(app, Mode::Translate),
        Keysym::c | Keysym::C => set_mode(app, Mode::Color),
        Keysym::r | Keysym::R => set_mode(app, Mode::Rec),
        Keysym::d | Keysym::D if mode == Mode::Rec => bar_click(app, BarHit::Desktop),
        Keysym::m | Keysym::M if mode == Mode::Rec => bar_click(app, BarHit::Mic),
        Keysym::w | Keysym::W if mode == Mode::Rec => bar_click(app, BarHit::Camera),
        Keysym::Tab | Keysym::ISO_Left_Tab if mode == Mode::Color => {
            let Some(sel) = &mut app.cap.sel else { return };
            sel.fmt = (sel.fmt + if k.sym == Keysym::Tab { 1 } else { 2 }) % 3;
            redraw_all(app);
        }
        Keysym::Return | Keysym::KP_Enter => pick_color(app),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Colour picker

/// The frozen pixel under the pointer: output, physical position, colour.
fn pixel_at(sel: &Sel) -> Option<(String, u32, u32, [u8; 3])> {
    let (x, y) = sel.ptr?;
    let o = sel.outs.iter().find(|o| o.contains(x, y))?;
    let s = sel.frozen.get(&o.name)?;
    let px = (((x - o.x) * o.scale).floor() as u32).min(s.w - 1);
    let py = (((y - o.y) * o.scale).floor() as u32).min(s.h - 1);
    let i = ((py * s.w + px) * 4) as usize;
    Some((o.name.clone(), px, py, [s.px[i], s.px[i + 1], s.px[i + 2]]))
}

pub fn color_text(c: [u8; 3], fmt: u8) -> String {
    match fmt {
        1 => format!("rgb({}, {}, {})", c[0], c[1], c[2]),
        2 => {
            let (h, s, l) = hsl(c);
            format!("hsl({h}, {s}%, {l}%)")
        }
        _ => format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]),
    }
}

fn hsl(c: [u8; 3]) -> (u32, u32, u32) {
    let [r, g, b] = c.map(|v| v as f64 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0, 0, (l * 100.0).round() as u32);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    ((h.round() as u32) % 360, (s * 100.0).round() as u32, (l * 100.0).round() as u32)
}

/// Renders the magnifier image (pixel grid around the pointer) into the renderer.
fn update_magnifier(app: &mut App) {
    let Some(sel) = &app.cap.sel else { return };
    let Some((name, cx, cy, _)) = pixel_at(sel) else { return };
    let Some(s) = sel.frozen.get(&name) else { return };
    let side = MAG_N * MAG_CELL;
    let mut px = vec![0u8; (side * side * 4) as usize];
    let half = (MAG_N / 2) as i64;
    for gy in 0..MAG_N {
        for gx in 0..MAG_N {
            let (sx, sy) = (cx as i64 + gx as i64 - half, cy as i64 + gy as i64 - half);
            let c = if sx >= 0 && sy >= 0 && (sx as u32) < s.w && (sy as u32) < s.h {
                let i = ((sy as u32 * s.w + sx as u32) * 4) as usize;
                [s.px[i], s.px[i + 1], s.px[i + 2]]
            } else {
                [0, 0, 0]
            };
            for yy in 0..MAG_CELL {
                for xx in 0..MAG_CELL {
                    let grid = xx == 0 || yy == 0;
                    let v = if grid { c.map(|v| (v as u32 * 3 / 4) as u8) } else { c };
                    let o = (((gy * MAG_CELL + yy) * side + gx * MAG_CELL + xx) * 4) as usize;
                    px[o..o + 4].copy_from_slice(&[v[0], v[1], v[2], 255]);
                }
            }
        }
    }
    // Centre cell outline.
    let (c0, c1) = (half as u32 * MAG_CELL, (half as u32 + 1) * MAG_CELL);
    for i in c0..=c1.min(side - 1) {
        for (x, y) in [(i, c0), (i, c1.min(side - 1)), (c0, i), (c1.min(side - 1), i)] {
            let o = ((y * side + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }
    let key = (MAG_KEY, side, side);
    app.put_image(key, px);
    app.pin_image(key);
}

fn pick_color(app: &mut App) {
    let Some(sel) = &app.cap.sel else { return };
    let Some((_, _, _, c)) = pixel_at(sel) else { return };
    let fmt = sel.fmt;
    let hook = app.cap.on_color.take();
    app.cap.on_cancel = None;
    cancel(app);
    match hook {
        Some(f) => f(app, c),
        None => out::color_picked(app, c, fmt),
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing

fn schedule(app: &mut App, outs: Vec<String>) {
    let Some(sel) = &mut app.cap.sel else { return };
    for o in outs {
        if !sel.dirty.contains(&o) {
            sel.dirty.push(o);
        }
    }
    if sel.frame_timer.is_some() {
        return;
    }
    let wait = sel.last_frame.map_or(Duration::ZERO, |t| FRAME.saturating_sub(t.elapsed()));
    if wait.is_zero() {
        flush(app);
        return;
    }
    let t = app.handle().insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
        if let Some(sel) = &mut app.cap.sel {
            sel.frame_timer = None;
        }
        flush(app);
        TimeoutAction::Drop
    });
    if let Some(sel) = &mut app.cap.sel {
        sel.frame_timer = t.ok();
    }
}

fn flush(app: &mut App) {
    let Some(sel) = &mut app.cap.sel else { return };
    let dirty = std::mem::take(&mut sel.dirty);
    sel.last_frame = Some(Instant::now());
    for n in dirty {
        draw_overlay(app, &n);
    }
}

fn redraw_all(app: &mut App) {
    let Some(sel) = &app.cap.sel else { return };
    let all = sel.outs.iter().map(|o| o.name.clone()).collect();
    schedule(app, all);
}

pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::Capture(n) => {
            let n = n.clone();
            draw_overlay(app, &n);
        }
        Role::CapturePill => draw_pill(app),
        Role::RecPill(_) | Role::CamBubble(_) => video::redraw(app, role),
        _ => {}
    }
}

fn draw_overlay(app: &mut App, name: &str) {
    let Some(sel) = &app.cap.sel else { return };
    let Some(o) = sel.outs.iter().find(|o| o.name == name).cloned() else { return };
    // The hole: drag rectangle, else the window under the pointer (output-local, logical).
    let hole = match dragging(sel) {
        Some((a, b)) => {
            let start_out = sel.outs.iter().find(|x| x.contains(a.0, a.1));
            (start_out.map(|x| &x.name) == Some(&o.name)).then(|| {
                let r = phys_rect(&o, a.0 - o.x, a.1 - o.y, b.0 - o.x, b.1 - o.y);
                let s = o.scale;
                (r.0 as f64 / s, r.1 as f64 / s, r.2 as f64 / s, r.3 as f64 / s, Some((r.2, r.3)))
            })
        }
        None => hover_of(sel).map(|i| {
            let w = &sel.wins[i];
            (w.x - o.x, w.y - o.y, w.w, w.h, None)
        }),
    };
    let ptr_here = sel.ptr.is_some_and(|p| o.contains(p.0, p.1));
    let ptr_local = sel.ptr.map(|p| (p.0 - o.x, p.1 - o.y));
    let mode = sel.mode;
    let fmt = sel.fmt;
    let color = if mode == Mode::Color { pixel_at(sel).map(|p| p.3) } else { None };
    let bar_here = sel.ptr.map_or(Some(o.name.as_str()) == focused_output(app).as_deref(), |_| ptr_here);
    let has_mag = mode == Mode::Color && ptr_here && color.is_some();
    let audio = sel.audio;
    let has_cam = sel.has_cam;
    let bar = BarState {
        mode,
        audio,
        cam: has_cam,
        fmt,
        delay: sel.delay,
        target: if dragging(sel).is_some() { 2 } else if hover_of(sel).is_some() { 1 } else { 0 },
    };
    // Webcam box (output-local) when its frame is on this output.
    let cam = cam_frame(sel).filter(|f| o.contains(f.0 + f.2 / 2.0, f.1 + f.3 / 2.0)).map(|f| {
        let (x, y, w, h) = video::cam_box(f, audio.cam_rect);
        ((x - o.x) as f32, (y - o.y) as f32, w as f32, h as f32)
    });
    let live = cam.is_some_and(|(_, _, bw, bh)| video::cam_upload(app, o.scale as f32, bw, bh));
    let t = app.theme;
    app.present(&Role::Capture(name.to_string()), move |_, c, w, h| {
        let dim = Rgba(0, 0, 0, 90);
        if mode != Mode::Color {
            match hole {
                Some((x, y, hw, hh, _)) => {
                    let (x, y, hw, hh) = (x as f32, y as f32, hw as f32, hh as f32);
                    c.rect(0.0, 0.0, w, y.max(0.0), dim);
                    c.rect(0.0, (y + hh).min(h), w, (h - y - hh).max(0.0), dim);
                    c.rect(0.0, y.max(0.0), x.max(0.0), hh.min(h - y.max(0.0)), dim);
                    c.rect((x + hw).min(w), y.max(0.0), (w - x - hw).max(0.0), hh.min(h - y.max(0.0)), dim);
                    let bw = 2.0;
                    c.border(x - bw, y - bw, hw + 2.0 * bw, hh + 2.0 * bw, 0.0, bw, t.accent);
                }
                None => c.rect(0.0, 0.0, w, h, dim),
            }
            if let Some((x, y, hw, hh, Some((pw, ph)))) = hole {
                let label = format!("{pw} × {ph}");
                let f = Font { family: t.font_num, size: t.fs_small, weight: 400 };
                let tw = c.measure(&label, f);
                let (lx, ly) = ((x + hw) as f32 - tw - 12.0, (y + hh) as f32 + 6.0);
                let ly = if ly + 22.0 > h { (y + hh) as f32 - 28.0 } else { ly };
                c.rrect(lx.max(0.0), ly, tw + 12.0, 22.0, t.radius.min(6.0), t.surface.with_alpha(0.85));
                c.text(lx.max(0.0) + 6.0, ly + 11.0, &label, f, t.text);
            }
        }
        if has_mag && let (Some((px, py)), Some(col)) = (ptr_local, color) {
            magnifier(c, &t, px as f32, py as f32, w, h, col, fmt);
        }
        if let Some((x, y, bw, bh)) = cam {
            video::draw_cam_box(c, &t, x, y, bw, bh, live);
        }
        if bar_here { mode_bar(c, &t, w, h, &bar) } else { Hits::default() }
    });
}

#[allow(clippy::too_many_arguments)]
fn magnifier(c: &mut Canvas, t: &crate::theme::Theme, px: f32, py: f32, w: f32, h: f32, col: [u8; 3], fmt: u8) {
    let s = c.scale();
    let side = (MAG_N * MAG_CELL) as f32 / s;
    let label_h = 26.0;
    let (bw, bh) = (side + 8.0, side + 8.0 + label_h);
    let mut x = px + 24.0;
    let mut y = py + 24.0;
    if x + bw > w {
        x = px - 24.0 - bw;
    }
    if y + bh > h {
        y = py - 24.0 - bh;
    }
    if let Some(sh) = t.shadow {
        c.shadow(x, y, bw, bh, t.radius, sh.blur, sh.color);
    }
    c.rrect(x, y, bw, bh, t.radius, t.surface);
    c.border(x, y, bw, bh, t.radius, t.border.max(1.0), t.line_strong);
    c.image(x + 4.0, y + 4.0, side, side, (t.radius - 4.0).max(0.0), MAG_KEY);
    let ly = y + 4.0 + side + label_h / 2.0 + 2.0;
    c.rrect(x + 8.0, ly - 7.0, 14.0, 14.0, 3.0, Rgba(col[0], col[1], col[2], 255));
    let f = Font { family: t.font_num, size: t.fs_small, weight: 400 };
    c.text(x + 28.0, ly, &color_text(col, fmt), f, t.text);
}

/// What the mode bar shows besides the mode.
#[derive(Clone, Copy)]
struct BarState {
    mode: Mode,
    audio: video::AudioChoice,
    cam: bool,
    fmt: u8,
    delay: u32,
    /// The pointer would take: 1 a window, 2 a region (dragging), 0 nothing yet.
    target: u8,
}

/// Modes in the bar, in groups (picture · AI · video).
const BAR_GROUPS: [&[Mode]; 3] =
    [&[Mode::Shot, Mode::Edit, Mode::Text, Mode::Color], &[Mode::Ask, Mode::Explain, Mode::Translate], &[Mode::Rec]];

impl Mode {
    fn icon(self) -> &'static str {
        match self {
            Mode::Shot => "\u{f030}",
            Mode::Edit => "\u{f040}",
            Mode::Text => "\u{f031}",
            Mode::Color => "\u{f1fb}",
            Mode::Ask => "\u{f075}",
            Mode::Explain => "\u{f059}",
            Mode::Translate => "\u{f1ab}",
            Mode::Rec => "\u{f03d}",
        }
    }
}

/// One item of the bar's option row.
enum Opt {
    Label(String),
    /// Segmented choice: (text, selected, click).
    Seg(Vec<(String, bool, Option<BarHit>)>),
    /// Switch: text, on, click.
    Switch(&'static str, bool, BarHit),
    Key(&'static str),
}

fn bar_opts(b: &BarState) -> Vec<Opt> {
    use Opt::*;
    let mut v = Vec::new();
    if b.mode == Mode::Color {
        v.push(Label("Format".into()));
        let segs = ["HEX", "RGB", "HSL"].into_iter().enumerate();
        v.push(Seg(segs.map(|(i, f)| (f.to_string(), b.fmt == i as u8, Some(BarHit::Format(i as u8)))).collect()));
        v.push(Key("Tab"));
        v.push(Label("click copies".into()));
        return v;
    }
    v.push(Label("Target".into()));
    v.push(Seg(vec![
        ("Window".into(), b.target == 1, None),
        ("Region".into(), b.target == 2, None),
        ("Monitor".into(), false, Some(BarHit::Monitor)),
    ]));
    v.push(Key("⏎"));
    if has_delay(b.mode) {
        v.push(Label("Delay".into()));
        let ds = [(0, "off"), (3, "3 s"), (5, "5 s")].into_iter();
        v.push(Seg(ds.map(|(d, l)| (l.to_string(), b.delay == d, Some(BarHit::Delay(d)))).collect()));
        v.push(Key("3 / 5"));
    }
    if b.mode == Mode::Rec {
        v.push(Switch("Desktop audio", b.audio.desktop, BarHit::Desktop));
        v.push(Key("D"));
        v.push(Switch("Mic", b.audio.mic, BarHit::Mic));
        v.push(Key("M"));
        if b.cam {
            v.push(Switch("Camera", b.audio.camera, BarHit::Camera));
            v.push(Key("W"));
        }
    }
    v
}

/// The mode bar, bottom centre: tiles for the modes in groups (picture · AI · video), below
/// them the active mode's options. Returns its clickable spots.
fn mode_bar(c: &mut Canvas, t: &crate::theme::Theme, w: f32, h: f32, b: &BarState) -> Hits {
    let mut hits = Hits::default();
    let f = Font { family: t.font_ui, size: t.fs_small, weight: 400 };
    let fb = Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
    let kf = Font { family: t.font_ui, size: (t.fs_small - 2.0).max(9.0), weight: 400 };
    let gf = Font { family: t.font_ui, size: (t.fs_small - 2.0).max(9.0), weight: 400 };
    let icf = crate::panel::icon(20.0);
    let r = t.radius.min(10.0);
    let (padx, pady, tgap, ggap, glabel, opt_h) = (12.0, 10.0, 6.0, 14.0, 16.0, 22.0);
    let n_tiles: usize = BAR_GROUPS.iter().map(|g| g.len()).sum();
    let gaps = (n_tiles - BAR_GROUPS.len()) as f32 * tgap + (BAR_GROUPS.len() - 1) as f32 * ggap;
    // Tiles shrink on narrow screens (92 px down to 64).
    let tile_w = ((w - 32.0 - 2.0 * padx - gaps) / n_tiles as f32).clamp(64.0, 92.0);
    let tile_h = 70.0;
    let tiles_w = n_tiles as f32 * tile_w + gaps;
    // Option row width.
    let kw = |c: &mut Canvas, k: &str| c.measure(k, kf) + 8.0;
    let opts = bar_opts(b);
    let mut opts_w = 0.0;
    for o in &opts {
        opts_w += match o {
            Opt::Label(s) => c.measure(s, f) + 6.0,
            Opt::Seg(v) => v.iter().map(|(s, ..)| c.measure(s, f) + 18.0).sum::<f32>() + 8.0,
            Opt::Switch(s, ..) => 26.0 + 6.0 + c.measure(s, f) + 6.0,
            Opt::Key(k) => kw(c, k) + 18.0,
        };
    }
    let esc_w = kw(c, "Esc") + 6.0 + c.measure("cancel", f);
    opts_w += 18.0 + esc_w;
    let inner = tiles_w.max(opts_w);
    let bw = inner + 2.0 * padx;
    let bh = pady + glabel + tile_h + 20.0 + opt_h + pady;
    let (x0, y0) = (((w - bw) / 2.0).max(4.0), h - bh - 30.0);
    if let Some(sh) = t.shadow {
        c.shadow(x0, y0, bw, bh, r, sh.blur, sh.color);
    }
    c.rrect(x0, y0, bw, bh, r, t.surface);
    c.border(x0, y0, bw, bh, r, t.border.max(1.0), t.line);
    // Clicks on the bar between its controls do nothing (they'd take the window beneath).
    hits.push_under(x0, y0, bw, bh, Hit::Open);
    let key_box = |c: &mut Canvas, x: f32, cy: f32, k: &str| {
        let w = c.measure(k, kf) + 8.0;
        c.border(x, cy - 8.0, w, 16.0, r.min(4.0), 1.0, t.line_strong);
        c.text(x + 4.0, cy, k, kf, t.muted);
        w
    };
    // Tiles.
    let mut x = x0 + padx + (inner - tiles_w) / 2.0;
    let ty = y0 + pady + glabel;
    for (gi, g) in BAR_GROUPS.iter().enumerate() {
        if gi > 0 {
            x += ggap - tgap;
        }
        let name = ["Picture", "AI", "Video"][gi];
        c.text(x + 4.0, ty - glabel / 2.0 - 1.0, &name.to_uppercase(), gf, t.faint);
        for m in g.iter() {
            let sel = *m == b.mode;
            let (bg, line) = if sel { (t.accent, t.accent) } else { (t.surface_2, t.line) };
            c.rrect(x, ty, tile_w, tile_h, r, bg);
            c.border(x, ty, tile_w, tile_h, r, 1.0, line);
            let dim = if sel { t.on_accent.with_alpha(0.6) } else { t.muted };
            let iw = c.measure(m.icon(), icf);
            c.text(x + (tile_w - iw) / 2.0, ty + 25.0, m.icon(), icf, dim);
            let lf = if sel { fb } else { f };
            let label = fit_text(c, m.label(), lf, tile_w - 8.0);
            let lw = c.measure(&label, lf);
            c.text(x + (tile_w - lw) / 2.0, ty + 51.0, &label, lf, if sel { t.on_accent } else { t.text });
            let kx = c.measure(m.key(), kf);
            c.text(x + tile_w - 6.0 - kx, ty + 10.0, m.key(), kf, if sel { t.on_accent.with_alpha(0.6) } else { t.faint });
            hits.push(x, ty, tile_w, tile_h, Hit::CapBar(BarHit::Mode(*m)));
            x += tile_w + tgap;
        }
    }
    // Option row under a divider.
    let ly = ty + tile_h + 10.0;
    c.rect(x0 + padx, ly, bw - 2.0 * padx, 1.0, t.line);
    let cy = ly + 10.0 + opt_h / 2.0;
    let mut x = x0 + padx;
    for o in &opts {
        match o {
            Opt::Label(s) => {
                x += c.text(x, cy, s, f, t.muted) + 6.0;
            }
            Opt::Seg(v) => {
                let sw: f32 = v.iter().map(|(s, ..)| c.measure(s, f) + 18.0).sum();
                c.border(x, cy - opt_h / 2.0, sw, opt_h, r.min(8.0), 1.0, t.line_strong);
                let mut sx = x;
                for (k, (s, on, hit)) in v.iter().enumerate() {
                    let segw = c.measure(s, f) + 18.0;
                    if k > 0 {
                        c.rect(sx, cy - opt_h / 2.0, 1.0, opt_h, t.line_strong);
                    }
                    if *on {
                        c.rect(sx + 1.0, cy - opt_h / 2.0 + 1.0, segw - 2.0, opt_h - 2.0, t.surface_hi);
                    }
                    let col = if *on { t.accent } else if hit.is_some() { t.text } else { t.muted };
                    c.text(sx + 9.0, cy, s, f, col);
                    if let Some(hb) = hit {
                        hits.push(sx, cy - opt_h / 2.0, segw, opt_h, Hit::CapBar(*hb));
                    }
                    sx += segw;
                }
                x += sw + 8.0;
            }
            Opt::Switch(s, on, hb) => {
                let (tw_, th) = (26.0, 14.0);
                c.rrect(x, cy - th / 2.0, tw_, th, th / 2.0, if *on { t.accent } else { t.line_strong });
                let kx = if *on { x + tw_ - 12.0 } else { x + 2.0 };
                c.rrect(kx, cy - 5.0, 10.0, 10.0, 5.0, if *on { t.on_accent } else { t.muted });
                let lw = c.text(x + tw_ + 6.0, cy, s, f, t.text);
                hits.push(x - 2.0, cy - opt_h / 2.0, tw_ + 6.0 + lw + 4.0, opt_h, Hit::CapBar(*hb));
                x += tw_ + 6.0 + lw + 6.0;
            }
            Opt::Key(k) => {
                x += key_box(c, x, cy, k) + 18.0;
            }
        }
    }
    let ex = x0 + bw - padx - esc_w;
    let kwid = key_box(c, ex, cy, "Esc");
    c.text(ex + kwid + 6.0, cy, "cancel", f, t.muted);
    hits.push(ex - 4.0, cy - opt_h / 2.0, esc_w + 8.0, opt_h, Hit::CapBar(BarHit::Cancel));
    hits
}

/// `s` cut with an ellipsis to fit `max_w`.
fn fit_text(c: &mut Canvas, s: &str, f: Font, max_w: f32) -> String {
    if c.measure(s, f) <= max_w {
        return s.to_string();
    }
    let mut out: String = s.to_string();
    while !out.is_empty() && c.measure(&format!("{out}…"), f) > max_w {
        out.pop();
    }
    format!("{out}…")
}

fn draw_pill(app: &mut App) {
    let Some(p) = &app.cap.pill else { return };
    let n = p.left.to_string();
    let t = app.theme;
    app.present(&Role::CapturePill, move |_, c, w, h| {
        let r = t.radius_pill.min(h / 2.0);
        c.rrect(0.0, 0.0, w, h, r, t.surface);
        c.border(0.0, 0.0, w, h, r, t.border.max(1.0), t.line_strong);
        let f = Font { family: t.font_num, size: t.fs_large * 1.4, weight: t.weight_strong };
        let tw = c.measure(&n, f);
        c.text((w - tw) / 2.0, h / 2.0, &n, f, t.accent);
        Hits::default()
    });
}

/// State for introspection.
pub fn state(app: &App) -> serde_json::Value {
    let sel = app.cap.sel.as_ref();
    serde_json::json!({
        "available": app.cap.wl.available(),
        "overlay": sel.map(|s| serde_json::json!({
            "mode": s.mode.label(),
            "outputs": s.outs.iter().map(|o| &o.name).collect::<Vec<_>>(),
            "windows": s.wins.len(),
            // Topmost first: the order a click picks in.
            "window_titles": s.wins.iter().map(|w| &w.title).collect::<Vec<_>>(),
            "frozen": s.frozen.len(),
        })),
        "countdown": app.cap.pill.as_ref().map(|p| p.left),
        "busy": app.cap.wl.busy(),
        "agent": agent::state(app),
        "recording": video::state(app),
        "edit": edit::state(app),
        "control": control::state(app),
        "a11y": crate::a11y::state(app),
        "test_monitor": testmon::state(app),
        "portal": portal::state(app),
    })
}

/// `~/x` → `$HOME/x` (agent file paths).
pub fn expand_home(p: &str) -> String {
    match (p.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => p.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_names_resolve_without_fallback() {
        let o = |n: &str| Out { name: n.into(), x: 0.0, y: 0.0, w: 100.0, h: 50.0, scale: 1.0 };
        let real = || vec![o("DP-1"), o("LUNEO-1")];
        // A layout output wins; the virtual lookup isn't asked.
        assert_eq!(pick_output(real(), "DP-1", || panic!("asked")).unwrap().name, "DP-1");
        // A virtual test output is found outside the layout.
        assert_eq!(pick_output(real(), "LUNEO-TEST-1", || Some(o("LUNEO-TEST-1"))).unwrap().name, "LUNEO-TEST-1");
        // An unknown name is an error, never the focused or first output.
        assert!(pick_output(real(), "LUNEO-TEST-2", || None).is_none());
    }

    #[test]
    fn colour_formats() {
        assert_eq!(color_text([230, 142, 13], 0), "#e68e0d");
        assert_eq!(color_text([230, 142, 13], 1), "rgb(230, 142, 13)");
        assert_eq!(color_text([255, 0, 0], 2), "hsl(0, 100%, 50%)");
        assert_eq!(color_text([0, 0, 255], 2), "hsl(240, 100%, 50%)");
        assert_eq!(color_text([128, 128, 128], 2), "hsl(0, 0%, 50%)");
    }

    #[test]
    fn region_snaps_to_physical_pixels() {
        let o = Out { name: "eDP-1".into(), x: 0.0, y: 1440.0, w: 1536.0, h: 960.0, scale: 1.25 };
        // Drag from (10.4, 20.0) to (110.0, 60.2) logical, either direction.
        assert_eq!(phys_rect(&o, 10.4, 20.0, 110.0, 60.2), (13, 25, 125, 50));
        assert_eq!(phys_rect(&o, 110.0, 60.2, 10.4, 20.0), (13, 25, 125, 50));
        // Clamped to the output.
        assert_eq!(phys_rect(&o, -5.0, -5.0, 2000.0, 2000.0), (0, 0, 1920, 1200));
    }

    #[test]
    fn crop_and_fit() {
        let px: Vec<u8> = (0..16u8).flat_map(|i| [i, i, i, 255]).collect();
        let s = Shot { w: 4, h: 4, px };
        let c = crop_shot(&s, (1, 1, 2, 2));
        assert_eq!((c.w, c.h), (2, 2));
        assert_eq!(c.px[0], 5);
        assert_eq!(c.px[12], 10);
        let f = agent::fit(&s, 2);
        assert_eq!((f.w, f.h), (2, 2));
        // Area average, rounded: (0 + 1 + 4 + 5) / 4 = 2.5 → 3.
        assert_eq!(f.px[0], 3);
        let big = Shot { w: 3000, h: 1000, px: vec![0; 3000 * 1000 * 4] };
        let f = agent::fit(&big, agent::LONG_EDGE);
        assert_eq!((f.w, f.h), (1568, 523));
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(agent::base64(b""), "");
        assert_eq!(agent::base64(b"f"), "Zg==");
        assert_eq!(agent::base64(b"fo"), "Zm8=");
        assert_eq!(agent::base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn ocr_text_is_tidied() {
        assert_eq!(out::clean_ocr("\n\na  \n\n\n\nb\n\u{c}\n"), "a\n\nb");
    }
}
