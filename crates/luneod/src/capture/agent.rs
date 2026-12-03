//! Screen images for agents (M8e): `screen_capture`, `screen_zoom`, `screen_ocr` over MCP.
//!
//! Agents get a JPEG with the long edge ≤ [`LONG_EDGE`] plus an image id; the full-resolution
//! PNG stays in `$XDG_RUNTIME_DIR/luneo-agent/` (no memory held) for `screen_zoom`, which crops
//! it at full resolution. Every image remembers where its pixels came from ([`Map`]), so input
//! tools (M8f, `control.rs`) can take coordinates in image pixels. External agents need a grant
//! per MCP connection (asked in the palette, covers seeing and controlling, valid until the
//! connection ends or [`GRANT_IDLE`] unused); the palette's own AI needs none.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::out::{background, load_png, png, tesseract};
use super::wl::{self, Shot, Source};
use crate::app::App;

/// Long edge of images handed to models (Claude's sweet spot; larger ones get scaled anyway).
pub const LONG_EDGE: u32 = 1568;
/// A grant ends after this long without an image call.
pub const GRANT_IDLE: Duration = Duration::from_secs(30 * 60);
/// Images kept for zooming.
const KEEP: usize = 8;

/// What an image's pixels show.
#[derive(Clone, Debug, PartialEq)]
pub enum Src {
    Output(String),
    /// Window by address.
    Window(String),
}

/// Where an image's full-resolution pixels sit on screen.
#[derive(Clone, Debug)]
pub struct Map {
    pub src: Src,
    /// Offset of the image's first full-resolution pixel in source pixels.
    pub off: (f64, f64),
    /// Source pixels per logical pixel (0: not known yet, set from the grab).
    pub scale: f64,
}

/// One image handed out: where its full-resolution pixels are and how they map.
#[derive(Clone, Debug)]
pub struct Img {
    path: PathBuf,
    /// Full-resolution size.
    pub full: (u32, u32),
    /// Size of the image the agent saw.
    pub shown: (u32, u32),
    what: String,
    pub map: Map,
}

/// A connection allowed to see and control the desktop.
#[derive(Clone, Debug)]
pub struct Grant {
    pub last: Instant,
    pub agent: String,
}

#[derive(Default)]
pub struct Agent {
    imgs: Vec<(u64, Img)>,
    next: u64,
    /// MCP client → grant.
    pub grants: HashMap<u64, Grant>,
    /// Connections whose control the user stopped (kill switch, pill): never asked again.
    pub revoked: HashSet<u64>,
}

impl Agent {
    pub fn granted(&mut self, client: u64) -> bool {
        match self.grants.get_mut(&client) {
            Some(g) if g.last.elapsed() < GRANT_IDLE => {
                g.last = Instant::now();
                true
            }
            Some(_) => {
                self.grants.remove(&client);
                false
            }
            None => false,
        }
    }

    pub fn grant(&mut self, client: u64, agent: String) {
        self.grants.insert(client, Grant { last: Instant::now(), agent });
    }

    pub fn client_gone(&mut self, client: u64) {
        self.grants.remove(&client);
        self.revoked.remove(&client);
    }

    /// Drops grants unused for [`GRANT_IDLE`]; returns the time until the next one expires.
    pub fn expire(&mut self) -> Option<Duration> {
        self.grants.retain(|_, g| g.last.elapsed() < GRANT_IDLE);
        self.grants.values().map(|g| GRANT_IDLE.saturating_sub(g.last.elapsed())).min()
    }

    /// The newest image (input tools default to its coordinates).
    pub fn last_image(&self) -> Option<u64> {
        self.imgs.last().map(|(i, _)| *i)
    }

    pub fn image(&self, id: u64) -> Option<&Img> {
        self.imgs.iter().find(|(i, _)| *i == id).map(|(_, m)| m)
    }
}

fn dir() -> PathBuf {
    let base = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(base).join("luneo-agent")
}

/// Scales a shot down so its long edge is at most `edge` (area average); unchanged if smaller.
pub fn fit(s: &Shot, edge: u32) -> Shot {
    let long = s.w.max(s.h);
    if long <= edge {
        return Shot { w: s.w, h: s.h, px: s.px.clone() };
    }
    let f = edge as f64 / long as f64;
    let (w, h) = (((s.w as f64 * f).round() as u32).max(1), ((s.h as f64 * f).round() as u32).max(1));
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let (y0, y1) = ((y as f64 / f) as u32, (((y + 1) as f64 / f).ceil() as u32).min(s.h));
        for x in 0..w {
            let (x0, x1) = ((x as f64 / f) as u32, (((x + 1) as f64 / f).ceil() as u32).min(s.w));
            let mut acc = [0u32; 3];
            let mut n = 0;
            for sy in y0..y1.max(y0 + 1) {
                for sx in x0..x1.max(x0 + 1) {
                    let i = ((sy.min(s.h - 1) * s.w + sx.min(s.w - 1)) * 4) as usize;
                    acc[0] += s.px[i] as u32;
                    acc[1] += s.px[i + 1] as u32;
                    acc[2] += s.px[i + 2] as u32;
                    n += 1;
                }
            }
            let o = ((y * w + x) * 4) as usize;
            px[o..o + 4].copy_from_slice(&[(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8, 255]);
        }
    }
    Shot { w, h, px }
}

pub fn jpeg(s: &Shot) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut out, 85);
    enc.encode(&s.px, s.w as u16, s.h as u16, jpeg_encoder::ColorType::Rgba).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Tools

pub const CAPTURE: &str = "screen_capture";
pub const ZOOM: &str = "screen_zoom";
pub const OCR: &str = "screen_ocr";

pub fn is_tool(name: &str) -> bool {
    matches!(name, CAPTURE | ZOOM | OCR)
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": CAPTURE,
            "description": "Take a screenshot and look at it. target: \"monitor\" (default: the focused one, or `output`), \"all\" (one image per monitor), \"window\" (by `window` address from read_desktop_state, also on hidden workspaces, where it may be stale) or \"region\" (x, y, w, h in global layout coordinates). Returns a JPEG (long edge ≤ 1568 px) and an image id for screen_zoom / screen_ocr.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["monitor", "all", "window", "region"] },
                    "output": { "type": "string" },
                    "window": { "type": "string" },
                    "x": { "type": "number" }, "y": { "type": "number" }, "w": { "type": "number" }, "h": { "type": "number" }
                }
            }
        }),
        json!({
            "name": ZOOM,
            "description": "Look closer at part of an image from screen_capture: x, y, w, h in that image's pixels; returns the part at full screen resolution (scaled to ≤ 1568 px) as a new image id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image": { "type": "integer" },
                    "x": { "type": "number" }, "y": { "type": "number" }, "w": { "type": "number" }, "h": { "type": "number" }
                },
                "required": ["image", "x", "y", "w", "h"]
            }
        }),
        json!({
            "name": OCR,
            "description": "Read the text on screen (local OCR, English + German): of an image id (optionally a part x, y, w, h in its pixels), or of the focused monitor when no image is given.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image": { "type": "integer" },
                    "x": { "type": "number" }, "y": { "type": "number" }, "w": { "type": "number" }, "h": { "type": "number" }
                }
            }
        }),
    ]
}

#[derive(Deserialize, Default)]
struct Args {
    target: Option<String>,
    output: Option<String>,
    window: Option<String>,
    image: Option<u64>,
    x: Option<f64>,
    y: Option<f64>,
    w: Option<f64>,
    h: Option<f64>,
}

impl Args {
    fn rect(&self) -> Option<(f64, f64, f64, f64)> {
        Some((self.x?, self.y?, self.w?, self.h?))
    }
}

/// Reply of an image tool: text plus images (base64 JPEG).
pub type Reply = Box<dyn FnOnce(&mut App, Result<(String, Vec<String>), String>)>;

/// Runs an image tool; `reply` gets the result (now or later).
pub fn call(app: &mut App, tool: &str, args: Json, reply: Reply) {
    let a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    if let Some(why) = super::control::blocked(app, false) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    match tool {
        CAPTURE => capture(app, a, reply),
        ZOOM => zoom(app, a, reply),
        OCR => ocr(app, a, reply),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

fn capture(app: &mut App, a: Args, reply: Reply) {
    let target = a.target.clone().unwrap_or_else(|| if a.window.is_some() { "window".into() } else { "monitor".into() });
    let outs = super::outputs(app);
    match target.as_str() {
        "monitor" => {
            let name = a.output.clone().or_else(|| super::focused_output(app));
            let Some(o) = name.and_then(|n| outs.iter().find(|o| o.name == n).cloned()) else {
                return reply(app, Err("no such output".into()));
            };
            let what = format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale);
            let map = Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale };
            grab_one(app, Source::Output(o.name), None, what, map, reply);
        }
        "all" => {
            let n = outs.len();
            if n == 0 {
                return reply(app, Err("no outputs".into()));
            }
            let acc = std::rc::Rc::new(std::cell::RefCell::new((Vec::<String>::new(), Vec::<String>::new(), n, Some(reply))));
            for o in outs {
                let what = format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale);
                let acc = acc.clone();
                let map = Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale };
                grab_one(
                    app,
                    Source::Output(o.name),
                    None,
                    what,
                    map,
                    Box::new(move |app: &mut App, r| {
                        let mut g = acc.borrow_mut();
                        match r {
                            Ok((t, imgs)) => {
                                g.0.push(t);
                                g.1.extend(imgs);
                            }
                            Err(e) => g.0.push(format!("error: {e}")),
                        }
                        g.2 -= 1;
                        if g.2 == 0
                            && let Some(rep) = g.3.take()
                        {
                            let (t, imgs) = (g.0.join("\n"), std::mem::take(&mut g.1));
                            drop(g);
                            rep(app, Ok((t, imgs)));
                        }
                    }),
                );
            }
        }
        "window" => {
            let Some(addr) = a.window.clone() else { return reply(app, Err("window: address missing".into())) };
            let cl = app.core.hypr.as_ref().map(|h| h.clients().unwrap_or_default()).unwrap_or_default();
            let Some(c) = cl.into_iter().find(|c| c.address == addr) else {
                return reply(app, Err(format!("no window {addr}")));
            };
            let visible = app.core.hypr.as_ref().is_some_and(|h| h.model.monitors.iter().any(|m| m.active_workspace.id == c.workspace.id));
            let what = format!(
                "window {} ({}, {:?}) at {},{} size {}x{}{}",
                c.address,
                c.class,
                c.title,
                c.at.0,
                c.at.1,
                c.size.0,
                c.size.1,
                if visible { "" } else { "; on a hidden workspace, the image may be stale" }
            );
            let lw = c.size.0 as f64;
            let map = Map { src: Src::Window(c.address.clone()), off: (0.0, 0.0), scale: -lw };
            grab_one(app, Source::Window(c.stable_id), None, what, map, reply);
        }
        "region" => {
            let Some((x, y, w, h)) = a.rect() else { return reply(app, Err("region: x, y, w, h needed".into())) };
            let Some(o) = outs.iter().find(|o| o.contains(x, y)).cloned() else {
                return reply(app, Err("region: the point x, y is on no monitor".into()));
            };
            let r = super::phys_rect(&o, x - o.x, y - o.y, x - o.x + w, y - o.y + h);
            if r.2 == 0 || r.3 == 0 {
                return reply(app, Err("region: empty".into()));
            }
            let what = format!("region {x},{y} {w}x{h} of monitor {} (scale {})", o.name, o.scale);
            let map = Map { src: Src::Output(o.name.clone()), off: (r.0 as f64, r.1 as f64), scale: o.scale };
            grab_one(app, Source::Output(o.name), Some(r), what, map, reply);
        }
        t => reply(app, Err(format!("unknown target {t:?}"))),
    }
}

/// Grabs, crops, stores the full image and replies with the fitted JPEG. A negative
/// `map.scale` is minus the source's logical width (the scale follows from the grab).
fn grab_one(app: &mut App, src: Source, crop: Option<(u32, u32, u32, u32)>, what: String, map: Map, reply: Reply) {
    // The agent's click ring would be in the picture: hide it and let the compositor catch up.
    let wait = super::control::hide_ring(app);
    let go = move |app: &mut App| {
        wl::grab(
            app,
            src,
            true,
            Box::new(move |app: &mut App, r| match r {
                Ok(s) => {
                    let mut map = map;
                    if map.scale < 0.0 {
                        map.scale = s.w as f64 / -map.scale;
                    }
                    let s = match crop {
                        Some(c) => super::crop_shot(&s, c),
                        None => s,
                    };
                    hand_out(app, s, what, map, reply);
                }
                Err(e) => reply(app, Err(e)),
            }),
        );
    };
    if wait.is_zero() {
        return go(app);
    }
    let mut go = Some(go);
    let t = app.handle().insert_source(calloop::timer::Timer::from_duration(wait), move |_, _, app: &mut App| {
        if let Some(go) = go.take() {
            go(app);
        }
        calloop::timer::TimeoutAction::Drop
    });
    if let Err(e) = t {
        eprintln!("luneod: agent capture timer: {e}");
    }
}

pub(super) fn hand_out(app: &mut App, s: Shot, what: String, map: Map, reply: Reply) {
    app.cap.agent.next += 1;
    let id = app.cap.agent.next;
    let path = dir().join(format!("{id}.png"));
    let p2 = path.clone();
    background(
        app,
        "luneo-agent",
        move || -> Result<(Vec<u8>, (u32, u32), (u32, u32)), String> {
            std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
            std::fs::write(&p2, png(&s)?).map_err(|e| e.to_string())?;
            let small = fit(&s, LONG_EDGE);
            Ok((jpeg(&small)?, (s.w, s.h), (small.w, small.h)))
        },
        move |app: &mut App, r| match r {
            Ok((jpg, full, shown)) => {
                let a = &mut app.cap.agent;
                a.imgs.push((id, Img { path, full, shown, what: what.clone(), map }));
                while a.imgs.len() > KEEP {
                    let (_, old) = a.imgs.remove(0);
                    let _ = std::fs::remove_file(old.path);
                }
                let f = full.0 as f64 / shown.0 as f64;
                let text = format!(
                    "image {id}: {what}. Shown at {}x{} px; full resolution {}x{} px (1 image px = {f:.2} screen px). screen_zoom {id} with x, y, w, h in this image's pixels looks closer; mouse tools take x, y in this image's pixels.",
                    shown.0, shown.1, full.0, full.1
                );
                reply(app, Ok((text, vec![base64(&jpg)])));
            }
            Err(e) => reply(app, Err(e)),
        },
    );
}

fn image(app: &App, id: u64) -> Result<Img, String> {
    app.cap.agent.imgs.iter().find(|(i, _)| *i == id).map(|(_, m)| m.clone()).ok_or_else(|| format!("no image {id} (only the last {KEEP} are kept)"))
}

/// A part of a stored image in its full-resolution pixels.
fn part(img: &Img, r: Option<(f64, f64, f64, f64)>) -> Option<(u32, u32, u32, u32)> {
    let (x, y, w, h) = r?;
    let f = img.full.0 as f64 / img.shown.0.max(1) as f64;
    let x0 = (x * f).round().clamp(0.0, img.full.0 as f64);
    let y0 = (y * f).round().clamp(0.0, img.full.1 as f64);
    let x1 = ((x + w) * f).round().clamp(0.0, img.full.0 as f64);
    let y1 = ((y + h) * f).round().clamp(0.0, img.full.1 as f64);
    Some((x0 as u32, y0 as u32, (x1 - x0).max(1.0) as u32, (y1 - y0).max(1.0) as u32))
}

fn zoom(app: &mut App, a: Args, reply: Reply) {
    let Some(id) = a.image else { return reply(app, Err("image id missing".into())) };
    let img = match image(app, id) {
        Ok(i) => i,
        Err(e) => return reply(app, Err(e)),
    };
    let Some(r) = part(&img, a.rect()) else { return reply(app, Err("x, y, w, h needed".into())) };
    let what = format!("part {},{} {}x{} (full-resolution px) of image {id} ({})", r.0, r.1, r.2, r.3, img.what);
    let path = img.path.clone();
    let mut map = img.map.clone();
    map.off = (map.off.0 + r.0 as f64, map.off.1 + r.1 as f64);
    background(
        app,
        "luneo-agent",
        move || load_png(&path).map(|s| super::crop_shot(&s, r)),
        move |app: &mut App, s| match s {
            Ok(s) => hand_out(app, s, what, map, reply),
            Err(e) => reply(app, Err(e)),
        },
    );
}

fn ocr(app: &mut App, a: Args, reply: Reply) {
    let langs = app.core.config.capture.ocr_languages.clone();
    let done = move |app: &mut App, r: Result<String, String>| {
        reply(app, r.map(|t| (if t.trim().is_empty() { "(no text found)".to_string() } else { t }, Vec::new())))
    };
    if let Some(id) = a.image {
        let img = match image(app, id) {
            Ok(i) => i,
            Err(e) => return done(app, Err(e)),
        };
        let r = part(&img, a.rect());
        let path = img.path.clone();
        return background(
            app,
            "luneo-ocr",
            move || {
                let s = load_png(&path)?;
                let s = match r {
                    Some(r) => super::crop_shot(&s, r),
                    None => s,
                };
                tesseract(&s, &langs)
            },
            done,
        );
    }
    let Some(name) = super::focused_output(app) else { return done(app, Err("no output".into())) };
    wl::grab(
        app,
        Source::Output(name),
        false,
        Box::new(move |app: &mut App, r| match r {
            Ok(s) => background(app, "luneo-ocr", move || tesseract(&s, &langs), done),
            Err(e) => done(app, Err(e)),
        }),
    );
}

/// State for introspection.
pub fn state(app: &App) -> Json {
    let a = &app.cap.agent;
    json!({
        "images": a.imgs.iter().map(|(i, m)| json!({ "id": i, "full": m.full, "shown": m.shown })).collect::<Vec<_>>(),
        "grants": a.grants.values().map(|g| json!({ "agent": g.agent, "idle_s": g.last.elapsed().as_secs() })).collect::<Vec<_>>(),
        "revoked": a.revoked.len(),
    })
}

/// Removes images left from an earlier run.
pub fn clean() {
    let _ = std::fs::remove_dir_all(dir());
}
