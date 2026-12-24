//! What an agent shows the user (`luneo-agents --view N --room WxH`): its questions with one Send. The window is as large
//! as its content, up to the screen; then the middle scrolls. Closing it means later: what was filled in stays in luneod.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use luneo_kit::clip::{self, Clip};
use luneo_kit::draw::{centred, fit, icon, tint, ui};
use luneo_kit::images::Fit;
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::desk::luneod as ask;
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba, marks};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::model::{ago, now_ms, wrap};

pub const APP: &str = "luneo-view";
const PAD: f32 = 18.0;
const HEAD: f32 = 62.0;
const FOOT: f32 = 104.0;
/// Between two blocks, and between the cards of a choice.
const GAP: f32 = 22.0;
const CARD_GAP: f32 = 12.0;
const ROW: f32 = 48.0;
const FIELD: f32 = 36.0;
const BTN: f32 = 30.0;
/// Width with and without pictures.
const WIDE: u32 = 880;
const SLIM: u32 = 660;
const BROWSER: &str = "Open in browser";
const BTN_LEFT: u32 = 0x110;
/// A window that came by itself takes no keys until the user, who may be typing elsewhere, has paused this long.
const PAUSE: Duration = Duration::from_millis(700);
/// How long it may take to get the keyboard for the first time.
const START: Duration = Duration::from_secs(4);
const WAIT: Option<Duration> = Some(Duration::from_secs(4));

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Block {
    Choice { question: String, options: Vec<Choice> },
    List { question: String, items: Vec<Tick> },
    Text { question: String, #[serde(default)] hint: String },
    /// One or two side by side, only to look at.
    Picture { question: String, pictures: Vec<Choice> },
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Choice {
    label: String,
    detail: String,
    image: String,
    /// What "Open in browser" opens.
    open: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Tick {
    label: String,
    detail: String,
    tag: String,
    ticked: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Asked {
    title: String,
    window: String,
    blocks: Vec<Block>,
    asked: u64,
    draft: Value,
    project: String,
    agent: String,
    label: String,
    pid: i64,
    /// The radius luneo-wm rounds windows with.
    corner: f32,
}

/// What is filled in, one per block.
enum Fill {
    Choice(Option<usize>),
    List(Vec<bool>),
    Text(Input),
    Look,
}

/// What the keyboard can be on, in the window's order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stop {
    Choice(usize),
    Item(usize, usize),
    Text(usize),
    /// The pictures of a block.
    Look(usize),
    Open(usize, usize),
    Note,
    Dismiss,
    Later,
    Send,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    On(Stop),
    Pick(usize, usize),
    Zoom(usize, usize),
    All(usize, bool),
    Session,
}

pub struct View {
    id: u64,
    room: (u32, u32),
    a: Asked,
    fill: Vec<Fill>,
    note: Input,
    stop: Stop,
    /// The keyboard is in use: it shows where it is.
    keys: bool,
    /// The picture shown large.
    zoom: Option<(usize, usize)>,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    scroll: f32,
    max: f32,
    /// Where each stop of the middle was drawn (top, bottom), without the scrolling.
    places: Vec<(Stop, f32, f32)>,
    /// The stop is to be scrolled into view.
    follow: bool,
    /// Answered, dismissed or gone: nothing is kept.
    over: bool,
    error: Option<String>,
    /// The pictures by path.
    keys_of: HashMap<String, u64>,
    clips: Vec<Clip>,
    /// The sizes in pixels.
    sizes: HashMap<String, (u32, u32)>,
    /// Nobody asked for the window: keys before this aren't meant for it.
    deaf: Option<Instant>,
}

type C = Cx<View>;

impl View {
    fn new(id: u64, room: (u32, u32), a: Asked) -> View {
        let v = &a.draft["values"];
        let fill = |(i, b): (usize, &Block)| match b {
            Block::Choice { options, .. } => Fill::Choice(v[i].as_u64().map(|n| n as usize).filter(|n| *n < options.len())),
            Block::List { items, .. } => Fill::List(items.iter().enumerate().map(|(k, x)| v[i][k].as_bool().unwrap_or(x.ticked)).collect()),
            Block::Text { .. } => Fill::Text(field(v[i].as_str(), 1000)),
            Block::Picture { .. } => Fill::Look,
        };
        let fill: Vec<Fill> = a.blocks.iter().enumerate().map(fill).collect();
        let shown = a.blocks.iter().filter_map(|b| if let Block::Picture { pictures, .. } = b { Some(pictures) } else { None }).flatten();
        let sizes = shown.filter_map(|p| Some((p.image.clone(), luneo_kit::images::probe(Path::new(&p.image))?))).collect();
        let (clips, sizes) = films(&a.blocks, sizes);
        let note = field(a.draft["note"].as_str(), 2000);
        let mut v = View {
            id, room, a, fill, note, stop: Stop::Note, keys: false, zoom: None, hits: Hits::default(), hover: None, scroll: 0.0, max: 0.0, places: Vec::new(), follow: false,
            over: false, error: None, keys_of: HashMap::new(), clips, sizes, deaf: None,
        };
        v.stop = v.stops()[0];
        v
    }

    fn stops(&self) -> Vec<Stop> {
        let mut v = Vec::new();
        for (b, f) in self.fill.iter().enumerate() {
            match f {
                Fill::Choice(_) => v.push(Stop::Choice(b)),
                Fill::List(l) => v.extend((0..l.len()).map(|i| Stop::Item(b, i))),
                Fill::Text(_) => v.push(Stop::Text(b)),
                Fill::Look => v.push(Stop::Look(b)),
            }
            v.extend(self.options(b).iter().enumerate().filter(|(_, o)| !o.open.is_empty()).map(|(i, _)| Stop::Open(b, i)));
        }
        v.extend([Stop::Note, Stop::Dismiss, Stop::Later, Stop::Send]);
        v
    }

    /// The options of a choice, or the pictures shown.
    fn options(&self, b: usize) -> &[Choice] {
        match self.a.blocks.get(b) {
            Some(Block::Choice { options: l, .. } | Block::Picture { pictures: l, .. }) => l,
            _ => &[],
        }
    }

    /// A note says enough; else every choice is made and every text written (a list may stay empty).
    fn complete(&self) -> bool {
        let done = |f: &Fill| match f {
            Fill::Choice(c) => c.is_some(),
            Fill::List(_) | Fill::Look => true,
            Fill::Text(t) => !t.text().trim().is_empty(),
        };
        !self.note.text().trim().is_empty() || self.fill.iter().all(done)
    }

    fn draft(&self) -> Value {
        let one = |f: &Fill| match f {
            Fill::Choice(c) => json!(c),
            Fill::List(l) => json!(l),
            Fill::Text(t) => json!(t.text()),
            Fill::Look => Value::Null,
        };
        json!({ "values": self.fill.iter().map(one).collect::<Vec<_>>(), "note": self.note.text() })
    }

    fn pictures(&self) -> bool {
        (0..self.a.blocks.len()).any(|b| self.options(b).iter().any(|o| !o.image.is_empty()))
    }

    fn image(&self, b: usize, i: usize) -> Option<&str> {
        self.options(b).get(i).map(|o| o.image.as_str()).filter(|p| !p.is_empty())
    }

    /// The text field the keyboard is in.
    fn input(&mut self) -> Option<&mut Input> {
        match self.stop {
            Stop::Note => Some(&mut self.note),
            Stop::Text(b) => match &mut self.fill[b] {
                Fill::Text(t) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether a key at `now` still belongs to what the user was typing when the window came.
    fn stray(&mut self, now: Instant) -> bool {
        let stray = self.deaf.is_some_and(|t| now < t);
        self.deaf = stray.then(|| now + PAUSE);
        stray
    }

    fn walk(&mut self, by: i64) {
        let l = self.stops();
        let at = l.iter().position(|s| *s == self.stop).unwrap_or(0) as i64;
        self.stop = l[(at + by).rem_euclid(l.len() as i64) as usize];
        (self.keys, self.follow) = (true, true);
    }

    fn pick(&mut self, b: usize, i: usize) {
        if let (Fill::Choice(c), Block::Choice { options, .. }) = (&mut self.fill[b], &self.a.blocks[b])
            && i < options.len()
        {
            *c = Some(i);
        }
    }

    fn tick(&mut self, b: usize, i: usize) {
        if let Fill::List(l) = &mut self.fill[b] {
            l[i] = !l[i];
        }
    }

    /// Sends (`answer`, `dismiss`) and closes the window once luneod has it.
    fn finish(&mut self, cx: &mut C, what: &'static str) {
        if what == "answer" && !self.complete() {
            return;
        }
        let (id, draft) = (self.id, self.draft());
        let run = move || ask("app.view", json!({ "app": "agents", "do": what, "view": id, "draft": draft }), WAIT);
        cx.spawn(run, |v: &mut View, cx, r| {
            match r {
                Ok(_) => {
                    v.over = true;
                    cx.quit();
                }
                Err(e) => v.error = Some(e),
            }
            cx.redraw();
        });
    }

    /// Not now: what is filled in stays.
    fn keep(&mut self) {
        if !std::mem::replace(&mut self.over, true) {
            let _ = ask("app.view", json!({ "app": "agents", "do": "draft", "view": self.id, "draft": self.draft() }), Some(Duration::from_secs(1)));
        }
    }

    fn press(&mut self, cx: &mut C, s: Stop) {
        match s {
            Stop::Item(b, i) => self.tick(b, i),
            Stop::Dismiss => self.finish(cx, "dismiss"),
            Stop::Send => self.finish(cx, "answer"),
            Stop::Later => {
                self.keep();
                cx.quit();
            }
            Stop::Open(b, i) => self.browse(cx, b, i),
            Stop::Choice(_) | Stop::Text(_) | Stop::Look(_) | Stop::Note => {}
        }
    }

    /// The page behind an option or a picture, in the browser.
    fn browse(&mut self, cx: &mut C, b: usize, i: usize) {
        let id = self.id;
        cx.spawn(move || ask("app.view", json!({ "app": "agents", "do": "open", "view": id, "block": b, "item": i }), WAIT), |v: &mut View, cx, r| {
            v.error = r.err();
            cx.redraw();
        });
    }

    fn session(&mut self, cx: &mut C) {
        let pid = self.a.pid;
        cx.spawn(move || ask("action.run", json!({ "name": "session.jump", "params": { "pid": pid } }), WAIT), |v: &mut View, cx, r| {
            v.error = r.err();
            cx.redraw();
        });
    }

    fn ring(&self, c: &mut Canvas, t: &Theme, s: Stop, r: [f32; 4], round: f32) {
        if self.keys && self.stop == s {
            c.border(r[0] - 3.0, r[1] - 3.0, r[2] + 6.0, r[3] + 6.0, round + 3.0, 2.0, t.accent);
        }
    }

    /// The blocks from `y` on, `w` wide; only laid out without `draw`. Returns where they end.
    fn blocks(&mut self, cx: &mut C, c: &mut Canvas, t: &Theme, y: f32, w: f32, focused: bool, draw: bool) -> f32 {
        let (bf, sf, qf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), ui(t, t.fs_body, true));
        let lh = (t.fs_body * 1.45).round();
        let round = t.radius.min(10.0);
        let inner = w - 2.0 * PAD;
        let (top, mut y) = (y, y);
        self.places.clear();
        let blocks = std::mem::take(&mut self.a.blocks);
        for (b, block) in blocks.iter().enumerate() {
            if b > 0 {
                y += GAP;
            }
            let (question, side) = match (block, &self.fill[b]) {
                (Block::Choice { question, .. }, _) => (question, "pick one".to_string()),
                (Block::List { question, items }, Fill::List(l)) => (question, format!("{} of {}", l.iter().filter(|x| **x).count(), items.len())),
                (Block::List { question, .. } | Block::Text { question, .. } | Block::Picture { question, .. }, _) => (question, String::new()),
            };
            // All and None stand right of the count.
            // So does the page of a picture on its own.
            let page = matches!(block, Block::Picture { pictures, .. } if pictures.len() == 1 && !pictures[0].open.is_empty());
            let links = if matches!(block, Block::List { .. }) { 84.0 } else if page { self.open_width(c, t, BROWSER) } else { 0.0 };
            // The button is taller than the line.
            let extra = if page { 5.0 } else { 0.0 };
            y += extra;
            let sw = c.measure(&side, sf);
            let lines = wrap(question, inner - sw - links - 20.0, |s| c.measure(s, qf));
            if draw {
                c.text(PAD + inner - links - sw, y + lh / 2.0, &side, sf, t.muted);
                if page {
                    self.open_button(c, t, PAD + inner, y + lh / 2.0, BROWSER, b, 0);
                } else if links > 0.0 {
                    let mut x = PAD + inner - links + 14.0;
                    for (label, all) in [("All", true), ("None", false)] {
                        let on = self.hover == Some(Hit::All(b, all));
                        let lw = c.text(x, y + lh / 2.0, label, sf, if on { t.text } else { t.accent });
                        self.hits.push([x - 6.0, y - 3.0, lw + 12.0, lh + 6.0], Hit::All(b, all));
                        x += lw + 14.0;
                    }
                }
            }
            for l in &lines {
                if draw {
                    c.text(PAD, y + lh / 2.0, l, qf, t.text);
                }
                y += lh;
            }
            y += 9.0 + extra;
            match block {
                Block::Choice { options, .. } => {
                    let from = y;
                    y = self.cards(cx, c, t, b, options, y, inner, draw);
                    self.places.push((Stop::Choice(b), from - top, y - top));
                }
                Block::Picture { pictures, .. } => {
                    let from = y;
                    y = self.look(cx, c, t, b, pictures, y, inner, draw);
                    self.places.push((Stop::Look(b), from - top, y - top));
                }
                Block::List { items, .. } => {
                    let from = y;
                    for (i, x) in items.iter().enumerate() {
                        self.places.push((Stop::Item(b, i), y - top, y + ROW - top));
                        if draw {
                            self.row(c, t, b, i, x, [PAD, y, inner, ROW]);
                        }
                        y += ROW;
                    }
                    if draw {
                        c.border(PAD, from, inner, y - from, round, 1.0, t.line);
                    }
                }
                Block::Text { hint, .. } => {
                    self.places.push((Stop::Text(b), y - top, y + FIELD - top));
                    if draw {
                        let on = focused && self.stop == Stop::Text(b);
                        c.rrect(PAD, y, inner, FIELD, round, t.surface_2);
                        c.border(PAD, y, inner, FIELD, round, 1.0, if on { t.accent } else { t.line_strong });
                        self.hits.push([PAD, y, inner, FIELD], Hit::On(Stop::Text(b)));
                        if let Fill::Text(i) = &mut self.fill[b] {
                            i.paint(c, t, bf, PAD + 12.0, y + FIELD / 2.0 - bf.size * 0.7, inner - 24.0, on, hint, t.text);
                        }
                    }
                    y += FIELD;
                }
            }
        }
        for (b, i) in blocks.iter().enumerate().flat_map(|(b, x)| match x {
            Block::Choice { options: l, .. } | Block::Picture { pictures: l, .. } => (0..l.len()).map(|i| (b, i)).collect(),
            _ => Vec::new(),
        }) {
            // The buttons scroll into view with their block.
            if let Some((_, a, z)) = self.places.iter().find(|p| matches!(p.0, Stop::Choice(x) | Stop::Look(x) if x == b)).copied() {
                self.places.push((Stop::Open(b, i), a, z));
            }
        }
        self.a.blocks = blocks;
        y
    }

    fn open_width(&self, c: &mut Canvas, t: &Theme, label: &str) -> f32 {
        c.measure(label, ui(t, t.fs_small, false)) + 24.0
    }

    /// "Open in browser", ending at `right`; returns its width.
    #[allow(clippy::too_many_arguments)]
    fn open_button(&mut self, c: &mut Canvas, t: &Theme, right: f32, mid: f32, label: &str, b: usize, i: usize) -> f32 {
        let w = self.open_width(c, t, label);
        self.button(c, t, [right - w, mid - 13.0, w, 26.0], label, false, true, Hit::On(Stop::Open(b, i)));
        w
    }

    /// Pictures to look at: as large as the width allows, two side by side at one height.
    #[allow(clippy::too_many_arguments)]
    fn look(&mut self, app: &mut C, c: &mut Canvas, t: &Theme, b: usize, l: &[Choice], y: f32, inner: f32, draw: bool) -> f32 {
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let round = t.radius.min(10.0);
        let w = (inner - CARD_GAP * (l.len() - 1) as f32) / l.len() as f32;
        // Without a size (SVG) like a screen; never larger than it is, and the question below stays in sight.
        let tall = |p: &Choice| self.sizes.get(&p.image).map_or(w * 0.625, |(pw, ph)| (w * *ph as f32 / *pw as f32).min(*ph as f32));
        let h = l.iter().map(tall).fold(0.0, f32::max).min(w * 0.9).min((self.room.1 as f32 * 0.5).max(180.0)).max(80.0).round();
        let two = l.len() > 1;
        let words = l.iter().any(|p| !p.label.is_empty() || !p.detail.is_empty() || two && !p.open.is_empty());
        let end = y + h + if words { 34.0 } else { 0.0 };
        for (i, p) in l.iter().enumerate().filter(|_| draw) {
            let (x, hit) = (PAD + i as f32 * (w + CARD_GAP), Hit::Zoom(b, i));
            c.rrect(x, y, w, h, round, t.surface_2);
            self.show(app, c, t, &p.image, [x, y, w, h], round);
            c.border(x, y, w, h, round, 1.0, if self.hover == Some(hit) { t.line_strong } else { t.line });
            self.hits.push([x, y, w, h], hit);
            let (mid, mut room) = (y + h + 21.0, w);
            if two && !p.open.is_empty() {
                room -= self.open_button(c, t, x + w, mid, browser(w), b, i) + 10.0;
            }
            let mut at = x + 2.0;
            if !p.label.is_empty() {
                let s = fit(c, &p.label, bf, room);
                at += c.text(at, mid, &s, bf, t.text) + 10.0;
            }
            if !p.detail.is_empty() && x + room - at > 30.0 {
                let s = fit(c, &p.detail, sf, x + room - at);
                c.text(at, mid, &s, sf, t.muted);
            }
        }
        if draw {
            self.ring(c, t, Stop::Look(b), [PAD, y, inner, h], round);
        }
        end
    }

    /// The options of a choice, side by side; without pictures one below the other.
    #[allow(clippy::too_many_arguments)]
    fn cards(&mut self, app: &mut C, c: &mut Canvas, t: &Theme, b: usize, options: &[Choice], y: f32, inner: f32, draw: bool) -> f32 {
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let round = t.radius.min(10.0);
        let shown = options.iter().any(|o| !o.image.is_empty());
        // Four stand better two by two.
        let per = if !shown { 1 } else if options.len() == 4 || options.len() == 2 { 2 } else { 3 };
        let cw = (inner - CARD_GAP * (per - 1) as f32) / per as f32;
        let (iw, ih) = (cw - 16.0, ((cw - 16.0) * 0.625).round());
        let ch = if shown { ih + 8.0 + 52.0 } else { 46.0 };
        let gap = if shown { CARD_GAP } else { 8.0 };
        let picked = match self.fill[b] {
            Fill::Choice(p) => p,
            _ => None,
        };
        for (i, o) in options.iter().enumerate().filter(|_| draw) {
            let (cx, cy) = (PAD + (i % per) as f32 * (cw + CARD_GAP), y + (i / per) as f32 * (ch + gap));
            let (on, hit) = (picked == Some(i), Hit::Pick(b, i));
            let over = matches!(self.hover, Some(Hit::Pick(x, k) | Hit::Zoom(x, k)) if (x, k) == (b, i));
            c.rrect(cx, cy, cw, ch, round, if on { t.surface_hi } else { t.surface_2 });
            let (bw, col) = if on { (2.0, t.accent) } else { (1.0, if over { t.line_strong } else { t.line }) };
            c.border(cx, cy, cw, ch, round, bw, col);
            self.hits.push([cx, cy, cw, ch], hit);
            let mut ty = cy + ch / 2.0;
            if shown {
                ty = cy + 8.0 + ih + 26.0;
                c.rrect(cx + 8.0, cy + 8.0, iw, ih, round * 0.6, t.surface);
                if o.image.is_empty() {
                    centred(c, cx + cw / 2.0, cy + 8.0 + ih / 2.0, "no picture", sf, t.faint);
                } else {
                    if self.show(app, c, t, &o.image, [cx + 8.0, cy + 8.0, iw, ih], round * 0.6) && over {
                        let z = [cx + cw - 44.0, cy + 14.0, 30.0, 28.0];
                        c.rrect(z[0], z[1], z[2], z[3], 8.0_f32.min(t.radius), Rgba(0, 0, 0, 190));
                        centred(c, z[0] + 15.0, z[1] + 14.0, "\u{f034b}", icon(16.0), Rgba(255, 255, 255, 255));
                        self.hits.push(z, Hit::Zoom(b, i));
                    }
                }
            }
            // Its number is its key.
            let kx = cx + 12.0;
            c.rrect(kx, ty - 10.0, 20.0, 20.0, 6.0_f32.min(t.radius), if on { t.accent } else { t.surface });
            c.border(kx, ty - 10.0, 20.0, 20.0, 6.0_f32.min(t.radius), 1.0, if on { t.accent } else { t.line_strong });
            centred(c, kx + 10.0, ty, &(i + 1).to_string(), sf, if on { t.on_accent } else { t.muted });
            let (x, mut room) = (kx + 30.0, cw - 54.0);
            if !o.open.is_empty() {
                room -= self.open_button(c, t, cx + cw - 10.0, ty, browser(cw), b, i) + 6.0;
            }
            let label = fit(c, &o.label, bf, room);
            if o.detail.is_empty() {
                c.text(x, ty, &label, bf, t.text);
            } else {
                c.text(x, ty - 9.0, &label, bf, t.text);
                let d = fit(c, &o.detail, sf, room);
                c.text(x, ty + 9.0, &d, sf, t.muted);
            }
        }
        let rows = options.len().div_ceil(per) as f32;
        let end = y + rows * ch + (rows - 1.0) * gap;
        if draw {
            self.ring(c, t, Stop::Choice(b), [PAD, y, inner, end - y], round);
        }
        end
    }

    /// Draws a picture or a video whole into the box; false: not there (yet).
    fn show(&mut self, cx: &mut C, c: &mut Canvas, t: &Theme, path: &str, r: [f32; 4], round: f32) -> bool {
        let clip = self.clips.iter_mut().find(|v| v.path() == Path::new(path));
        let why = match (clip, self.keys_of.get(path)) {
            (Some(v), _) if v.failed => "this video can't be played",
            (Some(v), _) => return v.draw(cx, c, r[0], r[1], r[2], r[3], round),
            (None, Some(k)) => return c.image(r[0], r[1], r[2], r[3], round, *k),
            _ => "this picture can't be shown",
        };
        centred(c, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, why, ui(t, t.fs_small, false), t.faint);
        false
    }

    /// Makes the pictures known to the window's images.
    fn know(&mut self, cx: &C) {
        for b in &self.a.blocks {
            let (Block::Choice { options: l, .. } | Block::Picture { pictures: l, .. }) = b else { continue };
            for p in l.iter().map(|o| &o.image).filter(|p| Path::new(p).is_file() && !clip::is_video(Path::new(p))) {
                self.keys_of.insert(p.clone(), cx.images.file_fit(Path::new(p), Fit::Contain));
            }
        }
    }

    fn row(&mut self, c: &mut Canvas, t: &Theme, b: usize, i: usize, x: &Tick, r: [f32; 4]) {
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let (s, mid) = (Stop::Item(b, i), r[1] + r[3] / 2.0);
        let on = matches!(&self.fill[b], Fill::List(l) if l[i]);
        if self.hover == Some(Hit::On(s)) {
            c.rrect(r[0] + 1.0, r[1] + 1.0, r[2] - 2.0, r[3] - 2.0, t.radius.min(9.0), t.surface_2);
        }
        if i > 0 {
            c.rect(r[0], r[1], r[2], 1.0, t.line);
        }
        let (bx, br) = (r[0] + 12.0, 5.0_f32.min(t.radius));
        if on {
            c.rrect(bx, mid - 9.0, 18.0, 18.0, br, t.accent);
            centred(c, bx + 9.0, mid, "\u{f012c}", icon(13.0), t.on_accent);
        } else {
            c.border(bx, mid - 9.0, 18.0, 18.0, br, 1.0, t.line_strong);
        }
        let tw = if x.tag.is_empty() { 0.0 } else { c.measure(&x.tag, sf) + 16.0 };
        let (tx, room) = (bx + 30.0, r[2] - 54.0 - tw);
        let label = fit(c, &x.label, bf, room);
        if x.detail.is_empty() {
            c.text(tx, mid, &label, bf, t.text);
        } else {
            c.text(tx, mid - 9.0, &label, bf, t.text);
            let d = fit(c, &x.detail, sf, room);
            c.text(tx, mid + 9.0, &d, sf, t.muted);
        }
        if tw > 0.0 {
            c.text(r[0] + r[2] + 4.0 - tw, mid, &x.tag, sf, t.muted);
        }
        self.hits.push(r, Hit::On(s));
        self.ring(c, t, s, [r[0] + 3.0, r[1] + 3.0, r[2] - 6.0, r[3] - 6.0], t.radius.min(7.0));
    }

    fn head(&mut self, c: &mut Canvas, t: &Theme, w: f32) {
        let (tf, sf) = (ui(t, t.fs_body + 2.0, true), ui(t, t.fs_small, false));
        marks::agent(c, t, [PAD, 14.0, 34.0, t.radius.min(10.0)], &self.a.agent, &self.a.label, tint(&self.a.agent));
        let label = "Go to session";
        let bw = c.measure(label, sf) + 28.0;
        self.button(c, t, [w - PAD - bw, 16.0, bw, BTN], label, false, true, Hit::Session);
        let (x, room) = (PAD + 46.0, w - 2.0 * PAD - 46.0 - bw - 16.0);
        let title = fit(c, &self.a.title, tf, room);
        c.text(x, 22.0, &title, tf, t.text);
        let from = format!("{} · {} · asked {} ago", self.a.project, self.a.label, ago(now_ms(), self.a.asked));
        let from = fit(c, &from, sf, room);
        c.text(x, 42.0, &from, sf, t.muted);
    }

    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, c: &mut Canvas, t: &Theme, r: [f32; 4], label: &str, main: bool, on: bool, hit: Hit) {
        let round = (r[3] / 2.0).min(t.radius_pill);
        let over = on && self.hover == Some(hit);
        let main = main && on;
        if main || over {
            c.rrect(r[0], r[1], r[2], r[3], round, if main { t.accent } else { t.surface_hi });
        }
        if !main && hit != Hit::On(Stop::Dismiss) {
            c.border(r[0], r[1], r[2], r[3], round, 1.0, if on { t.line_strong } else { t.line });
        }
        let col = if main { t.on_accent } else if !on { t.faint } else if hit == Hit::On(Stop::Dismiss) { t.muted } else { t.text };
        centred(c, r[0] + r[2] / 2.0, r[1] + r[3] / 2.0, label, ui(t, t.fs_small, false), col);
        if on {
            self.hits.push(r, hit);
        }
        if let Hit::On(s) = hit {
            self.ring(c, t, s, r, round);
        }
    }

    fn foot(&mut self, c: &mut Canvas, t: &Theme, y: f32, w: f32, focused: bool) {
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        c.rect(0.0, y, w, t.border.max(1.0), t.line);
        let lw = c.text(PAD, y + 12.0 + FIELD / 2.0, "Note", bf, t.muted) + 12.0;
        let r = [PAD + lw, y + 12.0, w - 2.0 * PAD - lw, FIELD];
        let on = focused && self.stop == Stop::Note;
        let round = t.radius.min(10.0);
        c.rrect(r[0], r[1], r[2], r[3], round, t.surface_2);
        c.border(r[0], r[1], r[2], r[3], round, 1.0, if on { t.accent } else { t.line_strong });
        self.hits.push(r, Hit::On(Stop::Note));
        self.note.paint(c, t, bf, r[0] + 12.0, r[1] + FIELD / 2.0 - bf.size * 0.7, r[2] - 24.0, on, "Anything else, or “none of these, rather …”", t.text);
        let by = y + 60.0;
        let dw = c.measure("Dismiss", sf) + 28.0;
        self.button(c, t, [PAD, by, dw, BTN], "Dismiss", false, true, Hit::On(Stop::Dismiss));
        let (send, later) = ("Send   Ctrl ↵", "Later   Esc");
        let sw = c.measure(send, sf) + 28.0;
        self.button(c, t, [w - PAD - sw, by, sw, BTN], send, true, self.complete(), Hit::On(Stop::Send));
        let xw = c.measure(later, sf) + 28.0;
        self.button(c, t, [w - PAD - sw - 8.0 - xw, by, xw, BTN], later, false, true, Hit::On(Stop::Later));
        if let Some(e) = &self.error {
            let e = fit(c, e, sf, w - 2.0 * PAD - dw - sw - xw - 32.0);
            c.text(PAD + dw + 12.0, by + BTN / 2.0, &e, sf, t.warn);
        }
    }
}

/// Until when keys are strays after the keyboard came (`on`) or went: the pause counts from its first coming. Once it
/// went, the user brings it back on purpose.
fn attention(deaf: Option<Instant>, on: bool, now: Instant) -> Option<Instant> {
    deaf.filter(|t| on && now < *t).map(|_| now + PAUSE)
}

/// The videos among the pictures, and all sizes.
fn films(blocks: &[Block], mut sizes: HashMap<String, (u32, u32)>) -> (Vec<Clip>, HashMap<String, (u32, u32)>) {
    let all = blocks.iter().flat_map(|b| match b {
        Block::Choice { options: l, .. } | Block::Picture { pictures: l, .. } => l.as_slice(),
        _ => &[],
    });
    let mut paths: Vec<&Path> = all.map(|p| Path::new(&p.image)).filter(|p| clip::is_video(p)).collect();
    paths.sort();
    paths.dedup();
    let clips: Vec<Clip> = std::thread::scope(|s| {
        let l: Vec<_> = paths.iter().map(|p| s.spawn(|| Clip::new(p))).collect();
        l.into_iter().filter_map(|t| t.join().ok()).collect()
    });
    sizes.extend(clips.iter().filter_map(|v| Some((v.path().to_string_lossy().into_owned(), v.src?))));
    (clips, sizes)
}

/// The button's words in a card `w` wide.
fn browser(w: f32) -> &'static str {
    if w < 340.0 { "Open" } else { BROWSER }
}

fn field(text: Option<&str>, max: usize) -> Input {
    let mut i = Input::new(1);
    i.max = max;
    i.set(text.unwrap_or(""));
    i
}

impl luneo_kit::App for View {
    fn fixed(&mut self, cx: &mut C, c: &mut Canvas) -> Option<(u32, u32)> {
        let t = cx.theme;
        // Room for the frame around the desktop and a rim.
        let (rw, rh) = (self.room.0.saturating_sub(120).max(420), self.room.1.saturating_sub(120).max(320));
        let w = if self.pictures() { WIDE } else { SLIM }.min(rw);
        let end = self.blocks(cx, c, &t, 0.0, w as f32, false, false);
        Some((w, ((HEAD + end + PAD + FOOT).ceil() as u32).min(rh)))
    }

    fn resized(&mut self, cx: &mut C) {
        self.know(cx);
    }

    fn prepare(&mut self, cx: &mut C) {
        self.clips.iter_mut().for_each(|v| v.step(cx));
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (WIDE, 560)
    }

    fn paint(&mut self, cx: &mut C, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        if let Some((b, i)) = self.zoom
            && let Some(p) = self.image(b, i).map(String::from)
        {
            let label = self.options(b).get(i).map(|o| o.label.clone()).unwrap_or_default();
            self.show(cx, c, &t, &p, [12.0, 12.0, w - 24.0, h - 52.0], 0.0);
            let pick = matches!(self.a.blocks[b], Block::Choice { .. });
            let parts = [label.as_str(), if self.options(b).len() > 1 { "←→ the others" } else { "" }, if pick { "Enter picks it" } else { "" }, "Esc back"];
            let s = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("  ·  ");
            let s = fit(c, &s, ui(&t, t.fs_small, false), w - 2.0 * PAD);
            centred(c, w / 2.0, h - 20.0, &s, ui(&t, t.fs_small, false), t.muted);
            return;
        }
        let (top, bottom) = (HEAD, h - FOOT);
        let view = bottom - top;
        let end = self.blocks(cx, c, &t, 0.0, w, false, false);
        self.max = (end + PAD - view).max(0.0);
        if std::mem::take(&mut self.follow)
            && let Some((_, a, b)) = self.places.iter().find(|p| p.0 == self.stop)
        {
            self.scroll = self.scroll.min(a - 40.0).max(b + 12.0 - view);
        }
        self.scroll = self.scroll.clamp(0.0, self.max);
        c.clip(0.0, top, w, view);
        let focused = cx.focused;
        self.blocks(cx, c, &t, top - self.scroll, w, focused, true);
        c.unclip();
        self.hits.clip_since(0, [0.0, top, w, view]);
        if self.max > 0.0 {
            let k = view / (view + self.max);
            c.rrect(w - 7.0, top + self.scroll * k, 3.0, view * k, 1.5, t.line_strong);
        }
        self.head(c, &t, w);
        self.foot(c, &t, bottom, w, cx.focused);
        // It lies over a terminal, often as dark: a rim of its own.
        c.border(0.0, 0.0, w, h, self.a.corner, 1.0, t.line_strong);
    }

    fn key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        if self.stray(Instant::now()) {
            return;
        }
        cx.redraw();
        let enter = matches!(e.keysym, Keysym::Return | Keysym::KP_Enter);
        if let Some((b, i)) = self.zoom {
            let n = self.options(b).len();
            let to = |by: usize| (1..n).map(|k| (i + k * by) % n).find(|k| self.image(b, *k).is_some()).unwrap_or(i);
            match e.keysym {
                Keysym::Left => self.zoom = Some((b, to(n - 1))),
                Keysym::Right => self.zoom = Some((b, to(1))),
                Keysym::Escape | Keysym::space => self.zoom = None,
                _ if enter => {
                    self.pick(b, i);
                    self.zoom = None;
                }
                _ => {}
            }
            return;
        }
        match e.keysym {
            _ if enter && cx.mods.ctrl => return if repeat { () } else { self.finish(cx, "answer") },
            Keysym::Escape => return self.press(cx, Stop::Later),
            Keysym::Tab => return self.walk(1),
            Keysym::ISO_Left_Tab => return self.walk(-1),
            Keysym::Down => return self.walk(1),
            Keysym::Up => return self.walk(-1),
            _ => {}
        }
        if self.input().is_some() {
            if enter {
                return self.walk(1);
            }
            let mods = cx.mods;
            match self.input().map(|i| i.key(e, mods)) {
                Some(Edit::Copy(s) | Edit::Cut(s)) => cx.copy_text(s),
                Some(Edit::Paste) => cx.paste(),
                _ => {}
            }
            return;
        }
        self.keys = true;
        // The number of an option: of the choice the keyboard is on, else of the first one.
        let digit = e.utf8.as_deref().and_then(|s| s.parse::<usize>().ok()).filter(|n| *n > 0);
        if let Some(n) = digit {
            let first = self.fill.iter().position(|f| matches!(f, Fill::Choice(_)));
            if let Some(b) = if let Stop::Choice(b) = self.stop { Some(b) } else { first } {
                self.pick(b, n - 1);
            }
            return;
        }
        match (self.stop, e.keysym) {
            (Stop::Choice(b), Keysym::Left | Keysym::Right) => {
                let Fill::Choice(p) = self.fill[b] else { return };
                let n = match &self.a.blocks[b] {
                    Block::Choice { options, .. } => options.len(),
                    _ => return,
                };
                let right = e.keysym == Keysym::Right;
                self.pick(b, p.map_or(if right { 0 } else { n - 1 }, |i| if right { (i + 1) % n } else { (i + n - 1) % n }));
            }
            (Stop::Choice(b), Keysym::space) => {
                let Fill::Choice(p) = self.fill[b] else { return };
                self.zoom = Some((b, p.unwrap_or(0))).filter(|(b, i)| self.image(*b, *i).is_some());
            }
            (Stop::Look(b), Keysym::space) => self.zoom = Some((b, 0)),
            (Stop::Choice(_) | Stop::Look(_), _) if enter => self.walk(1),
            (s, k) if (enter || k == Keysym::space) && !repeat => self.press(cx, s),
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut C, p: Paste) {
        if let (Paste::Text(s), Some(i)) = (p, self.input()) {
            i.insert(s.trim());
            cx.redraw();
        }
    }

    fn pointer(&mut self, cx: &mut C, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1);
        match p {
            Pointer::Press { button: BTN_LEFT, .. } if self.zoom.is_some() => self.zoom = None,
            Pointer::Press { button: BTN_LEFT, clicks } => {
                (self.keys, self.deaf) = (false, None);
                match hit {
                    Some(Hit::Pick(b, i)) => {
                        self.stop = Stop::Choice(b);
                        self.pick(b, i);
                    }
                    Some(Hit::Zoom(b, i)) => self.zoom = Some((b, i)),
                    Some(Hit::All(b, all)) => {
                        if let Fill::List(l) = &mut self.fill[b] {
                            l.fill(all);
                        }
                    }
                    Some(Hit::Session) => self.session(cx),
                    Some(Hit::On(s)) => {
                        self.stop = s;
                        let shift = cx.mods.shift;
                        match self.input() {
                            Some(i) => i.press(x, y, clicks, shift),
                            None => self.press(cx, s),
                        }
                    }
                    None => return,
                }
            }
            Pointer::Scroll { dy, .. } if dy != 0.0 && self.max > 0.0 => self.scroll = (self.scroll + dy).clamp(0.0, self.max),
            Pointer::Leave => self.hover = None,
            Pointer::Move => {
                cx.cursor(match hit {
                    Some(Hit::On(Stop::Note | Stop::Text(_))) => Shape::Text,
                    Some(_) => Shape::Pointer,
                    None => Shape::Default,
                });
                if self.hover == hit {
                    return;
                }
                self.hover = hit;
            }
            _ => return,
        }
        cx.redraw();
    }

    fn focus(&mut self, cx: &mut C, on: bool) {
        self.deaf = attention(self.deaf, on, Instant::now());
        cx.redraw();
    }

    fn close(&mut self, _: &mut C) -> bool {
        self.keep();
        true
    }
}

/// The view, as luneod has it.
fn get(id: u64) -> Result<Asked, String> {
    let v = ask("app.view", json!({ "app": "agents", "do": "get", "view": id }), WAIT)?;
    serde_json::from_value(v).map_err(|e| e.to_string())
}

/// Closes the window when the view is over (withdrawn, its agent gone).
fn follow(cx: &C, id: u64) {
    let tx = cx.sender();
    std::thread::spawn(move || {
        loop {
            if let Some(mut s) = luneo_proto::socket_path().ok().and_then(|p| UnixStream::connect(p).ok())
                && writeln!(s, "{}", json!({ "id": 1, "method": "subscribe", "params": { "events": ["view"] } })).is_ok()
            {
                // After a restart of luneod, or if it ended meanwhile.
                let mut over = get(id).is_err();
                let mut lines = BufReader::new(s).lines().map_while(Result::ok);
                while !over {
                    let Some(l) = lines.next() else { break };
                    let v: Value = serde_json::from_str(&l).unwrap_or_default();
                    over = v["event"] == "view" && v["data"]["view"] == id;
                }
                if over {
                    let _ = tx.send(Box::new(|v: &mut View, cx: &mut C| {
                        v.over = true;
                        cx.quit();
                    }));
                    return;
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

pub fn run(id: u64, room: (u32, u32), unasked: bool, theme: ThemeArgs, scale120: u32) -> Result<(), String> {
    let a = get(id)?;
    let o = Options { app_id: APP, title: a.window.clone(), min_size: None, theme: theme.theme(), scale120, image_budget: 32 << 20 };
    luneo_kit::run(o, |cx| {
        follow(cx, id);
        let mut v = View::new(id, room, a);
        v.deaf = unasked.then(|| Instant::now() + START);
        Ok(v)
    })
    .map(|_| ())
}

/// One frame as a file, for checks: `file` holds what luneod would say.
pub fn snapshot(file: &str, room: (u32, u32), theme: ThemeArgs, out: &str) -> Result<(), String> {
    let a: Asked = serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let o = Options { app_id: APP, title: String::new(), min_size: None, theme: theme.theme(), scale120: 120, image_budget: 32 << 20 };
    let (_, w, h, px) = luneo_kit::snapshot(o, room, |_| Ok(View::new(0, room, a)), |_| true)?;
    luneo_kit::draw::write_pam(out, w, h, &px).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(draft: Value) -> View {
        let a = json!({ "title": "T", "draft": draft, "blocks": [
            { "type": "choice", "question": "Q", "options": [{ "label": "a" }, { "label": "b" }] },
            { "type": "list", "question": "Q", "items": [{ "label": "x", "ticked": true }, { "label": "y" }] },
            { "type": "text", "question": "Q" },
        ] });
        View::new(1, (1600, 900), serde_json::from_value(a).unwrap())
    }

    #[test]
    fn sends_when_all_is_said() {
        let mut v = view(Value::Null);
        assert!(!v.complete());
        v.pick(0, 1);
        v.pick(0, 7);
        assert!(!v.complete(), "the text is missing");
        v.stop = Stop::Text(2);
        v.input().unwrap().insert("name");
        assert!(v.complete());
        assert_eq!(v.draft(), json!({ "values": [1, [true, false], "name"], "note": "" }));
        let mut v = view(Value::Null);
        v.note.insert("none of these");
        assert!(v.complete());
    }

    #[test]
    fn pictures_are_only_looked_at() {
        let a = json!({ "title": "T", "blocks": [
            { "type": "picture", "question": "Q", "pictures": [{ "image": "/a.png", "open": "https://example.org" }, { "image": "/b.png" }] },
            { "type": "choice", "question": "Q", "options": [{ "label": "a" }, { "label": "b", "open": "https://example.org" }] },
        ] });
        let mut v = View::new(1, (1600, 900), serde_json::from_value(a).unwrap());
        assert_eq!(v.stops()[..4], [Stop::Look(0), Stop::Open(0, 0), Stop::Choice(1), Stop::Open(1, 1)]);
        assert!(v.pictures() && !v.complete());
        // Picking inside a picture block does nothing.
        v.pick(0, 1);
        v.pick(1, 0);
        assert!(v.complete());
        assert_eq!(v.draft()["values"], json!([null, 0]));
    }

    #[test]
    fn typing_goes_on_elsewhere() {
        let (mut v, t) = (view(Value::Null), Instant::now());
        assert!(!v.stray(t), "the user opened it");
        v.deaf = Some(t + PAUSE);
        assert!(v.stray(t) && v.stray(t + PAUSE / 2) && v.stray(t + PAUSE), "still typing");
        assert!(!v.stray(t + PAUSE * 3) && !v.stray(t + PAUSE * 3));
        // The keyboard comes with the window; gone and back, the user means it.
        let first = attention(Some(t + START), true, t + PAUSE);
        assert_eq!(first, Some(t + PAUSE * 2));
        assert_eq!(attention(first, false, t + PAUSE), None);
        assert_eq!((attention(None, true, t), attention(Some(t), true, t + START)), (None, None));
    }

    #[test]
    fn a_draft_comes_back() {
        let d = json!({ "values": [0, [false, true], "n"], "note": "later" });
        assert_eq!(view(d.clone()).draft(), d);
        // One of another shape does no harm.
        assert_eq!(view(json!({ "values": [9, 3], "note": 1 })).draft(), json!({ "values": [null, [true, false], ""], "note": "" }));
    }

    #[test]
    fn the_keyboard_reaches_everything() {
        let mut v = view(Value::Null);
        assert_eq!((v.stop, v.stops().len()), (Stop::Choice(0), 1 + 2 + 1 + 4));
        v.walk(-1);
        assert_eq!(v.stop, Stop::Send);
        v.walk(1);
        v.walk(1);
        assert_eq!(v.stop, Stop::Item(1, 0));
    }
}
