//! Previews of the agents' test monitors (M9d): the user sees what an agent does there.
//!
//! Each new test monitor gets a small live picture at the bottom right of the monitor in use
//! (`[agents] preview`): a layer surface, so it is no app in the app list and stays over the start
//! page. luneo-wm draws its picture (a live view, v31, PiP step 1): the test monitor's own buffers
//! scaled into a clear rectangle of the surface, at the test monitor's frame rate, no copy; luneod
//! draws only the header. Its × hides it (the agent pill offers it again); a click on the picture
//! opens the mirror. The mirror's picture is a live view too (v33, PiP step 3: luneo-wm draws it in
//! front of the mirror window's content, inset by [`MIRROR_PAD`] so the window's rounded corners
//! stay clear). Without luneo-wm both fall back to an output stream (`wl::stream`: a frame when
//! the test monitor changed, at most five per second).
//!
//! The mirror is a normal app (B-196 step 2, app id `luneo-mirror`): the person's first click or
//! key in its picture takes the test monitor over. Their pointer and keys then go to the test monitor's own
//! seat (its windows react as to the agent's input), the agent's input there is refused (reading
//! still works) and its next tool reply says so. "Hand back" in the header or closing the window
//! gives it back.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, QueueHandle};

use super::agent::resample;
use super::wl::Shot;
use crate::app::{App, GlobalData, Role, Spec};
use crate::wmc::proto::luneo_live_view_v1::{self as lv, LuneoLiveViewV1};
use crate::panel::Hits;

/// Layer namespace of the small previews.
pub const APP_ID: &str = "luneo-preview";
/// A lane's mirror is a normal app (luneo-wm floats `luneo-preview`, and the start page hides
/// floating apps).
pub const MIRROR_ID: &str = "luneo-mirror";
/// Width of the small preview (logical px); on a monitor narrower than 1600 px a smaller one.
const WIDTH: u32 = 480;
const WIDTH_NARROW: u32 = 360;
/// Its distance from the monitor's right and bottom edges.
const MARGIN: i32 = 16;
/// The × at the small preview's header end.
const CLOSE_W: f32 = 30.0;
/// A lane's mirror opens larger.
const MIRROR_WIDTH: u32 = 960;
/// The header strip above the picture (logical px).
const HEAD: f32 = 30.0;
/// The "Hand back" button's width at the header's right end.
const BACK_W: f32 = 104.0;
/// The mirror's live picture keeps this far from the window's edges (logical px): luneo-wm draws it
/// in front of the window, square, so it must not reach the rounded corners.
const MIRROR_PAD: f32 = 8.0;

pub struct Preview {
    pub name: String,
    stream: Option<u64>,
    /// Latest frame at the test monitor's size (each window size is scaled from it in one step).
    frame: Option<Shot>,
    /// Texture key; the uploaded size changes with the window (the small preview's is `key ^ 1`).
    key: u64,
    uploaded: Option<(u32, u32)>,
    pip_up: Option<(u32, u32)>,
    /// The user hid the small preview.
    pub hidden: bool,
    /// The mirror is open (the small preview is away meanwhile).
    mirror: bool,
    frames: u64,
    /// The person has taken the test monitor over (their input goes there, the agent's is refused).
    pub taken: bool,
    /// The pointer is over the header's "Hand back" button.
    over_back: bool,
    /// The small preview's picture, drawn by luneo-wm (None: not on luneo-wm, or not shown).
    live: Option<Live>,
    /// The mirror's picture, drawn by luneo-wm in front of the mirror window (None: not on
    /// luneo-wm, or no mirror).
    mlive: Option<Live>,
}

/// A live view (luneo_live_view_v1) and the rectangle it was given last.
struct Live {
    obj: LuneoLiveViewV1,
    rect: (i32, i32, u32, u32),
}

impl Drop for Live {
    fn drop(&mut self) {
        self.obj.destroy();
    }
}

impl Dispatch2<LuneoLiveViewV1, App> for GlobalData {
    fn event(&self, _: &mut App, _: &LuneoLiveViewV1, _: lv::Event, _: &Connection, _: &QueueHandle<App>) {}
}

#[derive(Default)]
pub struct Previews {
    pub list: Vec<Preview>,
}

fn role(name: &str) -> Role {
    Role::Preview(name.to_string())
}

fn key_of(name: &str) -> u64 {
    let mut h = DefaultHasher::new();
    ("luneo-preview", name).hash(&mut h);
    // Top bits clear: not a raw notification image (0b10) nor a colour glyph (0b11).
    h.finish() >> 2
}

fn title(app: &App, name: &str) -> String {
    let agent = app.cap.testmon.mons.iter().find(|m| m.name == name).map_or("agent", |m| m.agent.as_str());
    format!("{name} · {agent}")
}

fn pip_role(name: &str) -> Role {
    Role::Pip(name.to_string())
}

/// The preview's entry, made if it has none.
fn entry<'a>(app: &'a mut App, name: &str) -> &'a mut Preview {
    if let Some(i) = app.cap.preview.list.iter().position(|p| p.name == name) {
        return &mut app.cap.preview.list[i];
    }
    app.cap.preview.list.push(Preview {
        name: name.to_string(),
        stream: None,
        frame: None,
        key: key_of(name),
        uploaded: None,
        pip_up: None,
        hidden: false,
        mirror: false,
        frames: 0,
        taken: false,
        over_back: false,
        live: None,
        mlive: None,
    });
    app.cap.preview.list.last_mut().expect("pushed")
}

/// Height for `width` at the test monitor's aspect, header included.
fn height_for(app: &App, name: &str, width: u32) -> u32 {
    let geo = app.cap.testmon.mons.iter().find(|m| m.name == name).and_then(|m| m.geo);
    let aspect = geo.map_or(9.0 / 16.0, |g| g.3 as f64 / g.2.max(1) as f64);
    ((width as f64 * aspect).round() as u32 + HEAD as u32).max(90)
}

/// A new test monitor of an agent: its small preview comes up (`[agents] preview`).
pub fn created(app: &mut App, name: &str) {
    if app.core.config.agents.preview {
        open(app, name);
    }
}

/// Shows the small preview of test monitor `name` (again) at the bottom right of the monitor in use.
pub fn open(app: &mut App, name: &str) {
    let p = entry(app, name);
    p.hidden = false;
    if p.mirror {
        return;
    }
    place_pip(app, name);
    if app.cap.preview.list.iter().any(|p| p.name == name && p.live.is_some()) {
        // luneo-wm draws it: no stream (one left over from the mirror stops).
        stop_stream(app, name);
        if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
            p.frame = None;
        }
    } else {
        start_stream(app, name);
    }
}

fn place_pip(app: &mut App, name: &str) {
    let r = pip_role(name);
    if app.has_surface(&r) {
        return;
    }
    let out = crate::wmc::active_output(app).or_else(|| app.output.clone()).filter(|o| !super::testmon::is_test(o));
    let narrow = app.output_size(out.as_deref()).is_some_and(|s| s.0 < 1600.0);
    let width = if narrow { WIDTH_NARROW } else { WIDTH };
    let spec = Spec {
        // Overlay: over the start page (Top) also when that maps again later (a closed mirror);
        // newer overlays (toasts, menus) still lie above it.
        layer: Layer::Overlay,
        anchor: Anchor::BOTTOM | Anchor::RIGHT,
        size: (width, height_for(app, name, width)),
        margin: [0, MARGIN, MARGIN, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: APP_ID,
        output: out,
        tiny: false,
    };
    app.place(r.clone(), spec);
    // Its picture: a live view of the test monitor under the surface (luneo-wm v31).
    let view = app.wl_surface(&r).and_then(|s| {
        let wm = app.core.wm.wm.as_ref()?;
        Some(wm.get_live_view(&s, name.to_string(), &app.qh(), GlobalData))
    });
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
        p.live = view.map(|obj| Live { obj, rect: (0, 0, 0, 0) });
    }
}

/// Takes the small preview off the screen (its picture is dropped).
fn unplace_pip(app: &mut App, name: &str) {
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
        p.live = None;
    }
    app.destroy(&pip_role(name));
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name)
        && let Some((w, h)) = p.pip_up.take()
    {
        let k = p.key ^ 1;
        app.drop_image((k, w, h));
    }
}

/// Opens test monitor `name` as a lane's mirror (larger; its keyboard made ready for a takeover).
pub fn open_mirror(app: &mut App, name: &str) {
    let has = app.has_surface(&role(name));
    let p = entry(app, name);
    if p.mirror && has {
        return;
    }
    p.mirror = true;
    p.mlive = None;
    unplace_pip(app, name);
    let pad = (2.0 * MIRROR_PAD) as u32;
    let size = (MIRROR_WIDTH + pad, height_for(app, name, MIRROR_WIDTH) + pad);
    let title = title(app, name);
    let spec = Spec {
        layer: Layer::Top,
        anchor: Anchor::empty(),
        size,
        margin: [0; 4],
        // Keys only matter in a takeover; an xdg toplevel takes the focus when clicked.
        keyboard: KeyboardInteractivity::OnDemand,
        input: true,
        namespace: MIRROR_ID,
        output: None,
        tiny: false,
    };
    app.place(role(name), spec);
    app.set_title(&role(name), &title);
    // Its picture: a live view of the test monitor in front of the window (luneo-wm v33).
    let view = app.wl_surface(&role(name)).and_then(|s| {
        let wm = app.core.wm.wm.as_ref()?;
        Some(wm.get_live_view(&s, name.to_string(), &app.qh(), GlobalData))
    });
    let live = view.is_some();
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
        p.mlive = view.map(|obj| Live { obj, rect: (0, 0, 0, 0) });
    }
    if live {
        stop_stream(app, name);
    } else {
        start_stream(app, name);
    }
    super::control::vout::mirror_prepare_kb(app, name);
}

fn start_stream(app: &mut App, name: &str) {
    start_stream_try(app, name, 0);
}

/// A new headless output reaches luneod's registry a moment after the compositor made it: retries
/// for up to 3 s.
fn start_stream_try(app: &mut App, name: &str, tries: u32) {
    if !app.cap.preview.list.iter().any(|p| p.name == name && p.stream.is_none() && (p.mirror || !p.hidden)) {
        return;
    }
    if app.output_by_name(name).is_none() && tries < 30 {
        let n = name.to_string();
        let r = app.handle().insert_source(calloop::timer::Timer::from_duration(std::time::Duration::from_millis(100)), move |_, _, app: &mut App| {
            start_stream_try(app, &n, tries + 1);
            calloop::timer::TimeoutAction::Drop
        });
        if let Err(e) = r {
            eprintln!("luneod: preview timer: {e}");
        }
        return;
    }
    let n = name.to_string();
    let r = super::wl::stream(
        app,
        name,
        true,
        Box::new(move |app: &mut App, r: Result<Shot, String>| match r {
            Ok(shot) => frame(app, &n, shot),
            Err(e) => {
                if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == n) {
                    p.stream = None;
                }
                eprintln!("luneod: preview {n}: {e}");
            }
        }),
    );
    match r {
        Ok(id) => {
            if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
                p.stream = Some(id);
            }
        }
        Err(e) => eprintln!("luneod: preview {name}: {e}"),
    }
}

fn stop_stream(app: &mut App, name: &str) {
    let Some(id) = app.cap.preview.list.iter_mut().find(|p| p.name == name).and_then(|p| p.stream.take()) else { return };
    super::wl::stop_stream(app, id);
}

fn frame(app: &mut App, name: &str, shot: Shot) {
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) else { return };
    p.frame = Some(shot);
    // The next redraw uploads the new picture (at the same size it replaces the old one).
    p.uploaded = None;
    p.pip_up = None;
    p.frames += 1;
    for r in [role(name), pip_role(name)] {
        if app.is_mapped(&r) {
            redraw(app, &r);
        }
    }
}

/// Removes the preview (its test monitor is gone).
pub fn close(app: &mut App, name: &str) {
    hand_back(app, name);
    stop_stream(app, name);
    unplace_pip(app, name);
    if let Some(i) = app.cap.preview.list.iter().position(|p| p.name == name) {
        let mut p = app.cap.preview.list.remove(i);
        p.mlive = None;
        if let Some((w, h)) = p.uploaded {
            app.drop_image((p.key, w, h));
        }
    }
    app.destroy(&role(name));
    super::control::previews_changed(app);
}

/// The user closed the mirror: the takeover ends, the small preview comes back.
pub fn closed(app: &mut App, name: &str) {
    hand_back(app, name);
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) else { return };
    p.mirror = false;
    p.hidden = false;
    p.mlive = None;
    if let Some((w, h)) = p.uploaded.take() {
        let k = p.key;
        app.drop_image((k, w, h));
    }
    // The mirror's surface may still be listed until the compositor's close is handled.
    app.destroy(&role(name));
    open(app, name);
    super::control::previews_changed(app);
}

/// The user hid the small preview (its ×): the stream stops until it is shown again.
fn hide(app: &mut App, name: &str) {
    unplace_pip(app, name);
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) else { return };
    p.hidden = true;
    if !p.mirror {
        p.frame = None;
        stop_stream(app, name);
    }
    super::control::previews_changed(app);
}

/// Clicks on a small preview: its × hides it, anywhere else opens the mirror. An agent's own
/// clicks do nothing here.
pub fn input(app: &mut App, ev: &crate::app::Input) -> bool {
    let crate::app::Input::Click(Role::Pip(n), x, y) = ev else {
        return matches!(ev, crate::app::Input::Motion(Role::Pip(_), ..) | crate::app::Input::Release(Role::Pip(_), ..));
    };
    if super::control::input_origin(app).is_some() {
        return true;
    }
    let n = n.clone();
    let w = app.surface_size(&pip_role(&n)).map_or(0.0, |s| s.0 as f32);
    if (*y as f32) < HEAD && *x as f32 >= w - CLOSE_W {
        hide(app, &n);
    } else {
        open_mirror(app, &n);
    }
    true
}

/// Whether some preview is hidden (the pill offers it).
pub fn any_hidden(app: &App) -> bool {
    app.cap.preview.list.iter().any(|p| p.hidden && !p.mirror)
}

/// Shows every hidden preview again.
pub fn show_hidden(app: &mut App) {
    let names: Vec<String> = app.cap.preview.list.iter().filter(|p| p.hidden && !p.mirror).map(|p| p.name.clone()).collect();
    for n in names {
        open(app, &n);
    }
    super::control::previews_changed(app);
}

/// The picture's place in a window of `w` × `h` (logical) for a frame of `fw` × `fh` px: below
/// the header, fitted, letterboxed.
fn picture_rect(w: f32, h: f32, fw: u32, fh: u32) -> (f32, f32, f32, f32) {
    picture_rect_pad(w, h, fw, fh, 0.0)
}

/// [`picture_rect`] kept `pad` from the window's edges and the header.
fn picture_rect_pad(w: f32, h: f32, fw: u32, fh: u32, pad: f32) -> (f32, f32, f32, f32) {
    let (aw, ah) = ((w - 2.0 * pad).max(1.0), (h - HEAD - 2.0 * pad).max(1.0));
    let s = (aw / fw.max(1) as f32).min(ah / fh.max(1) as f32);
    let (pw, ph) = (fw as f32 * s, fh as f32 * s);
    (pad + ((aw - pw) / 2.0).floor(), HEAD + pad + ((ah - ph) / 2.0).floor(), pw, ph)
}

/// Paints a preview: a header (monitor, agent, takeover state), then the latest frame fitted
/// below it, letterboxed.
pub fn redraw(app: &mut App, r: &Role) {
    let (name, pip) = match r {
        Role::Preview(n) => (n, false),
        Role::Pip(n) => (n, true),
        _ => return,
    };
    if pip && app.cap.preview.list.iter().any(|p| &p.name == name && p.live.is_some()) {
        let name = name.clone();
        return redraw_live(app, &name);
    }
    if !pip && app.cap.preview.list.iter().any(|p| &p.name == name && p.mlive.is_some()) {
        let name = name.clone();
        return redraw_mirror_live(app, &name);
    }
    let Some((pw, ph)) = app.surface_px(r) else { return };
    let lw = app.surface_size(r).map_or(pw, |s| s.0.max(1));
    let head_px = (HEAD * pw as f32 / lw as f32).round() as u32;
    let ph = ph.saturating_sub(head_px).max(1);
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| &p.name == name) else { return };
    let key = if pip { p.key ^ 1 } else { p.key };
    let (taken, over_back) = (p.taken && !pip, p.over_back && !pip);
    let mut img = None;
    if let Some(f) = &p.frame {
        // Fitted into the window, letterboxed; larger than the source too (interpolated).
        let s = (pw as f64 / f.w as f64).min(ph as f64 / f.h as f64);
        let want = (((f.w as f64 * s).round() as u32).clamp(1, pw), ((f.h as f64 * s).round() as u32).clamp(1, ph));
        let up = if pip { &mut p.pip_up } else { &mut p.uploaded };
        if *up != Some(want) {
            let small = resample(f, want.0, want.1);
            let old = up.replace((small.w, small.h));
            let sz = (small.w, small.h);
            if let Some((w, h)) = old {
                app.drop_image((key, w, h));
            }
            app.put_image((key, sz.0, sz.1), small.px);
            app.pin_image((key, sz.0, sz.1));
            img = Some(sz);
        } else {
            img = *up;
        }
    }
    let t = app.theme;
    let title = title(app, name);
    let waiting = img.is_none();
    app.present(r, move |_, c, w, h| {
        c.rrect(0.0, 0.0, w, h, 0.0, t.surface);
        // Header: what it shows, and who has control.
        c.rect(0.0, 0.0, w, HEAD, t.surface_2);
        let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: 400 };
        let fb = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
        let cy = HEAD / 2.0;
        let tw = c.text(10.0, cy, &title, fb, t.text);
        let (state, col) = if pip {
            ("click to watch larger", t.muted)
        } else if taken {
            ("you have control: the agent's input is refused", t.accent)
        } else {
            ("click or type in the picture to take over", t.muted)
        };
        let room = w - (10.0 + tw + 12.0) - if pip { CLOSE_W } else { 0.0 };
        if room > 40.0 {
            let state = crate::panel::fit(c, state, f, room);
            c.text(10.0 + tw + 12.0, cy, &state, f, col);
        }
        if pip {
            let cw = c.measure("×", fb);
            c.text(w - CLOSE_W + (CLOSE_W - cw) / 2.0, cy, "×", fb, t.muted);
        }
        if taken {
            let bx = w - BACK_W - 6.0;
            c.rrect(bx, 4.0, BACK_W, HEAD - 8.0, 6.0, if over_back { t.accent } else { t.surface_hi });
            let label = "Hand back";
            let lw = c.measure(label, fb);
            c.text(bx + (BACK_W - lw) / 2.0, cy, label, fb, if over_back { t.surface } else { t.text });
        }
        if let Some((iw, ih)) = img {
            // Logical size whose physical size is exactly the uploaded one.
            let s = c.scale();
            let (bw, bh) = (iw as f32 / s, ih as f32 / s);
            let (x, y) = (((w - bw) / 2.0).floor(), HEAD + ((h - HEAD - bh) / 2.0).floor());
            c.image(x, y, bw, bh, 0.0, key);
            if taken {
                c.border(x, y, bw, bh, 0.0, 2.0, t.accent);
            }
        } else if waiting {
            c.text(t.pad, HEAD + (h - HEAD) / 2.0, "waiting for the test monitor…", f, t.muted);
        }
        Hits::default()
    });
}

/// Paints a small preview whose picture luneo-wm draws: the header, and the surface colour
/// around the picture's rectangle (left clear, the live view lies under it).
fn redraw_live(app: &mut App, name: &str) {
    let r = pip_role(name);
    let Some((w, h)) = app.surface_size(&r) else { return };
    let (fw, fh) = super::testwm::out(app, name).map_or((16, 9), |o| ((o.w * o.scale) as u32, (o.h * o.scale) as u32));
    let (x, y, pw, ph) = picture_rect(w as f32, h as f32, fw, fh);
    let rect = (x as i32, y as i32, pw.round() as u32, ph.round() as u32);
    if let Some(l) = app.cap.preview.list.iter_mut().find(|p| p.name == name).and_then(|p| p.live.as_mut())
        && l.rect != rect
    {
        l.obj.set_rect(rect.0, rect.1, rect.2, rect.3);
        l.rect = rect;
    }
    let t = app.theme;
    let title = title(app, name);
    let (px, py, pw, ph) = (rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32);
    app.present(&r, move |_, c, w, h| {
        // Around the picture: header and letterbox bars (the picture's rectangle stays clear).
        c.rect(0.0, 0.0, w, py, t.surface);
        c.rect(0.0, py + ph, w, (h - py - ph).max(0.0), t.surface);
        c.rect(0.0, py, px, ph, t.surface);
        c.rect(px + pw, py, (w - px - pw).max(0.0), ph, t.surface);
        c.rect(0.0, 0.0, w, HEAD, t.surface_2);
        let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: 400 };
        let fb = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
        let cy = HEAD / 2.0;
        let tw = c.text(10.0, cy, &title, fb, t.text);
        let room = w - (10.0 + tw + 12.0) - CLOSE_W;
        if room > 40.0 {
            let state = crate::panel::fit(c, "click to watch larger", f, room);
            c.text(10.0 + tw + 12.0, cy, &state, f, t.muted);
        }
        let cw = c.measure("×", fb);
        c.text(w - CLOSE_W + (CLOSE_W - cw) / 2.0, cy, "×", fb, t.muted);
        Hits::default()
    });
}

/// Where in the window the picture lies (logical), from the test monitor's size.
fn picture_in(app: &App, name: &str) -> Option<(f32, f32, f32, f32)> {
    let r = role(name);
    let (w, h) = app.surface_size(&r)?;
    let o = super::testwm::out(app, name)?;
    let pad = if app.cap.preview.list.iter().any(|p| p.name == name && p.mlive.is_some()) { MIRROR_PAD } else { 0.0 };
    Some(picture_rect_pad(w as f32, h as f32, (o.w * o.scale) as u32, (o.h * o.scale) as u32, pad))
}

/// Paints a mirror whose picture luneo-wm draws in front of it: background, header and the
/// takeover frame; a dark placeholder where the picture goes (seen only before its first frame).
fn redraw_mirror_live(app: &mut App, name: &str) {
    let r = role(name);
    let Some((w, h)) = app.surface_size(&r) else { return };
    let (fw, fh) = super::testwm::out(app, name).map_or((16, 9), |o| ((o.w * o.scale) as u32, (o.h * o.scale) as u32));
    let (x, y, pw, ph) = picture_rect_pad(w as f32, h as f32, fw, fh, MIRROR_PAD);
    let rect = (x as i32, y as i32, pw.round() as u32, ph.round() as u32);
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) else { return };
    if let Some(l) = p.mlive.as_mut()
        && l.rect != rect
    {
        l.obj.set_rect(rect.0, rect.1, rect.2, rect.3);
        l.rect = rect;
    }
    let (taken, over_back) = (p.taken, p.over_back);
    let t = app.theme;
    let title = title(app, name);
    let (px, py, pw, ph) = (rect.0 as f32, rect.1 as f32, rect.2 as f32, rect.3 as f32);
    app.present(&r, move |_, c, w, h| {
        c.rect(0.0, 0.0, w, h, t.surface);
        c.rect(0.0, 0.0, w, HEAD, t.surface_2);
        let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: 400 };
        let fb = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: t.weight_strong };
        let cy = HEAD / 2.0;
        let tw = c.text(10.0, cy, &title, fb, t.text);
        let (state, col) = if taken {
            ("you have control: the agent's input is refused", t.accent)
        } else {
            ("click or type in the picture to take over", t.muted)
        };
        let room = w - (10.0 + tw + 12.0) - if taken { BACK_W + 12.0 } else { 0.0 };
        if room > 40.0 {
            let state = crate::panel::fit(c, state, f, room);
            c.text(10.0 + tw + 12.0, cy, &state, f, col);
        }
        if taken {
            let bx = w - BACK_W - 6.0;
            c.rrect(bx, 4.0, BACK_W, HEAD - 8.0, 6.0, if over_back { t.accent } else { t.surface_hi });
            let label = "Hand back";
            let lw = c.measure(label, fb);
            c.text(bx + (BACK_W - lw) / 2.0, cy, label, fb, if over_back { t.surface } else { t.text });
            // Around the picture (luneo-wm draws the picture over the inner part).
            c.border(px - 3.0, py - 3.0, pw + 6.0, ph + 6.0, 3.0, 2.0, t.accent);
        }
        c.rect(px, py, pw, ph, luneo_render::Rgba(0, 0, 0, 255));
        Hits::default()
    });
}

fn on_back(app: &App, name: &str, x: f64, y: f64) -> bool {
    let Some((w, _)) = app.surface_size(&role(name)) else { return false };
    let bx = w as f64 - BACK_W as f64 - 6.0;
    (y as f32) < HEAD && x >= bx && x < bx + BACK_W as f64
}

fn set_taken(app: &mut App, name: &str, taken: bool) {
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) else { return };
    if p.taken == taken {
        return;
    }
    p.taken = taken;
    if !taken {
        p.over_back = false;
    }
    if app.is_mapped(&role(name)) {
        redraw(app, &role(name));
    }
    crate::card::refresh_soon(app);
}

/// Whether the person has taken test monitor `name` over (its agent's input is refused).
pub fn taken(app: &App, name: &str) -> bool {
    app.cap.preview.list.iter().any(|p| p.name == name && p.taken)
}

/// Ends a takeover: the agent has its test monitor again.
pub fn hand_back(app: &mut App, name: &str) {
    if !taken(app, name) {
        return;
    }
    // Buttons the person still holds there are let go.
    for b in [0x110, 0x111, 0x112] {
        let _ = super::control::vout::mirror_button(app, name, b, false);
    }
    set_taken(app, name, false);
}

/// The person's pointer on a preview window: the header's button, or (taking over) the test
/// monitor's pointer.
pub fn pointer(app: &mut App, name: &str, e: &smithay_client_toolkit::seat::pointer::PointerEvent) {
    use smithay_client_toolkit::seat::pointer::PointerEventKind as K;
    let (x, y) = e.position;
    let back = taken(app, name) && on_back(app, name, x, y);
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name)
        && p.over_back != back
    {
        p.over_back = back;
        redraw(app, &role(name));
    }
    let at = picture_in(app, name).and_then(|(px, py, pw, ph)| {
        let (fx, fy) = ((x as f32 - px) / pw, (y as f32 - py) / ph);
        ((0.0..1.0).contains(&fx) && (0.0..1.0).contains(&fy)).then_some((fx as f64, fy as f64))
    });
    // The agent's own pointer (it just sent input, the person didn't) never takes its test monitor
    // over: a zoom or a window moved under it locked the agent out (demo Take 9 #71).
    let agents = super::control::input_origin(app).is_some();
    let r = match e.kind {
        K::Press { .. } if agents => Ok(()),
        K::Press { button, .. } if back && button == 0x110 => {
            hand_back(app, name);
            Ok(())
        }
        K::Press { button, .. } => match at {
            Some((fx, fy)) => {
                set_taken(app, name, true);
                super::control::vout::mirror_motion(app, name, fx, fy).and_then(|()| super::control::vout::mirror_button(app, name, button, true))
            }
            None => Ok(()),
        },
        K::Release { button, .. } if taken(app, name) => super::control::vout::mirror_button(app, name, button, false),
        K::Motion { .. } if taken(app, name) => match at {
            Some((fx, fy)) => super::control::vout::mirror_motion(app, name, fx, fy),
            None => Ok(()),
        },
        K::Axis { vertical, horizontal, .. } if taken(app, name) && at.is_some() => {
            let (fx, fy) = at.expect("checked");
            let _ = super::control::vout::mirror_motion(app, name, fx, fy);
            let mut r = Ok(());
            for (v, a) in [(true, vertical), (false, horizontal)] {
                if a.value120 != 0 || a.absolute != 0.0 {
                    r = super::control::vout::mirror_scroll(app, name, v, a.value120, a.absolute);
                }
            }
            r
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        eprintln!("luneod: mirror {name}: {e}");
    }
    app.flush_wayland();
}

/// A key of the person's keyboard while preview `name` has the keyboard focus: a takeover's
/// keys go to the test monitor (the first key takes it over).
pub fn key(app: &mut App, name: &str, code: u32, down: bool) {
    let Some(map) = app.keymap.clone() else { return };
    // An agent's key (it just sent input) neither takes over nor reaches the test monitor as the
    // person's (Take 9 #71: keyboard:press p went in as user input).
    if super::control::input_origin(app).is_some() && !taken(app, name) {
        return;
    }
    if down {
        set_taken(app, name, true);
    } else if !taken(app, name) {
        return;
    }
    if let Err(e) = super::control::vout::mirror_key(app, name, &map, code, down) {
        eprintln!("luneod: mirror {name}: {e}");
    }
    app.flush_wayland();
}

/// The person's modifiers while preview `name` has the keyboard focus (during a takeover).
pub fn mods(app: &mut App, name: &str, raw: (u32, u32, u32, u32)) {
    if !taken(app, name) {
        return;
    }
    let _ = super::control::vout::mirror_mods(app, name, raw);
    app.flush_wayland();
}

pub fn state(app: &App, name: &str) -> Json {
    match app.cap.preview.list.iter().find(|p| p.name == name) {
        Some(p) => json!({
            "shown": !p.hidden, "streaming": p.stream.is_some(), "frames": p.frames, "taken": p.taken,
            "live": p.live.is_some(), "mirror_live": p.mlive.is_some(),
        }),
        None => Json::Null,
    }
}
