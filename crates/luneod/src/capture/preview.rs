//! Preview windows of the agents' test monitors (M9d): the user sees what an agent does there.
//!
//! One xdg toplevel per test monitor (app id `luneo-preview`), opened floating on the user's
//! current workspace without taking focus (a runtime window rule, sent before each window
//! opens). Its picture is an output stream (`wl::stream`): a frame when the test monitor changed,
//! at most five per second, nothing while it is still. Closing the window only hides it; the
//! agent pill offers it again.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use super::agent::resample;
use super::wl::Shot;
use crate::app::{App, Role, Spec};
use crate::panel::Hits;

/// App id of the preview windows (window rules match it).
pub const APP_ID: &str = "luneo-preview";
/// Initial width (logical px).
const WIDTH: u32 = 480;

pub struct Preview {
    pub name: String,
    stream: Option<u64>,
    /// Latest frame at the test monitor's size (each window size is scaled from it in one step).
    frame: Option<Shot>,
    /// Texture key; the uploaded size changes with the window.
    key: u64,
    uploaded: Option<(u32, u32)>,
    /// The user closed the window (the stream is off too).
    pub hidden: bool,
    frames: u64,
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

/// Asks Hyprland to float a preview window on the current workspace without focusing it, at
/// its size in the corner of the monitor (runtime rule, matched by title: a config reload drops
/// it, so it is sent before every window).
fn rule(app: &App, title: &str, (w, h): (u32, u32), slot: u32) {
    let Some(hy) = app.core.hypr.as_ref() else { return };
    // Several previews stack upwards.
    let y = 40 + slot * (h + 20);
    let title = format!("^{}$", regex_escape(title));
    let lua = format!(
        "hl.window_rule({{ match = {{ class = \"^{APP_ID}$\", title = {} }}, float = true, pin = true, no_initial_focus = true, \
         size = {{ \"{w}\", \"{h}\" }}, move = {{ \"(monitor_w-{w}-40)\", \"(monitor_h-{h}-{y})\" }} }})",
        crate::hypr::lua_str(&title)
    );
    match hy.request(&format!("eval {lua}")) {
        Ok(r) if r.trim() == "ok" => {}
        Ok(r) => eprintln!("luneod: preview rule: {}", r.trim()),
        Err(e) => eprintln!("luneod: preview rule: {e}"),
    }
}

/// Title as a regex: anything but letters, digits, space and '-' matches as '.'.
fn regex_escape(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == ' ' || c == '-' { c } else { '.' }).collect()
}

fn title(app: &App, name: &str) -> String {
    let agent = app.cap.testmon.mons.iter().find(|m| m.name == name).map_or("agent", |m| m.agent.as_str());
    format!("{name} · {agent}")
}

/// Opens (or shows again) the preview of test monitor `name`.
pub fn open(app: &mut App, name: &str) {
    let geo = app.cap.testmon.mons.iter().find(|m| m.name == name).and_then(|m| m.geo);
    let aspect = geo.map_or(9.0 / 16.0, |g| g.3 as f64 / g.2.max(1) as f64);
    let size = (WIDTH, ((WIDTH as f64 * aspect).round() as u32).max(90));
    let has = app.has_surface(&role(name));
    match app.cap.preview.list.iter_mut().find(|p| p.name == name) {
        Some(p) if !p.hidden && has => return,
        Some(p) => p.hidden = false,
        None => app.cap.preview.list.push(Preview {
            name: name.to_string(),
            stream: None,
            frame: None,
            key: key_of(name),
            uploaded: None,
            hidden: false,
            frames: 0,
        }),
    }
    let title = title(app, name);
    let slot = name.rsplit('-').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(1).saturating_sub(1);
    rule(app, &title, size, slot);
    let spec = Spec {
        layer: Layer::Top,
        anchor: Anchor::empty(),
        size,
        margin: [0; 4],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: APP_ID,
        output: None,
        tiny: false,
    };
    app.place(role(name), spec);
    app.set_title(&role(name), &title);
    start_stream(app, name);
}

fn start_stream(app: &mut App, name: &str) {
    start_stream_try(app, name, 0);
}

/// A new headless output reaches luneod's registry a moment after Hyprland made it: retries
/// for up to 3 s.
fn start_stream_try(app: &mut App, name: &str, tries: u32) {
    if !app.cap.preview.list.iter().any(|p| p.name == name && p.stream.is_none() && !p.hidden) {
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
    p.uploaded = None;
    p.frames += 1;
    if app.is_mapped(&role(name)) {
        redraw(app, &role(name));
    }
}

/// Removes the preview (its test monitor is gone).
pub fn close(app: &mut App, name: &str) {
    stop_stream(app, name);
    let r = role(name);
    if let Some(i) = app.cap.preview.list.iter().position(|p| p.name == name) {
        let p = app.cap.preview.list.remove(i);
        if let Some((w, h)) = p.uploaded {
            app.drop_image((p.key, w, h));
        }
    }
    app.destroy(&r);
    super::control::previews_changed(app);
}

/// The user closed the window: hide it until the pill shows it again.
pub fn closed(app: &mut App, name: &str) {
    stop_stream(app, name);
    if let Some(p) = app.cap.preview.list.iter_mut().find(|p| p.name == name) {
        p.hidden = true;
        p.frame = None;
        if let Some((w, h)) = p.uploaded.take() {
            let k = p.key;
            app.drop_image((k, w, h));
        }
    }
    super::control::previews_changed(app);
}

/// Whether some preview is hidden (the pill offers it).
pub fn any_hidden(app: &App) -> bool {
    app.cap.preview.list.iter().any(|p| p.hidden)
}

/// Shows every hidden preview again.
pub fn show_hidden(app: &mut App) {
    let names: Vec<String> = app.cap.preview.list.iter().filter(|p| p.hidden).map(|p| p.name.clone()).collect();
    for n in names {
        open(app, &n);
    }
    super::control::previews_changed(app);
}

/// Paints a preview: the latest frame fitted into the window, letterboxed.
pub fn redraw(app: &mut App, r: &Role) {
    let Role::Preview(name) = r else { return };
    let Some((pw, ph)) = app.surface_px(r) else { return };
    let Some(p) = app.cap.preview.list.iter_mut().find(|p| &p.name == name) else { return };
    let key = p.key;
    let mut img = None;
    if let Some(f) = &p.frame {
        // Fitted into the window, letterboxed; larger than the source too (interpolated).
        let s = (pw as f64 / f.w as f64).min(ph as f64 / f.h as f64);
        let want = (((f.w as f64 * s).round() as u32).clamp(1, pw), ((f.h as f64 * s).round() as u32).clamp(1, ph));
        if p.uploaded != Some(want) {
            let small = resample(f, want.0, want.1);
            let old = p.uploaded.replace((small.w, small.h));
            let sz = (small.w, small.h);
            if let Some((w, h)) = old {
                app.drop_image((key, w, h));
            }
            app.put_image((key, sz.0, sz.1), small.px);
            app.pin_image((key, sz.0, sz.1));
            img = Some(sz);
        } else {
            img = p.uploaded;
        }
    }
    let t = app.theme;
    let waiting = img.is_none();
    app.present(r, move |_, c, w, h| {
        c.rrect(0.0, 0.0, w, h, 0.0, t.surface);
        if let Some((iw, ih)) = img {
            // Logical size whose physical size is exactly the uploaded one.
            let s = c.scale();
            let (bw, bh) = (iw as f32 / s, ih as f32 / s);
            c.image(((w - bw) / 2.0).floor(), ((h - bh) / 2.0).floor(), bw, bh, 0.0, key);
        } else if waiting {
            let f = luneo_render::Font { family: t.font_ui, size: t.fs_small, weight: 400 };
            c.text(t.pad, h / 2.0, "waiting for the test monitor…", f, t.muted);
        }
        Hits::default()
    });
}

pub fn state(app: &App, name: &str) -> Json {
    match app.cap.preview.list.iter().find(|p| p.name == name) {
        Some(p) => json!({ "shown": !p.hidden, "streaming": p.stream.is_some(), "frames": p.frames }),
        None => Json::Null,
    }
}
