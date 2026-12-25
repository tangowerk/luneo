//! luneo-music: what plays on top (any player), luneo's queue below it, and a YouTube search: typing replaces the queue
//! with the results. Search, queue and playback belong to luneo-tunes (link.rs), which plays on without this window.
//!
//! `luneo-music [--theme T] [--override K=V]… [--scale120 N]`

mod link;
mod now;
mod viz;

use std::time::{Duration, Instant};

use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs, desk};
use luneo_render::Canvas;
use luneo_render::theme::Theme;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::now::{Bar, Now};

pub const PAD: f32 = 24.0;
const HEAD_H: f32 = 68.0;
const FOOT_H: f32 = 40.0;
const ROW_H: f32 = 52.0;
const GROUP_H: f32 = 34.0;
/// The search starts this long after the last key.
const TYPED: Duration = Duration::from_millis(500);
/// Seconds ←→ move.
const SEEK: f64 = 10.0;
const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Track {
    id: String,
    title: String,
    channel: String,
    duration: u64,
}

impl Track {
    fn detail(&self) -> String {
        let list = |s: &str| self.id.len() > 20 && self.id.starts_with(s);
        if list("UC") && self.id.len() == 24 {
            return "channel · newest videos".into();
        }
        if list("PL") || list("OL") {
            return "playlist".into();
        }
        let d = if self.duration > 0 { now::clock(self.duration as f64) } else { "live".into() };
        if self.channel.is_empty() { d } else { format!("{} · {d}", self.channel) }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// A play that waits for YouTube; Enter stops it.
    Starting(String),
    Queue(usize),
    Result(usize),
    Hint,
    Searching,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Row(usize),
    /// Takes a track out of the queue.
    Remove(usize),
    Find,
    Clear,
    /// `media.control` with this command.
    Control(&'static str),
    /// A bar at this place and width.
    Bar(Bar, f32, f32),
}

pub struct Music {
    tunes: link::Tunes,
    now: Option<Now>,
    now_at: Instant,
    queue: Option<Vec<Track>>,
    current: Option<usize>,
    /// The queue is what a long pause left: no player has it.
    kept: bool,
    starting: Option<String>,
    find: Input,
    /// Which edit of the field the pending search belongs to.
    typed: u64,
    results: Vec<Track>,
    /// What the results are for.
    found: String,
    searching: Option<String>,
    error: Option<String>,
    /// Asked for before the service was there.
    wanted: Option<String>,
    sel: usize,
    /// The selection moved: bring it into view.
    follow: bool,
    scroll: f32,
    max: f32,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    drag: Option<(Bar, f32, f32, f64)>,
    note: Option<String>,
    visualizer: bool,
    viz: viz::Viz,
    geo: Option<viz::Geo>,
}

type C = Cx<Music>;

impl Music {
    fn new() -> Music {
        Music {
            tunes: Default::default(), now: None, now_at: Instant::now(), queue: None, current: None, kept: false, starting: None, find: Input::new(1), typed: 0, results: Vec::new(),
            found: String::new(), searching: None, error: None, wanted: None, sel: 0, follow: false, scroll: 0.0, max: 0.0, hits: Hits::default(), hover: None, drag: None,
            note: None, visualizer: false, viz: Default::default(), geo: None,
        }
    }

    fn query(&self) -> String {
        self.find.text().trim().to_string()
    }

    fn rows(&self) -> Vec<Row> {
        let mut v: Vec<Row> = self.starting.iter().map(|s| Row::Starting(s.clone())).collect();
        let none = self.query().is_empty();
        if none && let Some(q) = &self.queue {
            v.extend((0..q.len()).map(Row::Queue));
        }
        if self.searching.is_some() && self.results.is_empty() {
            v.push(Row::Searching);
        } else if self.error.is_some() {
            v.push(Row::Failed);
        } else if self.results.is_empty() || none && self.queue.is_some() {
            // The queue stands for the empty field; the last results come back with typing.
            v.push(Row::Hint);
        } else {
            v.extend((0..self.results.len()).map(Row::Result));
        }
        v
    }

    /// The heading a row stands under.
    fn group(&self, r: &Row) -> String {
        match r {
            Row::Starting(_) => "Playing".into(),
            Row::Queue(_) => format!("Up next · {}", self.queue.as_ref().map_or(0, Vec::len)),
            Row::Result(_) => match &self.searching {
                Some(s) => format!("Searching YouTube for \"{s}\" …"),
                None => format!("Results for \"{}\"", self.found),
            },
            _ => "YouTube".into(),
        }
    }

    /// What luneo-tunes says about its queue.
    fn state(&mut self, v: &Value) {
        let had = self.queue.is_some();
        self.queue = serde_json::from_value(v["queue"].clone()).unwrap_or_default();
        self.current = v["current"].as_u64().map(|i| i as usize);
        self.kept = v["kept"] == true;
        self.starting = v["starting"].as_str().map(String::from);
        if !had && self.queue.is_some() && self.query().is_empty() {
            self.first();
        }
    }

    /// Selects what Enter most likely means: the track that plays, or the first result.
    fn first(&mut self) {
        let cur = self.current;
        self.sel = self.rows().iter().position(|r| matches!(r, Row::Result(_)) || matches!(r, Row::Queue(i) if Some(*i) == cur)).unwrap_or(0);
        (self.follow, self.scroll) = (true, 0.0);
    }

    fn media(&mut self, cx: &mut C, v: Value) {
        self.now = serde_json::from_value::<Option<Now>>(v).unwrap_or_default();
        self.now_at = Instant::now();
        self.viz.check(self.now.as_ref().is_some_and(|n| n.playing));
        cx.redraw();
    }

    /// Seconds into what plays, now.
    fn position(&self) -> f64 {
        let Some(n) = &self.now else { return 0.0 };
        let p = n.position + if n.playing { self.now_at.elapsed().as_secs_f64() } else { 0.0 };
        if n.length > 0.0 { p.min(n.length) } else { p }
    }

    fn settings(&mut self, v: &Value) {
        self.visualizer = v["visualizer"] != false;
    }

    fn connected(&mut self, cx: &mut C) {
        if let Some(q) = self.wanted.take() {
            self.look_for(cx, &q);
        }
    }

    /// Searches for `q` as if it had been typed.
    fn look_for(&mut self, cx: &mut C, q: &str) {
        self.find.set(q);
        self.search(cx);
    }

    fn edited(&mut self, cx: &mut C) {
        self.typed += 1;
        self.note = None;
        if self.query().is_empty() {
            (self.searching, self.error) = (None, None);
        } else {
            let n = self.typed;
            cx.after(TYPED, move |a: &mut Music, cx| {
                if a.typed == n {
                    a.search(cx);
                }
            });
        }
        self.first();
    }

    fn search(&mut self, cx: &mut C) {
        self.typed += 1;
        let q = self.query();
        if q.is_empty() || self.searching.as_ref() == Some(&q) || (q == self.found && self.error.is_none()) {
            return;
        }
        self.searching = Some(q.clone());
        self.error = None;
        let of = q.clone();
        let sent = self.tunes.ask(json!({ "cmd": "search", "query": q }), move |a, _, r| {
            // A newer one is under way.
            if a.searching.as_ref() != Some(&of) {
                return;
            }
            a.searching = None;
            if r["ok"] == true {
                a.results = serde_json::from_value(r["state"].clone()).unwrap_or_default();
                a.found = of;
                if a.results.is_empty() {
                    a.error = Some("nothing found".into());
                }
            } else {
                a.results.clear();
                a.error = Some(r["error"].as_str().unwrap_or("no answer").into());
            }
            a.first();
        });
        if !sent {
            self.searching = None;
            self.wanted = Some(q);
        }
        cx.redraw();
    }

    fn press(&mut self, cx: &mut C, i: usize) {
        match self.rows().get(i) {
            Some(Row::Starting(_)) => link::tell(&mut self.tunes, json!({ "cmd": "stop" })),
            Some(Row::Queue(i)) => link::tell(&mut self.tunes, json!({ "cmd": "jump", "index": i })),
            Some(Row::Result(i)) => {
                link::tell(&mut self.tunes, json!({ "cmd": "play", "tracks": self.results[*i..] }));
                // The queue it starts shows; typing brings the results back.
                self.find.set("");
                self.typed += 1;
                (self.sel, self.scroll) = (0, 0.0);
            }
            Some(Row::Failed) => {
                self.found.clear();
                self.search(cx);
            }
            _ => self.search(cx),
        }
    }

    fn remove(&mut self, i: usize) {
        if let Some(Row::Queue(i)) = self.rows().get(i) {
            link::tell(&mut self.tunes, json!({ "cmd": "remove", "index": i }));
        }
    }

    fn move_to(&mut self, i: i64) {
        let rows = self.rows();
        self.sel = i.clamp(0, rows.len().saturating_sub(1) as i64) as usize;
        self.follow = true;
        // Enter then plays at once.
        if let Some(Row::Result(i)) = rows.get(self.sel) {
            link::tell(&mut self.tunes, json!({ "cmd": "ahead", "track": self.results[*i] }));
        }
    }

    fn row(&mut self, c: &mut Canvas, t: &Theme, i: usize, r: &Row, y: f32, w: f32) {
        let on = i == self.sel;
        let over = matches!(self.hover, Some(Hit::Row(h) | Hit::Remove(h)) if h == i);
        if on || over {
            c.rrect(12.0, y, w - 24.0, ROW_H - 4.0, t.radius.min(12.0), t.surface_hi);
        }
        self.hits.push([12.0, y, w - 24.0, ROW_H - 4.0], Hit::Row(i));
        let playing = matches!(r, Row::Queue(q) if self.current == Some(*q));
        let (glyph, title, detail, tag) = match r {
            Row::Starting(s) => ("\u{f04db}", format!("Starting {s} …"), "enter stops it".into(), ""),
            Row::Queue(i) => {
                let q = self.queue.as_ref().and_then(|q| q.get(*i)).cloned().unwrap_or_default();
                (if playing { "\u{f040a}" } else { "\u{f075a}" }, q.title.clone(), q.detail(), if !playing { "" } else if self.kept || self.now.as_ref().is_some_and(|n| !n.playing) { "paused" } else { "playing" })
            }
            Row::Result(i) => ("\u{f075a}", self.results[*i].title.clone(), self.results[*i].detail(), ""),
            Row::Hint => ("\u{f0349}", "Type to search YouTube".into(), "Enter plays a result and the ones after it".into(), ""),
            Row::Searching => ("\u{f0349}", format!("Searching YouTube for \"{}\" …", self.searching.as_deref().unwrap_or("")), String::new(), ""),
            Row::Failed => ("\u{f0028}", "Search failed".into(), self.error.clone().unwrap_or_default(), ""),
        };
        let mid = y + (ROW_H - 4.0) / 2.0;
        let warn = *r == Row::Failed;
        centred(c, PAD + 12.0, mid, glyph, icon(18.0), if warn { t.warn } else if playing { t.accent } else { t.muted });
        let (bf, sf) = (ui(t, t.fs_body, on || playing), ui(t, t.fs_small, false));
        let mut right = w - PAD;
        if matches!(r, Row::Queue(_)) && (on || over) {
            let hit = Hit::Remove(i);
            centred(c, right - 8.0, mid, "\u{f0156}", icon(16.0), if self.hover == Some(hit.clone()) { t.text } else { t.faint });
            self.hits.push([right - 24.0, y, 32.0, ROW_H - 4.0], hit);
            right -= 34.0;
        }
        if !tag.is_empty() {
            let tw = c.measure(tag, sf);
            c.text(right - tw, mid, tag, sf, t.accent);
            right -= tw + 14.0;
        }
        let x = PAD + 36.0;
        let title = fit(c, &title, bf, right - x);
        let detail = fit(c, &detail, sf, right - x);
        if detail.is_empty() {
            c.text(x, mid, &title, bf, t.text);
            return;
        }
        c.text(x, mid - 9.0, &title, bf, t.text);
        c.text(x, mid + 11.0, &detail, sf, t.muted);
    }

    /// The rows under their headings, between `y` and `bottom`.
    fn list(&mut self, c: &mut Canvas, t: &Theme, y: f32, bottom: f32, w: f32) {
        let rows = self.rows();
        self.sel = self.sel.min(rows.len().saturating_sub(1));
        let mut at = Vec::with_capacity(rows.len());
        let (mut end, mut last) = (0.0, String::new());
        for r in &rows {
            let g = self.group(r);
            let head = (g != last).then(|| g.clone());
            last = g;
            end += if head.is_some() { GROUP_H } else { 0.0 };
            at.push((end, head));
            end += ROW_H;
        }
        let h = bottom - y;
        self.max = (end - h).max(0.0);
        if std::mem::take(&mut self.follow)
            && let Some((top, head)) = at.get(self.sel)
        {
            let from = if head.is_some() { top - GROUP_H } else { *top };
            self.scroll = self.scroll.min(from).max(top + ROW_H - h);
        }
        self.scroll = self.scroll.clamp(0.0, self.max);
        c.clip(0.0, y, w, h);
        let from = self.hits.len();
        for (i, r) in rows.iter().enumerate() {
            let ry = y + at[i].0 - self.scroll;
            if ry + ROW_H < y || ry - GROUP_H > bottom {
                continue;
            }
            if let Some(g) = &at[i].1 {
                let f = ui(t, t.fs_small, false);
                let g = fit(c, g, f, w - 2.0 * PAD);
                c.text(PAD, ry - GROUP_H / 2.0 + 2.0, &g, f, t.muted);
            }
            self.row(c, t, i, r, ry, w);
        }
        self.hits.clip_since(from, [0.0, y, w, h]);
        c.unclip();
    }

    fn bar_at(&mut self, x: f32) {
        if let Some((_, bx, bw, k)) = &mut self.drag {
            *k = ((x - *bx) / bw.max(1.0)).clamp(0.0, 1.0) as f64;
        }
    }
}

impl luneo_kit::App for Music {
    fn paint(&mut self, cx: &mut C, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        // The search field.
        let on = cx.focused;
        c.rrect(PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0, t.radius.min(12.0), t.surface_2);
        c.border(PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0, t.radius.min(12.0), 1.0, if on { t.line_strong } else { t.line });
        c.text(PAD + 4.0, 33.0, "\u{f0349}", icon(17.0), t.muted);
        self.hits.push([PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0], Hit::Find);
        let f = ui(&t, t.fs_body, false);
        self.find.paint(c, &t, f, PAD + 34.0, 33.0 - f.size * 0.7, w - 2.0 * PAD - 70.0, on, "Search YouTube", t.text);
        if !self.find.text().is_empty() {
            centred(c, w - PAD - 10.0, 33.0, "\u{f0156}", icon(15.0), t.muted);
            self.hits.push([w - PAD - 28.0, 14.0, 36.0, 38.0], Hit::Clear);
        }
        let mut y = HEAD_H;
        y += now::paint(self, cx, c, &t, y, w, h);
        self.list(c, &t, y, h - FOOT_H, w);
        c.rect(PAD, h - FOOT_H, w - 2.0 * PAD, t.border.max(1.0), t.line);
        let sf = ui(&t, t.fs_small, false);
        let (s, col) = match &self.note {
            Some(n) => (n.as_str(), t.warn),
            // Whole hints only: a narrow window (half of a dual view) shows fewer of them.
            None if self.query().is_empty() => {
                let all = [
                    "type to search YouTube · enter plays · space pause · ←→ seek 10 s · del removes from the queue",
                    "type to search · enter plays · space pause · ←→ seek · del removes",
                    "enter plays · space pause · del removes",
                ];
                let fits = all.iter().find(|s| c.measure(s, sf) <= w - 2.0 * PAD);
                (*fits.unwrap_or(&all[2]), t.faint)
            }
            None => ("enter plays the track and the ones after it · ↑↓ move · esc back to the queue", t.faint),
        };
        let s = fit(c, s, sf, w - 2.0 * PAD);
        c.text(PAD, h - FOOT_H / 2.0, &s, sf, col);
    }

    fn moving(&self) -> bool {
        self.geo.is_some()
    }

    fn over(&mut self, cx: &mut C, c: &mut Canvas) {
        let Some(g) = self.geo else { return };
        let to = self.now.as_ref().filter(|n| n.playing).and_then(|n| n.stream.as_ref());
        if self.viz.advance(to) {
            cx.animate();
        }
        let t = cx.theme;
        viz::paint(c, &t, &g, &self.viz.view());
    }

    fn key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        cx.redraw();
        let sel = self.sel as i64;
        let empty = self.find.text().is_empty();
        let plain = !cx.mods.ctrl && !cx.mods.alt;
        match e.keysym {
            Keysym::Down => self.move_to(sel + 1),
            Keysym::Up => self.move_to(sel - 1),
            Keysym::Page_Down => self.move_to(sel + 8),
            Keysym::Page_Up => self.move_to(sel - 8),
            Keysym::Home if empty => self.move_to(0),
            Keysym::End if empty => self.move_to(i64::MAX),
            Keysym::Escape => {
                self.find.set("");
                self.edited(cx);
            }
            Keysym::Return | Keysym::KP_Enter if !repeat => {
                // What was typed isn't searched for yet: at once instead of after the pause.
                let q = self.query();
                if !q.is_empty() && q != self.found && self.error.is_none() { self.search(cx) } else { self.press(cx, self.sel) }
            }
            Keysym::space if empty && plain => {
                if !repeat && self.kept && !self.now.as_ref().is_some_and(|n| n.playing) {
                    link::tell(&mut self.tunes, json!({ "cmd": "jump" }));
                } else if !repeat {
                    link::act(cx, "media.control", json!({ "cmd": "play-pause", "osd": false }));
                }
            }
            Keysym::Left | Keysym::Right if empty && plain => {
                let by = if e.keysym == Keysym::Left { -SEEK } else { SEEK };
                link::act(cx, "media.seek", json!({ "by": by }));
            }
            Keysym::Delete if empty => self.remove(self.sel),
            _ => match self.find.key(e, cx.mods) {
                Edit::Changed => self.edited(cx),
                Edit::Copy(s) => cx.copy_text(s),
                Edit::Cut(s) => {
                    cx.copy_text(s);
                    self.edited(cx);
                }
                Edit::Paste => cx.paste(),
                _ => {}
            },
        }
    }

    fn pasted(&mut self, cx: &mut C, p: Paste) {
        if let Paste::Text(s) = p {
            self.find.insert(s.lines().next().unwrap_or("").trim());
            self.edited(cx);
            cx.redraw();
        }
    }

    fn pointer(&mut self, cx: &mut C, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1.clone());
        match p {
            Pointer::Press { button: BTN_LEFT, clicks } => match hit {
                Some(Hit::Row(i)) => {
                    self.sel = i;
                    self.press(cx, i);
                }
                Some(Hit::Remove(i)) => self.remove(i),
                Some(Hit::Find) => self.find.press(x, y, clicks, cx.mods.shift),
                Some(Hit::Clear) => {
                    self.find.set("");
                    self.edited(cx);
                }
                Some(Hit::Control(cmd)) => link::act(cx, "media.control", json!({ "cmd": cmd, "osd": false })),
                Some(Hit::Bar(b, bx, bw)) => {
                    self.drag = Some((b, bx, bw, 0.0));
                    self.bar_at(x);
                }
                None => {}
            },
            Pointer::Release { button: BTN_LEFT } => match self.drag.take() {
                Some((Bar::Seek, _, _, k)) => {
                    // Shown at once; luneod says the real place in a moment.
                    if let Some(n) = &mut self.now {
                        (n.position, self.now_at) = (k * n.length, Instant::now());
                    }
                    link::act(cx, "media.seek", json!({ "to": k }));
                }
                Some((Bar::Volume, _, _, k)) => link::act(cx, "media.volume", json!({ "percent": k * 100.0 })),
                None => return,
            },
            Pointer::Scroll { dy, .. } if dy != 0.0 => self.scroll = (self.scroll + dy).clamp(0.0, self.max),
            Pointer::Leave => self.hover = None,
            Pointer::Move if self.drag.is_some() => self.bar_at(x),
            Pointer::Move => {
                cx.cursor(match hit {
                    Some(Hit::Find) => Shape::Text,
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
        if on {
            hello(cx);
        }
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (920, 800)
    }
}

/// This app's settings; they may have changed.
fn hello(cx: &C) {
    cx.spawn(
        || desk::luneod("app.hello", json!({ "app": "music" }), Some(Duration::from_secs(1))),
        |a: &mut Music, cx, h| {
            if let Ok(h) = h {
                a.settings(&h["settings"]);
            }
            cx.redraw();
        },
    );
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120) = (false, 120);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "-h" | "--help" => {
                println!("usage: luneo-music [--theme T] [--override K=V]… [--scale120 N]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if !given {
        theme = desk::theme().unwrap_or_default();
    }
    let o = Options { app_id: "luneo-music", title: "Music".into(), min_size: Some((420, 360)), theme: theme.theme(), scale120, image_budget: 8 << 20 };
    luneo_kit::run(o, |cx| {
        hello(cx);
        link::start(cx);
        Ok(Music::new())
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-music: {e}");
        std::process::exit(1);
    }
}
