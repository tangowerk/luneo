//! Picture-in-picture of apps (SPEC 2026-12-20 "Picture-in-picture", step 2): a small live
//! picture of an app that stays on its monitor while other apps are in front. luneo-wm draws the
//! picture (luneo_wm_v1 v32 get_window_live_view: the window's own buffers, rounded, with a
//! shadow, no copy) under a layer surface of luneod's that is clear except for the bar the pointer
//! brings up (name, "Larger", ×).
//!
//! Super+P toggles it for the focused app, the frame's app tiles offer it under the pointer and
//! mark it, agents use window:pip. It starts at the bottom right (~480 px wide); a drag snaps it
//! to the nearest corner, the wheel or a drag on its inner edge sizes it; corner and width are
//! remembered (`$XDG_STATE_HOME/luneo/pip.json`) until Setup's default (`[desktop] pip_corner`,
//! `pip_width`) changes. Several PiPs stack at the corner. It hides
//! while its app shows on that monitor anyway or a fullscreen app is in front, and ends with ×,
//! Super+P again or when the app closes. A click on the picture brings the app to the front.

use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, GlobalData, Input, Role, Spec};
use crate::panel::Hits;
use crate::wmc::proto::luneo_live_view_v1::LuneoLiveViewV1;

/// Layer namespace of the PiP surfaces.
pub const NAMESPACE: &str = "luneo-pip";
/// Distance from the monitor's edges, and between stacked PiPs.
const MARGIN: i32 = 16;
const GAP: i32 = 12;
/// The bar over the picture's top while the pointer is on it.
const BAR: f32 = 30.0;
const BTN_W: f32 = 30.0;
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

struct Pip {
    win: u32,
    /// The monitor it stays on.
    output: String,
    live: Option<Live>,
    /// Where it lies now (logical, on its output), None: hidden.
    at: Option<(i32, i32, u32, u32)>,
    /// The window's last known size (luneo-wm reports none while the stage hides it).
    size: (i32, i32),
    hover: bool,
    over: Option<Btn>,
}

struct Press {
    win: u32,
    x: f32,
    y: f32,
    resize: bool,
}

/// A drag of a PiP: where it lay when pressed, and the pointer now (surface-local).
struct Drag {
    win: u32,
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

fn role(win: u32) -> Role {
    Role::AppPip(win)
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
    app.ui.pip.list.iter().any(|p| p.win == win)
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
        app.ui.pip.list.push(Pip { win, output, live: None, at: None, size, hover: false, over: None });
        // A luneo app hidden behind others may have missed repaints (pages::refresh_all).
        crate::pages::wm_changed(app);
    } else {
        end(app, win);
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

fn end(app: &mut App, win: u32) {
    if let Some(i) = app.ui.pip.list.iter().position(|p| p.win == win) {
        app.ui.pip.list.remove(i);
    }
    app.destroy(&role(win));
    if app.ui.pip.drag.as_ref().is_some_and(|d| d.win == win) {
        app.ui.pip.drag = None;
        drop_marker(app);
    }
}

/// Whether a PiP on `output` of window `win` would show now: not while the app shows on that
/// monitor anyway, nor under a fullscreen app.
fn wanted(app: &App, win: u32, output: &str) -> bool {
    let st = &app.core.wm;
    let on_here = |w: &crate::wmc::Window| !w.hidden && w.workspace != 0 && st.workspaces.iter().any(|s| s.id == w.workspace && s.shown && s.output == output);
    let Some(w) = crate::wmc::window(st, win) else { return false };
    if on_here(w) {
        return false;
    }
    !st.windows.iter().any(|w| w.fullscreen && on_here(w))
}

/// The picture's size for width `width`: the window's aspect (16:9 until it has a size).
fn size_for(app: &mut App, win: u32, width: u32) -> (u32, u32) {
    let now = crate::wmc::window(&app.core.wm, win).map(|w| (w.place.2, w.place.3)).filter(|s| s.0 > 1 && s.1 > 1);
    let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) else { return (width, width * 9 / 16) };
    if let Some(s) = now {
        p.size = s;
    }
    let (w, h) = if p.size.0 <= 1 || p.size.1 <= 1 { (16, 9) } else { p.size };
    (width, ((width as f64 * h as f64 / w as f64).round() as u32).max(60))
}

/// Brings every PiP in line with the windows: closed apps end theirs, shown ones go away while
/// their app is on that monitor (or a fullscreen app is in front), the rest stack at the corner.
pub fn sync(app: &mut App) {
    if app.ui.pip.list.is_empty() {
        return;
    }
    let gone: Vec<u32> = app.ui.pip.list.iter().filter(|p| crate::wmc::window(&app.core.wm, p.win).is_none()).map(|p| p.win).collect();
    for w in gone {
        end(app, w);
    }
    let s = saved(app);
    let mut outs: Vec<String> = app.ui.pip.list.iter().map(|p| p.output.clone()).collect();
    outs.dedup();
    for out in outs {
        let Some((zx, zy, ow, oh)) = area(app, &out) else { continue };
        // Never wider than half the monitor.
        let width = s.width.clamp(MIN_W, ((ow / 2.0) as u32).max(MIN_W));
        let mut offset = 0i32;
        let wins: Vec<u32> = app.ui.pip.list.iter().filter(|p| p.output == out).map(|p| p.win).collect();
        for win in wins {
            if !wanted(app, win, &out) {
                hide(app, win);
                continue;
            }
            let (w, h) = size_for(app, win, width);
            let (w, h) = (w, h.min((oh as u32).saturating_sub(2 * MARGIN as u32)));
            let x = zx + if s.corner.right() { ow as i32 - MARGIN - w as i32 } else { MARGIN };
            let y = zy + if s.corner.bottom() { oh as i32 - MARGIN - offset - h as i32 } else { MARGIN + offset };
            offset += h as i32 + GAP;
            place(app, win, &out, s.corner, offset - h as i32 - GAP, (zx, zy), (x, y, w, h));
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

fn hide(app: &mut App, win: u32) {
    if let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) {
        p.live = None;
        p.at = None;
        p.hover = false;
        p.over = None;
    }
    app.destroy(&role(win));
}

/// Shows PiP `win` at `at` (logical, on `out`): `stack` px from the corner along the edge, `zone`
/// the frame's zones at the left and top.
fn place(app: &mut App, win: u32, out: &str, corner: Corner, stack: i32, zone: (i32, i32), at: (i32, i32, u32, u32)) {
    let r = role(win);
    let (zx, zy) = zone;
    let margin = match corner {
        Corner::TopLeft => [zy + MARGIN + stack, 0, 0, zx + MARGIN],
        Corner::TopRight => [zy + MARGIN + stack, MARGIN, 0, 0],
        Corner::BottomLeft => [0, 0, MARGIN + stack, zx + MARGIN],
        Corner::BottomRight => [0, MARGIN, MARGIN + stack, 0],
    };
    let spec = Spec {
        // Overlay: over the start page and the apps; newer overlays (toasts, menus) lie above it.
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
    let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) else { return };
    p.at = Some(at);
    if fresh || p.live.is_none() {
        p.live = None;
        let view = app.wl_surface(&r).and_then(|s| {
            let wm = app.core.wm.wm.as_ref()?;
            Some(wm.get_window_live_view(&s, win, &app.qh(), GlobalData))
        });
        if let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) {
            p.live = view.map(|obj| Live { obj, rect: (0, 0, 0, 0) });
        }
    }
    if app.is_mapped(&r) {
        redraw(app, &r);
    }
}

/// The name the bar shows.
fn name(app: &mut App, win: u32) -> String {
    let Some(w) = crate::wmc::window(&app.core.wm, win).cloned() else { return String::new() };
    crate::frame::name_of(app, &w)
}

/// Paints a PiP: clear (luneo-wm's picture lies under it), the bar while the pointer is on it.
pub fn redraw(app: &mut App, r: &Role) {
    let Role::AppPip(win) = r else { return };
    let win = *win;
    let Some((w, h)) = app.surface_size(r) else { return };
    let rect = (0, 0, w, h);
    let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) else { return };
    if let Some(l) = p.live.as_mut()
        && l.rect != rect
    {
        l.obj.set_rect(rect.0, rect.1, rect.2, rect.3);
        l.rect = rect;
    }
    let (hover, over) = (p.hover, p.over);
    let title = if hover { name(app, win) } else { String::new() };
    let resizing = app.ui.pip.drag.as_ref().is_some_and(|d| d.win == win && d.resize);
    let t = app.theme;
    let radius = 10.0;
    app.present(r, move |_, c, w, h| {
        if !hover && !resizing {
            return Hits::default();
        }
        // The bar over the picture's top, rounded like it (its lower corners cut off square).
        c.clip(0.0, 0.0, w, BAR);
        c.rrect(0.0, 0.0, w, BAR + radius, radius, t.surface.with_alpha(0.86));
        c.unclip();
        let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
        let cy = BAR / 2.0;
        let room = w - 10.0 - LARGER_W - BTN_W - 12.0;
        if room > 30.0 {
            let s = crate::panel::fit(c, &title, f, room);
            c.text(10.0, cy, &s, f, t.text);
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

/// The bar's control at surface-local x, y of a PiP `w` wide.
fn btn_at(w: f32, x: f32, y: f32) -> Option<Btn> {
    if !(0.0..BAR).contains(&y) || x < 0.0 || x >= w {
        return None;
    }
    if x >= w - BTN_W {
        Some(Btn::Close)
    } else if x >= w - BTN_W - LARGER_W {
        Some(Btn::Larger)
    } else {
        None
    }
}

/// Whether x, y lies on the inner edges (towards the monitor's middle) of a PiP `w` × `h`.
fn on_edge(corner: Corner, w: f32, h: f32, x: f32, y: f32) -> bool {
    let ex = if corner.right() { x < EDGE } else { x > w - EDGE };
    let ey = if corner.bottom() { y < EDGE } else { y > h - EDGE };
    // The top edge of a bottom PiP is the bar's: only its first px, away from the buttons.
    (ex || ey) && btn_at(w, x, y).is_none()
}

/// Brings the app to the front on the PiP's monitor (it hides the PiP there).
fn bring(app: &mut App, win: u32) {
    let out = app.ui.pip.list.iter().find(|p| p.win == win).map(|p| p.output.clone()).unwrap_or_default();
    if crate::palette::is_open(app) {
        crate::card::close(app);
    }
    crate::wmc::show_app(app, win, &out, false);
}

/// Pointer events on PiPs. True: they were a PiP's.
pub fn input(app: &mut App, ev: &Input) -> bool {
    match ev {
        Input::Enter(Role::AppPip(win)) => {
            let win = *win;
            set_hover(app, win, true, None);
            true
        }
        Input::Leave(Role::AppPip(win)) => {
            let win = *win;
            if app.ui.pip.drag.is_none() {
                set_hover(app, win, false, None);
            }
            true
        }
        Input::Motion(r @ Role::AppPip(win), x, y) => {
            let (win, x, y) = (*win, *x, *y);
            let w = app.surface_size(r).map_or(0.0, |s| s.0 as f32);
            if app.ui.pip.drag.is_none()
                && let Some(p) = app.ui.pip.press.as_ref().filter(|p| p.win == win)
                && (x - p.x).hypot(y - p.y) >= DRAG_START
            {
                app.ui.pip.drag = Some(Drag { win, resize: p.resize, x, y });
            }
            if let Some(d) = app.ui.pip.drag.as_mut() {
                d.x = x;
                d.y = y;
                let r = r.clone();
                redraw(app, &r);
                marker(app);
                return true;
            }
            set_hover(app, win, true, btn_at(w, x, y));
            true
        }
        Input::Click(r @ Role::AppPip(win), x, y) => {
            let (win, x, y) = (*win, *x, *y);
            let (w, h) = app.surface_size(r).map_or((0.0, 0.0), |s| (s.0 as f32, s.1 as f32));
            let corner = saved(app).corner;
            let resize = on_edge(corner, w, h, x, y);
            app.ui.pip.press = Some(Press { win, x, y, resize });
            true
        }
        Input::Release(r @ Role::AppPip(win), x, y) => {
            let (win, x, y) = (*win, *x, *y);
            let press = app.ui.pip.press.take();
            if let Some(d) = app.ui.pip.drag.take() {
                drop_marker(app);
                finish_drag(app, d);
                return true;
            }
            // An agent's own clicks act too (window:pip is its way; this is the person's).
            let w = app.surface_size(r).map_or(0.0, |s| s.0 as f32);
            if press.is_some_and(|p| p.win == win) {
                match btn_at(w, x, y) {
                    Some(Btn::Close) => {
                        let _ = set(app, Some(win), Some(false));
                    }
                    _ => bring(app, win),
                }
            }
            true
        }
        Input::Scroll(Role::AppPip(_), dy) => {
            let s = saved(app);
            let k = if *dy > 0.0 { 1.0 / WHEEL_STEP } else { WHEEL_STEP };
            let width = ((s.width as f32 * k).round() as u32).max(MIN_W);
            save(app, Saved { width, ..s });
            sync(app);
            true
        }
        Input::RightClick(Role::AppPip(_), ..) => true,
        _ => false,
    }
}

fn set_hover(app: &mut App, win: u32, hover: bool, over: Option<Btn>) {
    let Some(p) = app.ui.pip.list.iter_mut().find(|p| p.win == win) else { return };
    if p.hover == hover && p.over == over {
        return;
    }
    p.hover = hover;
    p.over = over;
    redraw(app, &role(win));
}

/// Where a drag would put things: the corner nearest the pointer (moving), or the new width
/// (sizing). Global logical on the PiP's output.
fn drag_target(app: &mut App) -> Option<(String, Corner, u32, (i32, i32, u32, u32))> {
    let d = app.ui.pip.drag.as_ref()?;
    let (win, resize, x, y) = (d.win, d.resize, d.x, d.y);
    let p = app.ui.pip.list.iter().find(|p| p.win == win)?;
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
        .map(|p| json!({ "address": crate::wmc::addr(p.win), "output": p.output, "shown": p.at.is_some(), "rect": p.at.map(|a| [a.0, a.1, a.2 as i32, a.3 as i32]) }))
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
