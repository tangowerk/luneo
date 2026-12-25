//! Picture-in-picture of apps (SPEC 2026-12-20 "Picture-in-picture", step 2): a small live
//! picture of an app that stays on its monitor while other apps are in front. luneo-wm draws the
//! picture (luneo_wm_v1 v32 get_window_live_view: the window's own buffers, rounded, with a
//! shadow, no copy) under a layer surface of luneod's that is clear except for the bar the pointer
//! brings up (name, "Larger", ×).
//!
//! Super+P toggles it for the focused app, the frame's app tiles offer it under the pointer and
//! mark it, agents use window:pip. An agent's test monitor gets one by itself (B-211 step 2): with
//! the first window there, on the monitor of the agent session's terminal (else the active one),
//! with the session's status dot always on it; a click or "Larger" opens the mirror, × hides it
//! for that test monitor (the agent pill offers it again), it ends with the test monitor. It starts at the bottom right (~480 px wide); a drag snaps it
//! to the nearest corner, the wheel or a drag on its inner edge sizes it; corner and width are
//! remembered (`$XDG_STATE_HOME/luneo/pip.json`) until Setup's default (`[desktop] pip_corner`,
//! `pip_width`) changes. Several PiPs stack at the corner. It hides
//! while its app shows on that monitor anyway or a fullscreen app is in front, and ends with ×,
//! Super+P again or when the app closes. A click on the picture brings the app to the front.

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, GlobalData, Input, Role, Spec};
use crate::hits::Hits;
use crate::surface::{SILENT, Surface};
use crate::wmc::proto::luneo_live_view_v1::LuneoLiveViewV1;

/// Layer namespace of the PiP surfaces.
pub const NAMESPACE: &str = "luneo-pip";
/// Distance from the monitor's edges, and between stacked PiPs.
const MARGIN: i32 = 16;
const GAP: i32 = 12;
/// The bar over the picture's top while the pointer is on it.
const BAR: f32 = 30.0;
const BTN_W: f32 = 30.0;
/// A test monitor's status dot: its left edge.
const DOT_X: f32 = 10.0;
const LARGER_W: f32 = 64.0;
/// A press this close to the inner edges resizes instead of moving.
const EDGE: f32 = 10.0;
/// A press becomes a drag after this many px.
const DRAG_START: f32 = 6.0;
const MIN_W: u32 = 200;
/// Wheel steps change the width by this factor.
const WHEEL_STEP: f32 = 1.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    fn anchor(self) -> Anchor {
        match self {
            Corner::TopLeft => Anchor::TOP | Anchor::LEFT,
            Corner::TopRight => Anchor::TOP | Anchor::RIGHT,
            Corner::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
            Corner::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
        }
    }
    fn right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }
    fn bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }
    fn of(right: bool, bottom: bool) -> Corner {
        match (right, bottom) {
            (false, false) => Corner::TopLeft,
            (true, false) => Corner::TopRight,
            (false, true) => Corner::BottomLeft,
            (true, true) => Corner::BottomRight,
        }
    }
    pub fn parse(s: &str) -> Option<Corner> {
        [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight].into_iter().find(|c| c.name() == s)
    }
    pub fn name(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }
}

/// Corner and width, remembered across PiPs and restarts.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    corner: Corner,
    width: u32,
}

/// pip.json: the remembered place and the Setup default it was remembered under (it counts only
/// while that default stays; files from before 2026-12-20 have none: luneo's own default).
#[derive(Serialize, Deserialize)]
struct File {
    #[serde(flatten)]
    at: Saved,
    #[serde(default)]
    base: Option<Saved>,
}

impl Saved {
    /// Setup's default (`[desktop] pip_corner`, `pip_width`).
    fn configured(c: &crate::config::DesktopCfg) -> Saved {
        Saved { corner: Corner::parse(&c.pip_corner).unwrap_or(Corner::BottomRight), width: c.pip_width.max(MIN_W) }
    }
}

/// The bar's controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Btn {
    /// A test monitor's sound on the person's speakers, or silent (B-211 step 4).
    Sound,
    Larger,
    Close,
}

/// The live view luneo-wm draws under the surface, and the rectangle it was given last.
struct Live {
    obj: LuneoLiveViewV1,
    rect: (i32, i32, u32, u32),
}

impl Drop for Live {
    fn drop(&mut self) {
        self.obj.destroy();
    }
}

/// What a PiP shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Src {
    /// An app's window.
    Win(u32),
    /// An agent's test monitor (LUNEO-TEST-n).
    Test(String),
}

struct Pip {
    src: Src,
    /// The monitor it stays on.
    output: String,
    live: Option<Live>,
    /// Where it lies now (logical, on its output), None: hidden.
    at: Option<(i32, i32, u32, u32)>,
    /// The window's last known size (luneo-wm reports none while the stage hides it).
    size: (i32, i32),
    hover: bool,
    over: Option<Btn>,
    /// A test monitor's agent session (its pid), once found.
    session: Option<i64>,
    /// The status dot's colour last painted (a test monitor's PiP repaints when it changes).
    dot: Option<luneo_render::Rgba>,
}

struct Press {
    src: Src,
    x: f32,
    y: f32,
    resize: bool,
}

/// A drag of a PiP: where it lay when pressed, and the pointer now (surface-local).
struct Drag {
    src: Src,
    resize: bool,
    x: f32,
    y: f32,
}

#[derive(Default)]
pub struct State {
    list: Vec<Pip>,
    saved: Option<Saved>,
    press: Option<Press>,
    drag: Option<Drag>,
}

fn role(src: &Src) -> Role {
    match src {
        Src::Win(w) => Role::AppPip(*w),
        Src::Test(n) => Role::Pip(n.clone()),
    }
}

fn src_of(r: &Role) -> Option<Src> {
    match r {
        Role::AppPip(w) => Some(Src::Win(*w)),
        Role::Pip(n) => Some(Src::Test(n.clone())),
        _ => None,
    }
}

fn find<'a>(app: &'a mut App, src: &Src) -> Option<&'a mut Pip> {
    app.ui.pip.list.iter_mut().find(|p| &p.src == src)
}

fn path() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    base.join("luneo/pip.json")
}

/// Corner and width now: the remembered place, else Setup's default.
fn load(app: &App) -> Saved {
    app.ui.pip.saved.unwrap_or_else(|| {
        let s = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok());
        let def = Saved::configured(&app.core.config.desktop);
        s.filter(|f: &File| f.base.unwrap_or_else(|| Saved::configured(&Default::default())) == def).map_or(def, |f| f.at)
    })
}

fn saved(app: &mut App) -> Saved {
    let s = load(app);
    app.ui.pip.saved = Some(s);
    s
}

/// Setup's default changed: the remembered place no longer counts (see [`File`]), open PiPs move
/// to the new default.
pub fn forget(app: &mut App) {
    app.ui.pip.saved = None;
    if !app.ui.pip.list.is_empty() {
        sync(app);
    }
}

fn save(app: &mut App, s: Saved) {
    app.ui.pip.saved = Some(s);
    let p = path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let file = File { at: s, base: Some(Saved::configured(&app.core.config.desktop)) };
    if let Ok(b) = serde_json::to_vec(&file)
        && let Err(e) = std::fs::write(&p, b)
    {
        eprintln!("luneod: pip: {}: {e}", p.display());
    }
}

/// Whether app `win` has a PiP.
pub fn has(app: &App, win: u32) -> bool {
    app.ui.pip.list.iter().any(|p| p.src == Src::Win(win))
}

/// Whether test monitor `name`'s PiP is on the screen with its live picture.
pub fn test_live(app: &App, name: &str) -> bool {
    app.ui.pip.list.iter().any(|p| matches!(&p.src, Src::Test(n) if n == name) && p.live.is_some())
}

/// Whether window `w` can have a PiP: apps, luneo's own apps (Setup, Music, Agents …) included;
/// not luneod's other surfaces, nor the test-monitor mirror (its preview is a PiP already).
pub fn can(w: &crate::wmc::Window) -> bool {
    crate::pages::is_app_window(w) && w.app_id != crate::capture::preview::MIRROR_ID && !(w.workspace == 0 && !w.hidden)
}

/// Super+P and the frame: a PiP of app `win` (default the focused one) on, off or toggled. Err:
/// no such app.
pub fn set(app: &mut App, win: Option<u32>, on: Option<bool>) -> Result<bool, String> {
    let win = win.or_else(|| Some(app.core.wm.focus.0).filter(|f| *f != 0)).ok_or("no focused app")?;
    let w = crate::wmc::window(&app.core.wm, win).ok_or("no such window")?;
    if !can(w) {
        return Err("not an app".into());
    }
    let on = on.unwrap_or(!has(app, win));
    if on == has(app, win) {
        return Ok(on);
    }
    if on {
        let output = output_of(app, win).or_else(|| crate::wmc::active_output(app)).unwrap_or_default();
        let size = (w.place.2, w.place.3);
        app.ui.pip.list.push(Pip { src: Src::Win(win), output, live: None, at: None, size, hover: false, over: None, session: None, dot: None });
        // A luneo app hidden behind others may have missed repaints (pages::refresh_all).
        crate::pages::wm_changed(app);
    } else {
        end(app, &Src::Win(win));
    }
    sync(app);
    crate::frame::touch(app);
    Ok(on)
}

/// The monitor that shows window `win` now.
fn output_of(app: &App, win: u32) -> Option<String> {
    let st = &app.core.wm;
    let w = crate::wmc::window(st, win)?;
    st.workspaces.iter().find(|s| s.id == w.workspace && s.shown).map(|s| s.output.clone())
}

fn end(app: &mut App, src: &Src) {
    if let Some(i) = app.ui.pip.list.iter().position(|p| &p.src == src) {
        app.ui.pip.list.remove(i);
    }
    app.destroy(&role(src));
    if app.ui.pip.press.as_ref().is_some_and(|p| &p.src == src) {
        app.ui.pip.press = None;
    }
    if app.ui.pip.drag.as_ref().is_some_and(|d| &d.src == src) {
        app.ui.pip.drag = None;
        drop_marker(app);
    }
}

/// Whether a PiP of `src` on `output` would show now: not while its app shows on that monitor
/// anyway, nor under a fullscreen app.
fn wanted(app: &App, src: &Src, output: &str) -> bool {
    let st = &app.core.wm;
    let on_here = |w: &crate::wmc::Window| !w.hidden && w.workspace != 0 && st.workspaces.iter().any(|s| s.id == w.workspace && s.shown && s.output == output);
    if let Src::Win(win) = src {
        let Some(w) = crate::wmc::window(st, *win) else { return false };
        if on_here(w) {
            return false;
        }
    }
    !st.windows.iter().any(|w| w.fullscreen && on_here(w))
}

/// The picture's size for width `width`: the window's or test monitor's aspect (16:9 until it has
/// a size).
fn size_for(app: &mut App, src: &Src, width: u32) -> (u32, u32) {
    let now = match src {
        Src::Win(win) => crate::wmc::window(&app.core.wm, *win).map(|w| (w.place.2, w.place.3)),
        Src::Test(n) => crate::capture::testwm::out(app, n).map(|o| (o.w.round() as i32, o.h.round() as i32)),
    }
    .filter(|s| s.0 > 1 && s.1 > 1);
    let Some(p) = find(app, src) else { return (width, width * 9 / 16) };
    if let Some(s) = now {
        p.size = s;
    }
    let (w, h) = if p.size.0 <= 1 || p.size.1 <= 1 { (16, 9) } else { p.size };
    (width, ((width as f64 * h as f64 / w as f64).round() as u32).max(60))
}

/// Whether test monitor `name` wants its PiP: luneo-wm draws it, the setting `preview` is on, a
/// window is there (terminal-only agents get none), the person didn't hide it and its mirror is
/// closed.
fn test_wanted(app: &App, name: &str) -> bool {
    app.core.wm.wm.is_some()
        && crate::optional::switch(app, "access", "preview")
        && app.core.wm.test_windows.iter().any(|t| t.output == name)
        && crate::capture::preview::pip_ok(app, name)
}

/// The agent session whose test monitor `name` is (its pid).
fn session_of(app: &App, name: &str) -> Option<i64> {
    app.core.agents.list.iter().find(|s| crate::agents::monitor(app, s).as_deref() == Some(name)).map(|s| s.pid)
}

/// Where a new test-monitor PiP goes: the monitor of its session's terminal, else the active one.
fn test_output(app: &App, session: Option<i64>) -> Option<String> {
    let term = session
        .and_then(|pid| app.core.agents.list.iter().find(|s| s.pid == pid))
        .and_then(|s| s.window.as_deref())
        .and_then(|a| app.core.wm.windows.iter().find(|w| crate::wmc::addr(w.id) == a))
        .and_then(|w| output_of(app, w.id));
    term.or_else(|| crate::wmc::active_output(app)).or_else(|| app.output.clone()).filter(|o| !crate::capture::testmon::is_test(o))
}

/// Test monitors' PiPs in line with their windows, hiding and mirrors: one comes with the first
/// window there, goes with the last one, the test monitor, × or the mirror.
pub fn test_sync(app: &mut App) {
    let names: Vec<String> = app.cap.testmon.mons.iter().map(|m| m.name.clone()).collect();
    let mut added = false;
    for n in names {
        let src = Src::Test(n.clone());
        if app.ui.pip.list.iter().any(|p| p.src == src) || !test_wanted(app, &n) {
            continue;
        }
        let session = session_of(app, &n);
        let Some(output) = test_output(app, session) else { continue };
        let size = crate::capture::testwm::out(app, &n).map_or((16, 9), |o| (o.w.round() as i32, o.h.round() as i32));
        app.ui.pip.list.push(Pip { src, output, live: None, at: None, size, hover: false, over: None, session, dot: None });
        added = true;
    }
    if added || app.ui.pip.list.iter().any(|p| matches!(p.src, Src::Test(_))) {
        sync(app);
    }
}

/// Agent sessions changed (phase, new session): test monitors' PiPs find their session and
/// repaint when their dot's colour changed (the frame's blink included).
pub fn agents_changed(app: &mut App) {
    let tests: Vec<Src> = app.ui.pip.list.iter().filter(|p| matches!(p.src, Src::Test(_))).map(|p| p.src.clone()).collect();
    for src in tests {
        let Src::Test(n) = &src else { continue };
        if find(app, &src).is_some_and(|p| p.session.is_none()) {
            let s = session_of(app, n);
            if let Some(p) = find(app, &src) {
                p.session = s;
            }
        }
        let now = dot(app, &src);
        let r = role(&src);
        if app.ui.pip.list.iter().any(|p| p.src == src && p.at.is_some() && p.dot != now) && app.is_mapped(&r) {
            redraw(app, &r);
        }
    }
}

/// Brings every PiP in line with the windows: closed apps end theirs, shown ones go away while
/// their app is on that monitor (or a fullscreen app is in front), the rest stack at the corner.
pub fn sync(app: &mut App) {
    if app.ui.pip.list.is_empty() {
        return;
    }
    let gone: Vec<Src> = app
        .ui
        .pip
        .list
        .iter()
        .filter(|p| match &p.src {
            Src::Win(w) => crate::wmc::window(&app.core.wm, *w).is_none(),
            Src::Test(n) => !test_wanted(app, n),
        })
        .map(|p| p.src.clone())
        .collect();
    for s in gone {
        end(app, &s);
    }
    let s = saved(app);
    let mut outs: Vec<String> = app.ui.pip.list.iter().map(|p| p.output.clone()).collect();
    outs.dedup();
    for out in outs {
        let Some((zx, zy, ow, oh)) = area(app, &out) else { continue };
        // Never wider than half the monitor.
        let width = s.width.clamp(MIN_W, ((ow / 2.0) as u32).max(MIN_W));
        let mut offset = 0i32;
        let srcs: Vec<Src> = app.ui.pip.list.iter().filter(|p| p.output == out).map(|p| p.src.clone()).collect();
        for src in srcs {
            if !wanted(app, &src, &out) {
                hide(app, &src);
                continue;
            }
            let (w, h) = size_for(app, &src, width);
            let (w, h) = (w, h.min((oh as u32).saturating_sub(2 * MARGIN as u32)));
            let x = zx + if s.corner.right() { ow as i32 - MARGIN - w as i32 } else { MARGIN };
            let y = zy + if s.corner.bottom() { oh as i32 - MARGIN - offset - h as i32 } else { MARGIN + offset };
            offset += h as i32 + GAP;
            place(app, &src, &out, s.corner, offset - h as i32 - GAP, (zx, zy), (x, y, w, h));
        }
    }
}

/// The app area of `out`: the monitor without the frame's zones (luneod's layers ignore
/// exclusive zones): left, top, width, height (logical).
fn area(app: &App, out: &str) -> Option<(i32, i32, f32, f32)> {
    let (ow, oh) = app.output_size(Some(out))?;
    let (zw, zh) = app.frame_zone(Some(out));
    Some((zw as i32, zh as i32, ow - zw, oh - zh))
}

fn hide(app: &mut App, src: &Src) {
    if let Some(p) = find(app, src) {
        p.live = None;
        p.at = None;
        p.hover = false;
        p.over = None;
    }
    app.destroy(&role(src));
}

/// Shows PiP `win` at `at` (logical, on `out`): `stack` px from the corner along the edge, `zone`
/// the frame's zones at the left and top.
fn place(app: &mut App, src: &Src, out: &str, corner: Corner, stack: i32, zone: (i32, i32), at: (i32, i32, u32, u32)) {
    let r = role(src);
    let (zx, zy) = zone;
    let margin = match corner {
        Corner::TopLeft => [zy + MARGIN + stack, 0, 0, zx + MARGIN],
        Corner::TopRight => [zy + MARGIN + stack, MARGIN, 0, 0],
        Corner::BottomLeft => [0, 0, MARGIN + stack, zx + MARGIN],
        Corner::BottomRight => [0, MARGIN, MARGIN + stack, 0],
    };
    let spec = Spec {
        // Overlay: over the panel and the apps; newer overlays (toasts, menus) lie above it.
        layer: Layer::Overlay,
        anchor: corner.anchor(),
        size: (at.2, at.3),
        margin,
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: NAMESPACE,
        output: Some(out.to_string()),
        tiny: false,
    };
    let fresh = !app.has_surface(&r);
    app.place(r.clone(), spec);
    let Some(p) = find(app, src) else { return };
    p.at = Some(at);
    if fresh || p.live.is_none() {
        p.live = None;
        let view = app.wl_surface(&r).and_then(|s| {
            let wm = app.core.wm.wm.as_ref()?;
            Some(match src {
                Src::Win(win) => wm.get_window_live_view(&s, *win, &app.qh(), GlobalData),
                Src::Test(n) => wm.get_live_view(&s, n.clone(), &app.qh(), GlobalData),
            })
        });
        if let Some(p) = find(app, src) {
            p.live = view.map(|obj| Live { obj, rect: (0, 0, 0, 0) });
        }
    }
    if app.is_mapped(&r) {
        redraw(app, &r);
    }
}

/// The name the bar shows: the app's; for a test monitor its session's project and agent.
fn name(app: &mut App, src: &Src) -> String {
    match src {
        Src::Win(win) => {
            let Some(w) = crate::wmc::window(&app.core.wm, *win).cloned() else { return String::new() };
            crate::frame::name_of(app, &w)
        }
        Src::Test(n) => {
            let pid = app.ui.pip.list.iter().find(|p| &p.src == src).and_then(|p| p.session);
            match app.core.agents.list.iter().find(|s| Some(s.pid) == pid) {
                Some(s) => format!("{} · {}", crate::agents::project_of(s), s.agent.label()),
                None => {
                    let agent = app.cap.testmon.mons.iter().find(|m| &m.name == n).map_or("agent", |m| m.agent.as_str());
                    format!("{n} · {agent}")
                }
            }
        }
    }
}

/// A test monitor's status dot: its session's phase in the frame's colours (None: no session).
fn dot(app: &App, src: &Src) -> Option<luneo_render::Rgba> {
    let Src::Test(_) = src else { return None };
    let pid = app.ui.pip.list.iter().find(|p| &p.src == src)?.session?;
    let s = app.core.agents.list.iter().find(|s| s.pid == pid)?;
    Some(crate::frame::phase_colour(app, crate::agents::phase_of(app, s)))
}

/// Paints a PiP: clear (luneo-wm's picture lies under it), the bar while the pointer is on it.
pub fn redraw(app: &mut App, r: &Role) {
    let Some(src) = src_of(r) else { return };
    let Some((w, h)) = app.surface_size(r) else { return };
    let rect = (0, 0, w, h);
    let dotc = dot(app, &src);
    let Some(p) = find(app, &src) else { return };
    p.dot = dotc;
    if let Some(l) = p.live.as_mut()
        && l.rect != rect
    {
        l.obj.set_rect(rect.0, rect.1, rect.2, rect.3);
        l.rect = rect;
    }
    let (hover, over) = (p.hover, p.over);
    let title = if hover { name(app, &src) } else { String::new() };
    let sound = sound_of(app, &src);
    let resizing = app.ui.pip.drag.as_ref().is_some_and(|d| d.src == src && d.resize);
    let t = app.theme;
    let radius = 10.0;
    app.present(r, move |_, c, w, h| {
        if !hover && !resizing {
            // A test monitor's status dot stays on the picture (with a dark ring: any content).
            if let Some(col) = dotc {
                let (d, x, y) = (10.0, DOT_X, BAR / 2.0);
                c.rrect(x - 3.0, y - d / 2.0 - 3.0, d + 6.0, d + 6.0, (d + 6.0) / 2.0, t.surface.with_alpha(0.8));
                c.rrect(x, y - d / 2.0, d, d, d / 2.0, col);
            }
            return Hits::default();
        }
        // The bar over the picture's top, rounded like it (its lower corners cut off square).
        c.clip(0.0, 0.0, w, BAR);
        c.rrect(0.0, 0.0, w, BAR + radius, radius, t.surface.with_alpha(0.86));
        c.unclip();
        let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
        let cy = BAR / 2.0;
        let mut tx = 10.0;
        if let Some(col) = dotc {
            let d = 10.0;
            c.rrect(DOT_X, cy - d / 2.0, d, d, d / 2.0, col);
            tx = DOT_X + d + 8.0;
        }
        let sw = if sound.is_some() { BTN_W } else { 0.0 };
        let room = w - tx - LARGER_W - BTN_W - sw - 12.0;
        if room > 30.0 {
            let s = crate::draw::fit(c, &title, f, room);
            c.text(tx, cy, &s, f, t.text);
        }
        if let Some(on) = sound {
            let sx = w - BTN_W - LARGER_W - BTN_W;
            if over == Some(Btn::Sound) {
                c.rrect(sx + 2.0, 4.0, BTN_W - 4.0, BAR - 8.0, 6.0, t.surface_hi);
            }
            // Speaker on: the sound plays on the person's output; off: the test monitor is silent.
            let gf = crate::draw::icon(15.0);
            let g = if on { "\u{f057e}" } else { "\u{f0581}" };
            let gw = c.measure(g, gf);
            let col = if on { t.accent } else if over == Some(Btn::Sound) { t.text } else { t.muted };
            c.text(sx + (BTN_W - gw) / 2.0, cy, g, gf, col);
        }
        let lx = w - BTN_W - LARGER_W;
        if over == Some(Btn::Larger) {
            c.rrect(lx + 2.0, 4.0, LARGER_W - 4.0, BAR - 8.0, 6.0, t.surface_hi);
        }
        let lw = c.measure("Larger", f);
        c.text(lx + (LARGER_W - lw) / 2.0, cy, "Larger", f, if over == Some(Btn::Larger) { t.text } else { t.muted });
        let cx = w - BTN_W;
        if over == Some(Btn::Close) {
            c.rrect(cx + 2.0, 4.0, BTN_W - 4.0, BAR - 8.0, 6.0, t.surface_hi);
        }
        let cw = c.measure("×", f);
        c.text(cx + (BTN_W - cw) / 2.0, cy, "×", f, if over == Some(Btn::Close) { t.text } else { t.muted });
        // The inner edges a drag sizes it by.
        if resizing {
            c.border(0.0, 0.0, w, h, radius, 2.0, t.accent);
        }
        Hits::default()
    });
}

/// The bar's control at surface-local x, y of a PiP `w` wide (`sound`: it has the speaker button).
fn btn_at(w: f32, x: f32, y: f32, sound: bool) -> Option<Btn> {
    if !(0.0..BAR).contains(&y) || x < 0.0 || x >= w {
        return None;
    }
    if x >= w - BTN_W {
        Some(Btn::Close)
    } else if x >= w - BTN_W - LARGER_W {
        Some(Btn::Larger)
    } else if sound && x >= w - 2.0 * BTN_W - LARGER_W {
        Some(Btn::Sound)
    } else {
        None
    }
}

/// A test monitor's speaker state (None: no speaker button: an app, or no sink).
fn sound_of(app: &App, src: &Src) -> Option<bool> {
    let Src::Test(n) = src else { return None };
    crate::capture::testsound::sink_of(app, n)?;
    Some(crate::capture::testsound::speaker(app, n))
}

/// Whether x, y lies on the inner edges (towards the monitor's middle) of a PiP `w` × `h`.
fn on_edge(corner: Corner, w: f32, h: f32, x: f32, y: f32) -> bool {
    let ex = if corner.right() { x < EDGE } else { x > w - EDGE };
    let ey = if corner.bottom() { y < EDGE } else { y > h - EDGE };
    // The top edge of a bottom PiP is the bar's: only its first px, away from the buttons.
    (ex || ey) && btn_at(w, x, y, true).is_none()
}

/// Brings the app to the front on the PiP's monitor (it hides the PiP there); a test monitor's
/// opens its mirror.
fn bring(app: &mut App, src: &Src) {
    let out = app.ui.pip.list.iter().find(|p| &p.src == src).map(|p| p.output.clone()).unwrap_or_default();
    if crate::search::is_open(app) {
        crate::panel::close(app);
    }
    match src {
        Src::Win(win) => crate::wmc::show_app(app, *win, &out, false),
        Src::Test(n) => crate::capture::preview::open_mirror(app, n),
    }
}

/// × on a PiP: an app's ends, a test monitor's hides (until the agent pill shows it again).
fn close_btn(app: &mut App, src: &Src) {
    match src {
        Src::Win(win) => {
            let _ = set(app, Some(*win), Some(false));
        }
        Src::Test(n) => crate::capture::preview::hide(app, n),
    }
}

/// The picture-in-picture of a test monitor or an app; where a dragged one would go.
pub static SURFACE: Surface = Surface { draw: redraw, pointer, ..SILENT };
pub static DROP: Surface = Surface { draw: redraw_drop, ..SILENT };

fn pointer(app: &mut App, ev: &Input) {
    let Some(r) = ev.role().cloned() else { return };
    let Some(src) = src_of(&r) else { return };
    // An agent's own pointer on a test monitor's PiP does nothing (it would open the mirror or
    // hide the person's view); on an app's it acts (window:pip is its way, this the person's).
    if matches!(src, Src::Test(_)) && crate::capture::control::input_origin(app).is_some() {
        return;
    }
    match ev {
        Input::Enter(_) => set_hover(app, &src, true, None),
        Input::Leave(_) => {
            if app.ui.pip.drag.is_none() {
                set_hover(app, &src, false, None);
            }
        }
        Input::Motion(_, x, y) => {
            let (x, y) = (*x, *y);
            let w = app.surface_size(&r).map_or(0.0, |s| s.0 as f32);
            if app.ui.pip.drag.is_none()
                && let Some(p) = app.ui.pip.press.as_ref().filter(|p| p.src == src)
                && (x - p.x).hypot(y - p.y) >= DRAG_START
            {
                app.ui.pip.drag = Some(Drag { src: src.clone(), resize: p.resize, x, y });
            }
            if let Some(d) = app.ui.pip.drag.as_mut() {
                d.x = x;
                d.y = y;
                redraw(app, &r);
                marker(app);
                return;
            }
            let snd = sound_of(app, &src).is_some();
            set_hover(app, &src, true, btn_at(w, x, y, snd));
        }
        Input::Click(_, x, y) => {
            let (x, y) = (*x, *y);
            let (w, h) = app.surface_size(&r).map_or((0.0, 0.0), |s| (s.0 as f32, s.1 as f32));
            let corner = saved(app).corner;
            let resize = on_edge(corner, w, h, x, y);
            app.ui.pip.press = Some(Press { src, x, y, resize });
        }
        Input::Release(_, x, y) => {
            let (x, y) = (*x, *y);
            let press = app.ui.pip.press.take();
            if let Some(d) = app.ui.pip.drag.take() {
                drop_marker(app);
                finish_drag(app, d);
                return;
            }
            let w = app.surface_size(&r).map_or(0.0, |s| s.0 as f32);
            if press.is_some_and(|p| p.src == src) {
                let snd = sound_of(app, &src).is_some();
                match btn_at(w, x, y, snd) {
                    Some(Btn::Close) => close_btn(app, &src),
                    Some(Btn::Sound) => {
                        if let Src::Test(n) = &src {
                            let on = !crate::capture::testsound::speaker(app, n);
                            if let Err(e) = crate::capture::testsound::set_speaker(app, n, on) {
                                eprintln!("luneod: test sound {n}: {e}");
                            }
                            redraw(app, &r);
                        }
                    }
                    _ => bring(app, &src),
                }
            }
        }
        Input::Scroll(_, dy) => {
            let s = saved(app);
            let k = if *dy > 0.0 { 1.0 / WHEEL_STEP } else { WHEEL_STEP };
            // No further than it can grow (`sync`), or the way back would be as long.
            let half = app.surface_output(&r).map(String::from).and_then(|o| area(app, &o)).map_or(u32::MAX, |a| (a.2 / 2.0) as u32);
            let width = ((s.width.min(half) as f32 * k).round() as u32).clamp(MIN_W, half.max(MIN_W));
            save(app, Saved { width, ..s });
            sync(app);
        }
        _ => {}
    }
}

fn set_hover(app: &mut App, src: &Src, hover: bool, over: Option<Btn>) {
    let Some(p) = find(app, src) else { return };
    if p.hover == hover && p.over == over {
        return;
    }
    p.hover = hover;
    p.over = over;
    redraw(app, &role(src));
}

/// Where a drag would put things: the corner nearest the pointer (moving), or the new width
/// (sizing). Global logical on the PiP's output.
fn drag_target(app: &mut App) -> Option<(String, Corner, u32, (i32, i32, u32, u32))> {
    let d = app.ui.pip.drag.as_ref()?;
    let (resize, x, y) = (d.resize, d.x, d.y);
    let p = app.ui.pip.list.iter().find(|p| p.src == d.src)?;
    let (out, at) = (p.output.clone(), p.at?);
    let (zx, zy, ow, oh) = area(app, &out)?;
    let s = saved(app);
    let (px, py) = (at.0 as f32 + x, at.1 as f32 + y);
    if resize {
        // The corner stays; the pointer's distance from it is the new width (or height).
        let cx = if s.corner.right() { (at.0 + at.2 as i32) as f32 } else { at.0 as f32 };
        let cy = if s.corner.bottom() { (at.1 + at.3 as i32) as f32 } else { at.1 as f32 };
        let aspect = at.3 as f32 / at.2.max(1) as f32;
        let by_w = (px - cx).abs();
        let by_h = (py - cy).abs() / aspect.max(0.01);
        let width = (by_w.max(by_h).round() as u32).clamp(MIN_W, ((ow / 2.0) as u32).max(MIN_W));
        let (w, h) = (width, (width as f32 * aspect).round() as u32);
        let x0 = if s.corner.right() { cx as i32 - w as i32 } else { cx as i32 };
        let y0 = if s.corner.bottom() { cy as i32 - h as i32 } else { cy as i32 };
        return Some((out, s.corner, width, (x0, y0, w, h)));
    }
    let corner = Corner::of(px - zx as f32 > ow / 2.0, py - zy as f32 > oh / 2.0);
    let (w, h) = (at.2, at.3);
    let x0 = zx + if corner.right() { ow as i32 - MARGIN - w as i32 } else { MARGIN };
    let y0 = zy + if corner.bottom() { oh as i32 - MARGIN - h as i32 } else { MARGIN };
    Some((out, corner, s.width, (x0, y0, w, h)))
}

/// The outline where a drag would put the PiP (a full-monitor overlay that takes no input).
fn marker(app: &mut App) {
    let Some((out, _, _, rect)) = drag_target(app) else { return };
    let r = Role::PipDrop(out.clone());
    app.ui.pip_drop = Some(rect);
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
        size: (0, 0),
        margin: [0; 4],
        keyboard: KeyboardInteractivity::None,
        input: false,
        namespace: NAMESPACE,
        output: Some(out),
        tiny: false,
    };
    app.place(r.clone(), spec);
    if app.is_mapped(&r) {
        redraw_drop(app, &r);
    }
}

fn drop_marker(app: &mut App) {
    app.ui.pip_drop = None;
    for r in app.roles() {
        if matches!(r, Role::PipDrop(_)) {
            app.destroy(&r);
        }
    }
}

/// Paints the drop outline.
pub fn redraw_drop(app: &mut App, r: &Role) {
    let Some((x, y, w, h)) = app.ui.pip_drop else { return };
    let t = app.theme;
    app.present(r, move |_, c, _, _| {
        c.rrect(x as f32, y as f32, w as f32, h as f32, 10.0, t.accent.with_alpha(0.18));
        c.border(x as f32, y as f32, w as f32, h as f32, 10.0, 2.0, t.accent);
        Hits::default()
    });
}

fn finish_drag(app: &mut App, d: Drag) {
    app.ui.pip.drag = Some(d);
    let target = drag_target(app);
    app.ui.pip.drag = None;
    if let Some((_, corner, width, _)) = target {
        save(app, Saved { corner, width });
    }
    sync(app);
}

/// For desktop_state / introspect: each PiP's app, monitor, place.
pub fn state(app: &App) -> Json {
    let s = load(app);
    let list: Vec<Json> = app
        .ui
        .pip
        .list
        .iter()
        .map(|p| {
            let mut j = json!({ "output": p.output, "shown": p.at.is_some(), "rect": p.at.map(|a| [a.0, a.1, a.2 as i32, a.3 as i32]) });
            match &p.src {
                Src::Win(w) => j["address"] = json!(crate::wmc::addr(*w)),
                Src::Test(n) => j["test_monitor"] = json!(n),
            }
            j
        })
        .collect();
    json!({ "corner": s.corner.name(), "width": s.width, "pips": list })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_keeps_old_format_and_base() {
        let old: File = serde_json::from_str(r#"{"corner":"top-left","width":500}"#).unwrap();
        assert_eq!(old.at, Saved { corner: Corner::TopLeft, width: 500 });
        assert!(old.base.is_none());
        let def = Saved::configured(&Default::default());
        assert_eq!(def, Saved { corner: Corner::BottomRight, width: 480 });
        let new = File { at: old.at, base: Some(def) };
        let back: File = serde_json::from_slice(&serde_json::to_vec(&new).unwrap()).unwrap();
        assert_eq!((back.at, back.base), (old.at, Some(def)));
        let odd = crate::config::DesktopCfg { pip_corner: "middle".into(), pip_width: 10, ..Default::default() };
        assert_eq!(Saved::configured(&odd), Saved { corner: Corner::BottomRight, width: MIN_W });
    }
}
