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
    /// A monitor seen through Hyprland's cursor zoom: (factor, logical x, y of the view's top
    /// left corner on the monitor); NaN corners: a free camera, position unknown.
    pub zoom: Option<(f64, f64, f64)>,
    /// Long edge of the picture handed out (None: the setting `image_px`).
    pub edge: Option<u32>,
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
    /// What it covers (B-187).
    pub scope: crate::ai::scope::Scope,
    /// The agent's process (Claude Code's pid), for the agents column.
    pub pid: Option<i32>,
}

impl Grant {
    /// Whether the agent sees or acts on the user's monitors: the pill names it. A test monitor
    /// agent shows only in the panel's agents column (B-187).
    pub fn on_user_screens(&self) -> bool {
        self.scope != crate::ai::scope::Scope::TestMonitor
    }
}

#[derive(Default)]
pub struct Agent {
    imgs: Vec<(u64, Img)>,
    next: u64,
    /// MCP client → grant.
    pub grants: HashMap<u64, Grant>,
    /// Connections whose control the user stopped (kill switch, pill): never asked again.
    pub revoked: HashSet<u64>,
    /// The current screen:capture call hides the pointer (`cursor: false`).
    no_cursor: bool,
    /// Connections whose next reply tells that the user just granted control.
    pub just_granted: HashSet<u64>,
    /// Contact sheets running or waiting to be collected.
    pub sheets: super::watch::Jobs,
    /// Steps of running sequences waiting for their reply (request id → sequence).
    pub hooks: HashMap<u64, crate::ai::seq::Hook>,
    pub hook_seq: u64,
    /// Window addresses kept by sequence steps with `as`, per connection: later sequences of the
    /// same connection use them too (Take 10 #91).
    pub seq_vars: HashMap<u64, HashMap<String, String>>,
    /// `mcp.call` requests (client, id) whose reply comes later.
    pub deferred: HashSet<(u64, u64)>,
    /// The MCP request being handled right now: a deferred reply can come before `mcp.call`
    /// returns (a test monitor's ready keyboard); `.1` says it did.
    pub calling: Option<((u64, u64), bool)>,
    /// Deferred requests the client cancelled: their waits and sequences stop at the next check.
    pub cancelled: HashSet<(u64, u64)>,
    /// Hook id of a running sequence step → the sequence's request id.
    pub hook_parent: HashMap<u64, u64>,
    /// What each MCP client last heard of the windows (replies report changes since).
    pub seen: HashMap<u64, crate::ai::mcp::Seen>,
    /// Grants the user remembered (B-187).
    pub remembered: crate::ai::remember::List,
    /// Calls the user allowed after Not now (B-215): the connection's next identical call passes.
    pub permits: Vec<(u64, luneo_proto::Call)>,
    /// Project and reason a connection gave with access:request (B-215).
    pub purpose: HashMap<u64, (String, String)>,
}

impl Agent {
    /// Whether request `req` of `client` was cancelled: itself, or the sequence it is a step of.
    pub fn is_cancelled(&self, client: u64, req: u64) -> bool {
        self.cancelled.contains(&(client, req))
            || self.hook_parent.get(&req).is_some_and(|parent| self.cancelled.contains(&(client, *parent)))
    }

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

    pub fn grant(&mut self, client: u64, agent: String, scope: crate::ai::scope::Scope, pid: Option<i32>) {
        self.grants.insert(client, Grant { last: Instant::now(), agent, scope, pid });
    }

    /// Names of the agents the pill shows (sorted, once each).
    pub fn visible_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.grants.values().filter(|g| g.on_user_screens()).map(|g| g.agent.as_str()).collect();
        names.sort();
        names.dedup();
        names
    }

    /// The live grant of the agent process `pid` (a session in the agents column).
    pub fn of_pid(&self, pid: i64) -> Option<&Grant> {
        self.grants.values().find(|g| g.pid.is_some_and(|p| p as i64 == pid) && g.last.elapsed() < GRANT_IDLE)
    }

    /// The scope of a live grant (refreshes its idle time like [`Agent::granted`]).
    pub fn scope(&mut self, client: u64) -> Option<crate::ai::scope::Scope> {
        if self.granted(client) { self.grants.get(&client).map(|g| g.scope.clone()) } else { None }
    }

    pub fn client_gone(&mut self, client: u64) {
        self.grants.remove(&client);
        self.revoked.remove(&client);
        self.sheets.client_gone(client);
        self.deferred.retain(|(c, _)| *c != client);
        self.seen.remove(&client);
        self.cancelled.retain(|(c, _)| *c != client);
        self.permits.retain(|(c, _)| *c != client);
        self.purpose.remove(&client);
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
    resample(s, ((s.w as f64 * f).round() as u32).max(1), ((s.h as f64 * f).round() as u32).max(1))
}

/// Per output pixel: first source index and its weights. Shrinking weighs each source pixel by
/// the share of it the output pixel covers (area average); enlarging interpolates linearly.
fn taps(src: u32, dst: u32) -> Vec<(u32, Vec<f32>)> {
    let r = src as f64 / dst as f64;
    (0..dst)
        .map(|i| {
            if r >= 1.0 {
                let (a, b) = (i as f64 * r, ((i + 1) as f64 * r).min(src as f64));
                let first = a.floor() as u32;
                let last = (b.ceil() as u32).min(src).max(first + 1);
                let w = (first..last).map(|k| ((b.min(k as f64 + 1.0) - a.max(k as f64)) / r).max(0.0) as f32).collect();
                (first, w)
            } else {
                let c = ((i as f64 + 0.5) * r - 0.5).clamp(0.0, (src - 1) as f64);
                let first = (c.floor() as u32).min(src.saturating_sub(2));
                let t = (c - first as f64) as f32;
                if src == 1 { (0, vec![1.0]) } else { (first, vec![1.0 - t, t]) }
            }
        })
        .collect()
}

/// Scales an image to `w`x`h` (separable: rows first, then columns; alpha becomes opaque).
pub fn resample(s: &Shot, w: u32, h: u32) -> Shot {
    let (w, h) = (w.max(1), h.max(1));
    if (w, h) == (s.w, s.h) {
        return Shot { w, h, px: s.px.clone() };
    }
    let (tx, ty) = (taps(s.w, w), taps(s.h, h));
    // Rows: s.h x w, three channels.
    let mut mid = vec![0f32; (s.h * w * 3) as usize];
    for y in 0..s.h as usize {
        let row = &s.px[y * s.w as usize * 4..(y + 1) * s.w as usize * 4];
        for (x, (first, ws)) in tx.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let i = (*first as usize + k) * 4;
                acc[0] += row[i] as f32 * wt;
                acc[1] += row[i + 1] as f32 * wt;
                acc[2] += row[i + 2] as f32 * wt;
            }
            let o = (y * w as usize + x) * 3;
            mid[o..o + 3].copy_from_slice(&acc);
        }
    }
    let mut px = vec![255u8; (w * h * 4) as usize];
    for (y, (first, ws)) in ty.iter().enumerate() {
        for x in 0..w as usize {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let i = ((*first as usize + k) * w as usize + x) * 3;
                acc[0] += mid[i] * wt;
                acc[1] += mid[i + 1] * wt;
                acc[2] += mid[i + 2] * wt;
            }
            let o = (y * w as usize + x) * 4;
            for c in 0..3 {
                px[o + c] = acc[c].round().clamp(0.0, 255.0) as u8;
            }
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
pub const SAVE: &str = "screen_save";
pub const COMPARE: &str = "screen_compare";
pub const ANNOTATE: &str = "image_annotate";

pub fn is_tool(name: &str) -> bool {
    matches!(name, CAPTURE | ZOOM | OCR | SAVE | COMPARE | ANNOTATE)
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": CAPTURE,
            "description": "Take a screenshot and look at it. target: \"monitor\" (default: the focused one, or `output`), \"all\" (one image per monitor), \"window\" (by `window` address from desktop_state, also on hidden workspaces, where it may be stale) or \"region\" (x, y, w, h in global layout coordinates). Returns a JPEG (long edge `max_px`, default the user's setting, at most 1568: smaller costs fewer tokens) and an image id for screen_zoom / screen_ocr / screen_save / screen_compare. save: true (or `file`, an absolute .png path) also writes the lossless full-resolution PNG (default folder ~/Pictures/Screenshots, name agent-…).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "enum": ["monitor", "all", "window", "region"] },
                    "output": { "type": "string" },
                    "save": { "type": "boolean" },
                    "file": { "type": "string" },
                    "cursor": { "type": "boolean", "description": "false: without the mouse pointer (default: with it)" },
                    "max_px": { "type": "integer", "minimum": 256, "maximum": 1568 },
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
            "description": "Read the text on screen (local OCR, English + German): of an image id (optionally a part x, y, w, h in its pixels), else live of `window` (address; x, y, w, h: a part in logical pixels relative to it) or of a monitor (`output`, default the focused one; x, y, w, h: a part in global logical layout coordinates, the monitor holding it when no output is given).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image": { "type": "integer" },
                    "output": { "type": "string" },
                    "window": { "type": "string" },
                    "x": { "type": "number" }, "y": { "type": "number" }, "w": { "type": "number" }, "h": { "type": "number" }
                }
            }
        }),
        json!({
            "name": SAVE,
            "description": "Write an image (id from screen_capture, screen_zoom, screen_wait …) as a lossless full-resolution PNG: `file` (absolute .png path) or by default ~/Pictures/Screenshots/agent-….png. Returns the path.",
            "inputSchema": {
                "type": "object",
                "properties": { "image": { "type": "integer" }, "file": { "type": "string" } },
                "required": ["image"]
            }
        }),
        json!({
            "name": COMPARE,
            "description": "Compare a screenshot with a reference picture pixel by pixel: `image` (id) or `file` (PNG) against `reference` (PNG path) or `reference_image` (id); same size needed. fuzz: allowed difference per colour channel in percent (default 8, like ImageMagick -fuzz). Returns the share of differing pixels and writes a difference image (reference greyed, differences red) next to the compared file as …-diff.png (an image id is saved first), shown as a picture.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image": { "type": "integer" },
                    "file": { "type": "string" },
                    "reference": { "type": "string" },
                    "reference_image": { "type": "integer" },
                    "fuzz": { "type": "number" }
                }
            }
        }),
        json!({
            "name": ANNOTATE,
            "description": "Draw annotations onto a picture (to show the user something): `image` (id; coordinates in the pixels of the image you were shown) or `file` (PNG/JPEG; coordinates in file pixels). objects: list of {\"type\": \"arrow\", \"from\": [x, y], \"to\": [x, y]} (head at `to`), {\"type\": \"rect\", \"rect\": [x, y, w, h]}, {\"type\": \"pen\", \"points\": [[x, y], …]}, {\"type\": \"text\", \"at\": [x, y] (top left), \"text\": \"…\"}, {\"type\": \"number\", \"at\": [x, y] (centre), \"n\": 1 (default: next)}, {\"type\": \"pixelate\", \"rect\": [x, y, w, h]} (unreadable blocks), {\"type\": \"highlight\", \"from\": [x, y], \"to\": [x, y]}; each with optional color (accent, red (default), yellow, green, blue, white, black or #rrggbb) and width (s, m (default), l or pixels). crop: [x, y, w, h] keeps only that part. Writes a PNG (`out`, an absolute .png path; default ~/Pictures/Screenshots/agent-annotated-….png) and returns it as a picture. open: true also opens it in the user's annotation editor with the objects still editable (Enter there saves over `out` and copies it; the editor is a window, so close luneo's panel first or it stays hidden behind it).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "image": { "type": "integer" },
                    "file": { "type": "string" },
                    "objects": { "type": "array", "items": { "type": "object" } },
                    "crop": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 },
                    "out": { "type": "string" },
                    "open": { "type": "boolean" }
                },
                "required": ["objects"]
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
    save: Option<bool>,
    file: Option<String>,
    cursor: Option<bool>,
    max_px: Option<u32>,
    reference: Option<String>,
    reference_image: Option<u64>,
    fuzz: Option<f64>,
    objects: Option<Json>,
    crop: Option<Json>,
    out: Option<String>,
    open: Option<bool>,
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
    let mut a: Args = match serde_json::from_value(if args.is_null() { json!({}) } else { args }) {
        Ok(a) => a,
        Err(e) => return reply(app, Err(e.to_string())),
    };
    // A window on a test monitor (B-194) fills it: its picture is the monitor's.
    if let Some(t) = a.window.as_deref().and_then(|w| app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == w)) {
        a.output = Some(t.output.clone());
        a.window = None;
        if a.target.as_deref() == Some("window") {
            a.target = Some("monitor".into());
        }
    }
    if let Some(why) = super::control::blocked(app, false) {
        return reply(app, Err(format!("not shown: {why}")));
    }
    match tool {
        CAPTURE if a.save == Some(true) || a.file.is_some() => {
            let file = a.file.clone();
            let reply = Box::new(move |app: &mut App, r: Result<(String, Vec<String>), String>| match r {
                Ok((t, imgs)) => {
                    // "all" hands out several images: save each of this call's.
                    let n = imgs.len().max(1);
                    let ids: Vec<u64> = app.cap.agent.imgs.iter().rev().take(n).map(|(i, _)| *i).collect();
                    let mut notes = Vec::new();
                    for (k, id) in ids.iter().rev().enumerate() {
                        let f = file.as_ref().map(|f| if n > 1 { f.replace(".png", &format!("-{}.png", k + 1)) } else { f.clone() });
                        match save_image(app, *id, f.as_deref()) {
                            Ok(p) => notes.push(format!("image {id} saved as {}", p.display())),
                            Err(e) => notes.push(format!("image {id} not saved: {e}")),
                        }
                    }
                    reply(app, Ok((format!("{t}\n{}", notes.join("\n")), imgs)))
                }
                Err(e) => reply(app, Err(e)),
            });
            capture(app, a, reply)
        }
        CAPTURE => capture(app, a, reply),
        ZOOM => zoom(app, a, reply),
        OCR => ocr(app, a, reply),
        SAVE => {
            let Some(id) = a.image else { return reply(app, Err("image id missing".into())) };
            let r = save_image(app, id, a.file.as_deref()).map(|p| (format!("image {id} saved as {}", p.display()), Vec::new()));
            reply(app, r)
        }
        COMPARE => compare(app, a, reply),
        ANNOTATE => annotate(app, a, reply),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}

fn capture(app: &mut App, a: Args, reply: Reply) {
    app.cap.agent.no_cursor = a.cursor == Some(false);
    let target = a.target.clone().unwrap_or_else(|| if a.window.is_some() { "window".into() } else { "monitor".into() });
    let outs = super::outputs(app);
    match target.as_str() {
        "monitor" => {
            let name = a.output.clone().or_else(|| super::focused_output(app));
            // luneo-wm's virtual test outputs lie outside the screen layout.
            let Some(o) = name.and_then(|n| super::output_named(app, &n)) else {
                return reply(app, Err("no such output".into()));
            };
            let what = format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale);
            let map = Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale, zoom: None, edge: a.max_px };
            grab_one(app, Source::Output(o.name), None, what, map, reply);
        }
        "all" => {
            // The user's monitors (B-039); an agent's test monitor is taken by its name.
            let outs = super::user_outputs(app);
            let n = outs.len();
            if n == 0 {
                return reply(app, Err("no outputs".into()));
            }
            let acc = std::rc::Rc::new(std::cell::RefCell::new((Vec::<String>::new(), Vec::<String>::new(), n, Some(reply))));
            for o in outs {
                let what = format!("monitor {} at {},{} ({}x{} logical, scale {})", o.name, o.x, o.y, o.w, o.h, o.scale);
                let acc = acc.clone();
                let map = Map { src: Src::Output(o.name.clone()), off: (0.0, 0.0), scale: o.scale, zoom: None, edge: a.max_px };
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
            let cl = super::wmlayout::clients(app);
            let Some(c) = cl.into_iter().find(|c| c.address == addr) else {
                return reply(app, Err(format!("no window {addr}")));
            };
            let visible = super::wmlayout::shown(app, &c);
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
            let map = Map { src: Src::Window(c.address.clone()), off: (0.0, 0.0), scale: -lw, zoom: None, edge: a.max_px };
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
            let map = Map { src: Src::Output(o.name.clone()), off: (r.0 as f64, r.1 as f64), scale: o.scale, zoom: None, edge: a.max_px };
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
    let cursor = !app.cap.agent.no_cursor;
    let go = move |app: &mut App| {
        wl::grab(
            app,
            src,
            cursor,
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
    // luneo-wm zoomed: the view follows the pointer, so the mapping needs where it is now, not an
    // old answer (wmc::pointer::fresh).
    if let Src::Output(n) = &map.src
        && !super::testmon::is_test(n)
        && crate::wmc::zoom(&app.core.wm) > 1.001
    {
        let n = n.clone();
        return crate::wmc::pointer::fresh(app, crate::wmc::pointer::FRESH_BUDGET, move |app, p| {
            let view = crate::desktop::zoom_view(app, &n, p.as_ref());
            mapped(app, s, what, map, view, reply)
        });
    }
    // Not zoomed (or a window / test output).
    mapped(app, s, what, map, None, reply)
}

/// [`hand_out`] once the zoomed view (if any) is known.
fn mapped(app: &mut App, s: Shot, what: String, mut map: Map, view: Option<(f64, f64, f64)>, reply: Reply) {
    let mut what = what;
    if let Src::Output(n) = &map.src {
        map.zoom = view;
        if let Some((z, x, y)) = map.zoom {
            what += &if x.is_nan() {
                format!("; zoomed ×{z}, but luneo-wm didn't report the pointer in time, so the view is unknown: capture again before clicking")
            } else {
                let (w, h) = super::outputs(app).iter().find(|o| &o.name == n).map_or((0.0, 0.0), |o| (o.w / z, o.h / z));
                format!("; zoomed ×{z}: the image shows the logical area {x:.0},{y:.0} {w:.0}x{h:.0} of this monitor (mouse tools account for it; the view follows the pointer)")
            };
        }
    }
    app.cap.agent.next += 1;
    let id = app.cap.agent.next;
    let edge = map.edge.unwrap_or(crate::optional::number(app, "access", "image_px").unwrap_or(1568) as u32).clamp(256, LONG_EDGE);
    let path = dir().join(format!("{id}.png"));
    let p2 = path.clone();
    background(
        app,
        "luneo-agent",
        move || -> Result<(Vec<u8>, (u32, u32), (u32, u32)), String> {
            std::fs::create_dir_all(dir()).map_err(|e| e.to_string())?;
            std::fs::write(&p2, png(&s)?).map_err(|e| e.to_string())?;
            let small = fit(&s, edge);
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
                    "image {id}: {what}. Shown at {}x{} px; full resolution {}x{} px (1 image px = {f:.2} screen px). screen:zoom with image {id} and x, y, w, h in this image's pixels looks closer; mouse tools take x, y in this image's pixels.",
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
    // A closer look gets the full setting, also of a small overview picture.
    map.edge = None;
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
    let langs = crate::capture::out::ocr_languages(app);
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
    // A part of a live window or monitor: x, y, w, h relative to the window (logical), else in
    // global logical layout coordinates (the monitor holding the part when no output is given).
    let rect = a.rect();
    let outs = super::outputs(app);
    let (src, origin, logical_w) = match (&a.window, &a.output) {
        (Some(w), _) => {
            let c = super::wmlayout::clients(app).into_iter().find(|c| &c.address == w);
            match window_source(app, w) {
                Ok(s) => (s, (0.0, 0.0), c.map_or(0.0, |c| c.size.0 as f64)),
                Err(e) => return done(app, Err(e)),
            }
        }
        (None, out) => {
            let name = out.clone().or_else(|| rect.and_then(|(x, y, w, h)| outs.iter().find(|o| o.contains(x + w / 2.0, y + h / 2.0)).map(|o| o.name.clone()))).or_else(|| super::focused_output(app));
            let Some(o) = name.and_then(|n| outs.iter().find(|o| o.name == n)) else { return done(app, Err("no output".into())) };
            (Source::Output(o.name.clone()), (o.x, o.y), o.w)
        }
    };
    wl::grab(
        app,
        src,
        false,
        Box::new(move |app: &mut App, r| match r {
            Ok(s) => {
                let s = match rect {
                    Some((x, y, w, h)) if logical_w > 0.0 => {
                        let f = s.w as f64 / logical_w;
                        let px = |v: f64| (v * f).round().max(0.0) as u32;
                        super::crop_shot(&s, (px(x - origin.0), px(y - origin.1), px(w).max(1), px(h).max(1)))
                    }
                    _ => s,
                };
                background(app, "luneo-ocr", move || tesseract(&s, &langs), done)
            }
            Err(e) => done(app, Err(e)),
        }),
    );
}

/// The capture source of a window by address.
fn window_source(app: &App, addr: &str) -> Result<Source, String> {
    // A test monitor's window fills it (B-194).
    if let Some(t) = app.core.wm.test_windows.iter().find(|t| crate::wmc::addr(t.id) == addr) {
        return Ok(Source::Output(t.output.clone()));
    }
    let c = super::wmlayout::clients(app).into_iter().find(|c| c.address == addr).ok_or_else(|| format!("no window {addr}"))?;
    Ok(Source::Window(c.stable_id))
}

/// Where an agent's PNG goes: `file` (absolute, .png, `~` expanded) or the screenshot folder.
fn png_target(app: &App, id: u64, file: Option<&str>) -> Result<PathBuf, String> {
    match file {
        Some(f) => {
            let p = PathBuf::from(super::expand_home(f));
            if !p.is_absolute() {
                return Err(format!("file {f}: needs an absolute path"));
            }
            if p.extension().and_then(|e| e.to_str()).is_none_or(|e| !e.eq_ignore_ascii_case("png")) {
                return Err(format!("file {f}: must end in .png"));
            }
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            Ok(p)
        }
        None => {
            let d = super::out::shot_dir(app);
            std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
            Ok(d.join(format!("agent-{}-{id}.png", super::out::stamp())))
        }
    }
}

/// Copies an image's full-resolution PNG out of the runtime dir.
fn save_image(app: &App, id: u64, file: Option<&str>) -> Result<PathBuf, String> {
    let img = image(app, id)?;
    let to = png_target(app, id, file)?;
    std::fs::copy(&img.path, &to).map_err(|e| format!("{}: {e}", to.display()))?;
    Ok(to)
}

/// `name.png` → `name-diff.png` next to it.
fn diff_path(p: &std::path::Path) -> PathBuf {
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
    p.with_file_name(format!("{stem}-diff.png"))
}

/// Pixels differing by more than `fuzz` (0..255) in any channel, the largest difference and
/// the difference picture (reference greyed and dimmed, differing pixels red).
pub fn diff_images(a: &Shot, b: &Shot, fuzz: u8) -> (u64, u8, Shot) {
    let mut px = vec![0u8; a.px.len()];
    let (mut n, mut max) = (0u64, 0u8);
    for ((o, p), q) in px.chunks_exact_mut(4).zip(a.px.chunks_exact(4)).zip(b.px.chunks_exact(4)) {
        let d = (0..3).map(|k| p[k].abs_diff(q[k])).max().unwrap_or(0);
        max = max.max(d);
        if d > fuzz {
            n += 1;
            o.copy_from_slice(&[255, 0, 0, 255]);
        } else {
            let g = ((q[0] as u32 * 3 + q[1] as u32 * 6 + q[2] as u32) / 10 / 3 + 40) as u8;
            o.copy_from_slice(&[g, g, g, 255]);
        }
    }
    (n, max, Shot { w: a.w, h: a.h, px })
}

fn compare(app: &mut App, a: Args, reply: Reply) {
    // The compared picture: a file, or an image id (saved first, so the diff has a place).
    let actual = match (&a.file, a.image) {
        (Some(f), None) => PathBuf::from(super::expand_home(f)),
        (None, Some(id)) => match save_image(app, id, None) {
            Ok(p) => p,
            Err(e) => return reply(app, Err(e)),
        },
        _ => return reply(app, Err("give exactly one of image, file".into())),
    };
    let reference = match (&a.reference, a.reference_image) {
        (Some(f), None) => PathBuf::from(super::expand_home(f)),
        (None, Some(id)) => match image(app, id) {
            Ok(i) => i.path,
            Err(e) => return reply(app, Err(e)),
        },
        _ => return reply(app, Err("give exactly one of reference, reference_image".into())),
    };
    let fuzz = (a.fuzz.unwrap_or(8.0).clamp(0.0, 100.0) / 100.0 * 255.0).round() as u8;
    let out = diff_path(&actual);
    background(
        app,
        "luneo-agent",
        move || -> Result<(String, Vec<u8>), String> {
            let x = load_png(&actual)?;
            let r = load_png(&reference)?;
            if (x.w, x.h) != (r.w, r.h) {
                return Err(format!(
                    "sizes differ: {} is {}x{}, {} is {}x{}",
                    actual.display(),
                    x.w,
                    x.h,
                    reference.display(),
                    r.w,
                    r.h
                ));
            }
            let (n, max, d) = diff_images(&x, &r, fuzz);
            std::fs::write(&out, png(&d)?).map_err(|e| format!("{}: {e}", out.display()))?;
            let total = x.w as u64 * x.h as u64;
            let text = format!(
                "{} of {total} pixels differ ({:.3} %) beyond fuzz {:.0} %; largest channel difference {max}/255 ({}x{} px). Compared {} with {}; difference image {} (red = different).",
                n,
                n as f64 * 100.0 / total.max(1) as f64,
                fuzz as f64 / 2.55,
                x.w,
                x.h,
                actual.display(),
                reference.display(),
                out.display()
            );
            Ok((text, jpeg(&fit(&d, LONG_EDGE))?))
        },
        move |app: &mut App, r| match r {
            Ok((t, jpg)) => reply(app, Ok((t, vec![base64(&jpg)]))),
            Err(e) => reply(app, Err(e)),
        },
    );
}

/// Scales every coordinate of an annotation document (shown image → full resolution).
fn scale_doc(v: &mut Json, f: f64) {
    let scale = |x: &mut Json| {
        if let Some(n) = x.as_f64() {
            *x = json!(n * f);
        }
    };
    let scale_pt = |p: &mut Json| p.as_array_mut().into_iter().flatten().for_each(scale);
    if let Some(c) = v.get_mut("crop") {
        scale_pt(c);
    }
    for o in v.get_mut("objects").and_then(|o| o.as_array_mut()).into_iter().flatten() {
        for k in ["from", "to", "at", "rect"] {
            if let Some(p) = o.get_mut(k) {
                scale_pt(p);
            }
        }
        if let Some(ps) = o.get_mut("points").and_then(|p| p.as_array_mut()) {
            ps.iter_mut().for_each(scale_pt);
        }
        if let Some(w) = o.get_mut("width") {
            scale(w);
        }
    }
}

fn annotate(app: &mut App, a: Args, reply: Reply) {
    let (src, factor) = match (&a.file, a.image) {
        (Some(f), None) => (PathBuf::from(super::expand_home(f)), 1.0),
        (None, Some(id)) => match image(app, id) {
            Ok(i) => (i.path.clone(), i.full.0 as f64 / i.shown.0.max(1) as f64),
            Err(e) => return reply(app, Err(e)),
        },
        _ => return reply(app, Err("give exactly one of image, file".into())),
    };
    let Some(objects) = a.objects.clone().filter(|o| o.is_array()) else {
        return reply(app, Err("objects: a list is needed".into()));
    };
    let out = match &a.out {
        Some(f) => match png_target(app, 0, Some(f)) {
            Ok(p) => p,
            Err(e) => return reply(app, Err(e)),
        },
        None => {
            let d = super::out::shot_dir(app);
            if let Err(e) = std::fs::create_dir_all(&d) {
                return reply(app, Err(format!("{}: {e}", d.display())));
            }
            let base = format!("agent-annotated-{}", super::out::stamp());
            (1..)
                .map(|i| d.join(if i == 1 { format!("{base}.png") } else { format!("{base}-{i}.png") }))
                .find(|p| !p.exists())
                .expect("a free name")
        }
    };
    let mut doc = json!({ "objects": objects });
    if let Some(c) = &a.crop {
        doc["crop"] = c.clone();
    }
    if factor != 1.0 {
        scale_doc(&mut doc, factor);
    }
    let theme = super::edit::theme(app);
    let open = a.open.unwrap_or(false);
    let (src2, out2, doc2) = (src.clone(), out.clone(), doc.clone());
    background(
        app,
        "luneo-agent",
        move || -> Result<(u32, u32, Vec<u8>), String> {
            super::edit::annotate(&src2, &doc2, &out2, theme)?;
            let s = load_png(&out2)?;
            Ok((s.w, s.h, jpeg(&fit(&s, LONG_EDGE))?))
        },
        move |app: &mut App, r| match r {
            Ok((w, h, jpg)) => {
                let mut text = format!("annotated image {} ({w}x{h} px)", out.display());
                if open {
                    match super::edit::open(app, &src, Some(out.clone()), Some(doc)) {
                        Ok(_) => text.push_str("; opened in the user's editor"),
                        Err(e) => text.push_str(&format!("; editor not opened: {e}")),
                    }
                }
                reply(app, Ok((text, vec![base64(&jpg)])))
            }
            Err(e) => reply(app, Err(e)),
        },
    );
}

/// State for introspection.
pub fn state(app: &App) -> Json {
    let a = &app.cap.agent;
    json!({
        "images": a.imgs.iter().map(|(i, m)| json!({ "id": i, "full": m.full, "shown": m.shown })).collect::<Vec<_>>(),
        "grants": a.grants.values().map(|g| json!({ "agent": g.agent, "scope": g.scope.name(), "idle_s": g.last.elapsed().as_secs() })).collect::<Vec<_>>(),
        "remembered": a.remembered.entries().iter().map(|e| json!({ "name": e.name, "scope": e.scope })).collect::<Vec<_>>(),
        "revoked": a.revoked.len(),
    })
}

/// Removes images left from an earlier run.
pub fn clean() {
    let _ = std::fs::remove_dir_all(dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_counts_pixels_beyond_fuzz() {
        let a = Shot { w: 2, h: 1, px: vec![10, 10, 10, 255, 200, 0, 0, 255] };
        let b = Shot { w: 2, h: 1, px: vec![12, 10, 10, 255, 0, 0, 0, 255] };
        let (n, max, d) = diff_images(&a, &b, 20);
        assert_eq!((n, max), (1, 200));
        assert_eq!(&d.px[4..8], &[255, 0, 0, 255]);
        assert_ne!(&d.px[0..4], &[255, 0, 0, 255]);
    }
}

#[cfg(test)]
mod resample_tests {
    use super::*;

    fn img(w: u32, h: u32, f: impl Fn(u32, u32) -> u8) -> Shot {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                px.extend_from_slice(&[v, v, v, 255]);
            }
        }
        Shot { w, h, px }
    }

    #[test]
    fn flat_stays_flat() {
        let s = img(1920, 1080, |_, _| 77);
        for (w, h) in [(600, 338), (1280, 720), (2400, 1350), (7, 3)] {
            let r = resample(&s, w, h);
            assert_eq!((r.w, r.h), (w, h));
            assert!(r.px.chunks(4).all(|p| p == [77, 77, 77, 255]), "{w}x{h}");
        }
    }

    #[test]
    fn shrink_keeps_mean() {
        // Vertical stripes 1 px wide, 4x down: area weights give the exact mean grey.
        let s = img(1920, 10, |x, _| if x % 2 == 0 { 0 } else { 200 });
        let r = resample(&s, 480, 10);
        assert!(r.px.chunks(4).all(|p| p[0] == 100), "{:?}", &r.px[..40]);
    }
}
