//! luneo-podcasts: the podcasts in their own window. Subscriptions, playback and downloads belong to luneo-pod
//! (link.rs), which plays on without this window.
//!
//! `luneo-podcasts [--feed ID | --now] [--theme T] [--override K=V]… [--scale120 N]`

mod bar;
mod link;
mod model;
mod page;
mod side;

use std::time::{Duration, Instant};

use luneo_kit::draw::{centred, fit, icon, mix, tint, ui};
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs, inside};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use serde_json::{Value, json};

use crate::model::{Details, Ep, Feed, Found, Lists, Playing};

pub const APP_ID: &str = "luneo-podcasts";
/// Below this window width there is one column.
const NARROW: f32 = 700.0;
pub const SIDE_W: f32 = 320.0;
pub const BAR_H: f32 = 76.0;
/// Episodes fetched at once.
const PAGE: usize = 100;
/// Back and forward in seconds.
pub const BACK: f64 = -15.0;
pub const ON: f64 = 30.0;

#[derive(Clone, PartialEq, Debug)]
pub enum Page {
    New,
    Feed(i64),
    Episode(i64),
    Find,
}

/// What a click hits.
#[derive(Clone, PartialEq, Debug)]
pub enum Hit {
    Find,
    ClearFind,
    Go(Page),
    Back,
    Play(i64),
    Enqueue(i64),
    Dequeue(i64),
    Download(i64),
    Undownload(i64),
    Heard(i64, bool),
    Toggle,
    Skip(f64),
    Next,
    /// The progress line at this place and width.
    Seek(f32, f32),
    At(f64),
    Silence,
    Subscribe(i64, bool),
    Found(usize),
    Address,
    Link(String),
    Transcript,
    Refresh,
    Import,
    Export,
    ClearNote,
}

pub struct Podcasts {
    pub pod: link::Pod,
    pub lists: Lists,
    pub ready: bool,
    pub page: Page,
    /// Where back leads, with the scroll position.
    pub trail: Vec<(Page, f32)>,
    pub feed: Feed,
    pub episodes: Vec<Ep>,
    more: bool,
    pub details: Option<Details>,
    pub transcript: Option<Vec<(f64, String)>>,
    /// The transcript was asked for.
    pub reading: bool,
    pub playing: Playing,
    /// Chapters of what plays, for the bar.
    pub now: Option<Details>,
    pub find: Input,
    pub finding: bool,
    pub found: Vec<Found>,
    pub found_eps: Vec<Ep>,
    /// Which search the answers belong to.
    search: u64,
    pub searching: bool,
    pub busy: Option<String>,
    /// Enter came before the results of what was typed: the first of them opens.
    enter: bool,
    pub scroll: f32,
    pub max: f32,
    pub side_scroll: f32,
    pub side_max: f32,
    /// Rows the arrow keys reach: hit, top and bottom in the page.
    pub rows: Vec<(Hit, f32, f32)>,
    pub sel: Option<usize>,
    follow: bool,
    pub hits: Hits<Hit>,
    pub hover: Option<Hit>,
    /// The pointer, for what shows on the row under it.
    pub at: (f32, f32),
    press: Option<(f32, f32, Hit)>,
    /// Dragging the progress line: the place it would go to.
    pub dragging: Option<f64>,
    pub note: Option<String>,
    note_at: Instant,
    shown_note: Option<String>,
    pub help: bool,
    /// Opened to show what plays (the panel's player, a notification).
    want_now: bool,
}

/// An error as a sentence.
pub fn sentence(e: &str) -> String {
    let mut c = e.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
}

impl Podcasts {
    fn new(page: Page) -> Podcasts {
        Podcasts {
            pod: link::Pod::default(), lists: Lists::default(), ready: false, page, trail: Vec::new(), feed: Feed::default(), episodes: Vec::new(), more: false,
            details: None, transcript: None, reading: false, playing: Playing::default(), now: None, find: Input::new(1), finding: false, found: Vec::new(),
            found_eps: Vec::new(), search: 0, searching: false, busy: None, enter: false, scroll: 0.0, max: 0.0, side_scroll: 0.0, side_max: 0.0, rows: Vec::new(), sel: None,
            follow: false, hits: Hits::default(), hover: None, at: (-1.0, -1.0), press: None, dragging: None, note: None, note_at: Instant::now(), shown_note: None,
            help: false, want_now: false,
        }
    }

    pub fn narrow(&self, cx: &Cx<Self>) -> bool {
        cx.size().0 < NARROW
    }

    fn connected(&mut self, cx: &mut Cx<Self>) {
        self.note = None;
        self.pod.tell(json!({ "cmd": "hello" }));
        self.reload(cx);
        self.load_page();
    }

    fn reload(&mut self, _: &mut Cx<Self>) {
        self.pod.ask(json!({ "cmd": "lists" }), |a, cx, v| {
            if let Ok(l) = serde_json::from_value(v) {
                a.lists = l;
                // Nothing subscribed yet: what is typed is a search.
                if !a.ready && a.lists.feeds.is_empty() && a.page == Page::New {
                    a.finding = true;
                }
                a.ready = true;
                cx.show();
            }
        });
    }

    fn event(&mut self, cx: &mut Cx<Self>, v: Value) {
        match v["ev"].as_str().unwrap_or("") {
            "player" => {
                let before = self.playing.id;
                self.playing = serde_json::from_value(v).unwrap_or_default();
                if let Some(id) = self.playing.id.filter(|_| std::mem::take(&mut self.want_now)) {
                    self.go(Page::Episode(id));
                }
                if self.playing.id != before {
                    self.now = None;
                    self.load_now();
                    // The page of what played moves on with it.
                    if let (Some(b), Some(n)) = (before, self.playing.id)
                        && self.page == Page::Episode(b)
                    {
                        self.page = Page::Episode(n);
                        self.open_page();
                    }
                    let t = self.playing.id.map_or("Podcasts".into(), |_| format!("{} · Podcasts", self.playing.title));
                    cx.set_title(&t);
                }
            }
            "changed" => {
                self.reload(cx);
                self.load_page();
            }
            "episode" => {
                self.load_now();
                self.load_page();
            }
            "download" => {
                let (id, part) = (v["id"].as_i64().unwrap_or(0), v["part"].as_f64().unwrap_or(0.0));
                if let Some(l) = self.lists.loading.iter_mut().find(|l| l.0 == id) {
                    l.1 = part;
                }
            }
            "note" => self.note = v["text"].as_str().map(String::from),
            "show" => {
                if let Some(f) = v["feed"].as_i64() {
                    self.go(Page::Feed(f));
                } else if let Some(id) = self.playing.id.filter(|_| v["now"] == true) {
                    self.go(Page::Episode(id));
                }
            }
            _ => {}
        }
    }

    fn load_now(&mut self) {
        let Some(id) = self.playing.id else { return };
        self.pod.ask(json!({ "cmd": "episode", "id": id }), move |a, _, v| {
            if a.playing.id == Some(id) {
                a.now = serde_json::from_value(v).ok();
            }
        });
    }

    /// Fetches what the page shows (again); what is there stays until then.
    fn load_page(&mut self) {
        match self.page {
            Page::Feed(id) => {
                self.pod.ask(json!({ "cmd": "feed", "id": id }), move |a, _, v| {
                    if a.page == Page::Feed(id) && v["ok"] == true {
                        a.feed = serde_json::from_value(v).unwrap_or_default();
                    }
                });
                let n = self.episodes.len().max(PAGE);
                self.pod.ask(json!({ "cmd": "episodes", "id": id, "n": n }), move |a, _, v| {
                    if a.page == Page::Feed(id) {
                        a.episodes = serde_json::from_value(v["episodes"].clone()).unwrap_or_default();
                        a.more = a.episodes.len() == n;
                    }
                });
            }
            Page::Episode(id) => self.pod.ask(json!({ "cmd": "episode", "id": id }), move |a, _, v| {
                if a.page == Page::Episode(id) && v["ok"] == true {
                    a.details = serde_json::from_value(v).ok();
                }
            }),
            _ => {}
        }
    }

    /// The end of a podcast's list comes near: the next episodes.
    fn load_more(&mut self) {
        let Page::Feed(id) = self.page else { return };
        if !std::mem::take(&mut self.more) {
            return;
        }
        let from = self.episodes.len();
        self.pod.ask(json!({ "cmd": "episodes", "id": id, "from": from, "n": PAGE }), move |a, _, v| {
            if a.page == Page::Feed(id) && a.episodes.len() == from {
                let e: Vec<Ep> = serde_json::from_value(v["episodes"].clone()).unwrap_or_default();
                a.more = e.len() == PAGE;
                a.episodes.extend(e);
            }
        });
    }

    fn open_page(&mut self) {
        (self.scroll, self.sel) = (0.0, None);
        self.transcript = None;
        self.reading = false;
        self.finding = self.page == Page::Find;
        match self.page {
            Page::Feed(id) => {
                self.episodes.clear();
                // Name and cover at once, the rest follows.
                self.feed = self.lists.feeds.iter().find(|f| f.id == id).cloned().unwrap_or_default();
                self.feed.sub = self.feed.id != 0;
            }
            Page::Episode(id) => {
                let l = &self.lists;
                let known = l.started.iter().chain(&l.fresh).chain(&l.queue).chain(&l.downloads).chain(&self.episodes).chain(&self.found_eps).find(|e| e.id == id);
                self.details = self.now.clone().filter(|n| n.ep.id == id).or(known.map(|e| Details { ep: e.clone(), ..Default::default() }));
            }
            _ => {}
        }
        self.load_page();
    }

    pub fn go(&mut self, p: Page) {
        if p == self.page {
            return;
        }
        let old = std::mem::replace(&mut self.page, p);
        // From the left column a page is a new beginning.
        if matches!(self.page, Page::New | Page::Find) {
            self.trail.clear();
        }
        self.trail.push((old, self.scroll));
        self.open_page();
    }

    fn back(&mut self) {
        let (p, y) = self.trail.pop().unwrap_or((Page::New, 0.0));
        self.page = p;
        self.open_page();
        // Lists that are there already keep their place.
        self.scroll = y;
    }

    fn typed(&mut self, cx: &mut Cx<Self>) {
        self.search += 1;
        self.sel = None;
        self.scroll = 0.0;
        self.enter = false;
        // One that is still opening for the text before doesn't come up any more.
        self.busy = None;
        let q = self.find.text().trim().to_string();
        if q.is_empty() {
            self.found.clear();
            self.found_eps.clear();
            self.searching = false;
            if self.page == Page::Find {
                self.back();
                self.finding = true;
            }
            return;
        }
        if self.page != Page::Find {
            self.go(Page::Find);
        }
        self.finding = true;
        let n = self.search;
        if model::address(&q).is_some() {
            self.found.clear();
            self.found_eps.clear();
            self.searching = false;
            return;
        }
        self.pod.ask(json!({ "cmd": "find", "q": q }), move |a, _, v| {
            if a.search == n {
                a.found_eps = serde_json::from_value(v["episodes"].clone()).unwrap_or_default();
            }
        });
        self.searching = true;
        // What the list still shows belongs to the text before.
        self.found_eps.clear();
        cx.after(Duration::from_millis(350), move |a: &mut Podcasts, cx| {
            if a.search != n {
                return;
            }
            a.pod.ask(json!({ "cmd": "search", "q": q }), move |a, cx, v| {
                if a.search != n {
                    return;
                }
                a.searching = false;
                a.sel = None;
                a.found = serde_json::from_value(v["results"].clone()).unwrap_or_default();
                if v["ok"] != true {
                    a.note = Some(format!("No search in the directory: {}", v["error"].as_str().unwrap_or("no answer")));
                }
                if std::mem::take(&mut a.enter) {
                    a.first_hit(cx);
                }
            });
            cx.redraw();
        });
    }

    /// Enter in the search without a picked row: the best match of what is typed now, once it is there.
    fn first_hit(&mut self, cx: &mut Cx<Self>) {
        let h = if model::address(self.find.text()).is_some() {
            Hit::Address
        } else if let Some(i) = self.lists.feeds.iter().position(|f| model::has(&f.title, self.find.text())) {
            Hit::Go(Page::Feed(self.lists.feeds[i].id))
        } else if self.searching {
            self.enter = true;
            return;
        } else if !self.found.is_empty() {
            Hit::Found(0)
        } else if let Some(e) = self.found_eps.first() {
            Hit::Play(e.id)
        } else {
            return;
        };
        self.click(cx, h);
    }

    fn clear_find(&mut self) {
        self.search += 1;
        self.find.set("");
        self.found.clear();
        self.found_eps.clear();
        self.finding = false;
        self.searching = false;
        if self.page == Page::Find {
            self.back();
            self.finding = false;
        }
        self.trail.retain(|p| p.0 != Page::Find);
    }

    /// Shows the podcast at an address.
    fn open_url(&mut self, url: String) {
        self.busy = Some(url.clone());
        self.pod.ask(json!({ "cmd": "open", "url": url }), move |a, _, v| {
            // Another one was picked meanwhile.
            if a.busy.as_ref() != Some(&url) {
                return;
            }
            a.busy = None;
            match v["id"].as_i64() {
                Some(id) => a.go(Page::Feed(id)),
                None => a.note = Some(format!("Can't open this podcast: {}", v["error"].as_str().unwrap_or("no answer"))),
            }
        });
    }

    fn import(&mut self, cx: &mut Cx<Self>) {
        let ask = || link::luneod("app.pick", json!({ "title": "Import podcasts (OPML)", "app": "podcasts" }), None);
        cx.spawn(ask, |a: &mut Podcasts, cx, r| {
            match r {
                Ok(v) => {
                    if let Some(p) = v["files"][0].as_str() {
                        a.import_file(p.to_string());
                    }
                }
                Err(e) => a.note = Some(format!("No file dialog ({e}); a file can be dropped here")),
            }
            cx.redraw();
        });
    }

    fn import_file(&mut self, path: String) {
        self.pod.ask(json!({ "cmd": "import", "path": path }), |a, _, v| {
            a.note = Some(match (v["added"].as_i64(), v["listed"].as_i64()) {
                (Some(0), Some(n)) => format!("Nothing new in this list ({n} podcasts)"),
                (Some(1), _) => "1 podcast added".into(),
                (Some(n), _) => format!("{n} podcasts added"),
                _ => format!("Not imported: {}", v["error"].as_str().unwrap_or("no answer")),
            });
        });
    }

    fn export(&mut self) {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let out = luneo_proto::spawn::command("xdg-user-dir").arg("DOWNLOAD").output().ok();
        let dir = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|d| std::path::Path::new(d).is_dir());
        let dir = dir.map_or_else(|| home.clone(), Into::into);
        let name = |n: u32| dir.join(if n == 0 { "podcasts.opml".into() } else { format!("podcasts-{n}.opml") });
        let Some(p) = (0..1000).map(name).find(|p| !p.exists()) else { return };
        let shown = p.strip_prefix(&home).map_or(p.display().to_string(), |r| format!("~/{}", r.display()));
        self.pod.ask(json!({ "cmd": "export", "path": p }), move |a, _, v| {
            a.note = Some(match v["written"].as_i64() {
                Some(n) => format!("{n} podcasts saved to {shown}"),
                None => format!("Not saved: {}", v["error"].as_str().unwrap_or("no answer")),
            });
        });
    }

    /// Opens a link. Test hook: `LUNEO_OPEN_CMD` gets it instead.
    fn open_link(&mut self, cx: &mut Cx<Self>, url: String) {
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return;
        }
        let cmd = std::env::var_os("LUNEO_OPEN_CMD").unwrap_or_else(|| "xdg-open".into());
        cx.spawn(
            move || luneo_proto::spawn::command(cmd).arg(url).stdin(std::process::Stdio::null()).status(),
            |a: &mut Podcasts, cx, r| {
                if !r.is_ok_and(|s| s.success()) {
                    a.note = Some("No app opened it".into());
                    cx.redraw();
                }
            },
        );
    }

    fn click(&mut self, cx: &mut Cx<Self>, h: Hit) {
        let mut cmd = |name: &str, id: i64| self.pod.tell(json!({ "cmd": name, "id": id }));
        match h {
            Hit::Find | Hit::Seek(..) => {}
            Hit::ClearFind => self.clear_find(),
            Hit::Go(p) => {
                self.finding = false;
                self.go(p);
            }
            Hit::Back => self.back(),
            Hit::Play(id) if self.playing.id == Some(id) => self.pod.tell(json!({ "cmd": "pause" })),
            Hit::Play(id) => cmd("play", id),
            Hit::Enqueue(id) => cmd("enqueue", id),
            Hit::Dequeue(id) => cmd("dequeue", id),
            Hit::Download(id) => cmd("download", id),
            Hit::Undownload(id) => cmd("undownload", id),
            Hit::Heard(id, on) => self.pod.tell(json!({ "cmd": "heard", "id": id, "on": on })),
            Hit::Toggle => self.pod.tell(json!({ "cmd": "pause" })),
            Hit::Skip(by) => self.pod.tell(json!({ "cmd": "seek", "by": by })),
            Hit::Next => self.pod.tell(json!({ "cmd": "next" })),
            Hit::At(t) => {
                // A chapter of an episode that doesn't play starts it there.
                if let Page::Episode(id) = self.page {
                    self.pod.tell(json!({ "cmd": "play", "id": id, "at": t }));
                }
            }
            Hit::Silence => self.pod.tell(json!({ "cmd": "silence", "on": !self.playing.silence })),
            Hit::Subscribe(id, on) => self.pod.tell(json!({ "cmd": "subscribe", "id": id, "on": on })),
            Hit::Found(i) => {
                if let Some(f) = self.found.get(i) {
                    self.open_url(f.url.clone());
                }
            }
            Hit::Address => {
                if let Some(u) = model::address(self.find.text()) {
                    self.open_url(u);
                }
            }
            Hit::Link(u) => self.open_link(cx, u),
            Hit::Transcript => {
                self.reading = !self.reading;
                if let (true, None, Page::Episode(id)) = (self.reading, &self.transcript, &self.page) {
                    let id = *id;
                    self.pod.ask(json!({ "cmd": "transcript", "id": id }), move |a, _, v| {
                        if a.page != Page::Episode(id) {
                            return;
                        }
                        a.transcript = serde_json::from_value(v["lines"].clone()).ok().filter(|l: &Vec<_>| !l.is_empty());
                        if a.transcript.is_none() {
                            a.reading = false;
                            a.note = Some(format!("No transcript: {}", v["error"].as_str().unwrap_or("it is empty")));
                        }
                    });
                }
            }
            Hit::Refresh => self.pod.tell(json!({ "cmd": "refresh" })),
            Hit::Import => self.import(cx),
            Hit::Export => self.export(),
            Hit::ClearNote => self.note = None,
        }
    }

    /// The episode the keys work on: the picked row, else the page's own.
    fn target(&self) -> Option<i64> {
        match self.sel.and_then(|i| self.rows.get(i)).map(|r| &r.0) {
            Some(Hit::Go(Page::Episode(id))) => Some(*id),
            Some(_) => None,
            None => if let Page::Episode(id) = self.page { Some(id) } else { None },
        }
    }

    pub fn known(&self, id: i64) -> Option<&Ep> {
        let l = &self.lists;
        self.episodes.iter().chain(&l.started).chain(&l.fresh).chain(&l.queue).chain(&l.downloads).chain(&self.found_eps).find(|e| e.id == id)
            .or(self.details.as_ref().map(|d| &d.ep).filter(|e| e.id == id))
    }

    fn step(&mut self, down: bool) {
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        self.sel = Some(match (self.sel, down) {
            // The first row in view.
            (None, true) => self.rows.iter().position(|r| r.1 >= self.scroll).unwrap_or(0),
            (None, false) => n - 1,
            (Some(i), true) => (i + 1).min(n - 1),
            (Some(i), false) => i.saturating_sub(1),
        });
        self.follow = true;
    }

    /// Scrolls so the picked row is in view; `h`: height of the page.
    pub fn keep_in_view(&mut self, cx: &mut Cx<Self>, h: f32) {
        self.sel = self.sel.filter(|i| *i < self.rows.len());
        let mut y = self.scroll;
        if std::mem::take(&mut self.follow)
            && let Some(r) = self.sel.map(|i| &self.rows[i])
        {
            // Labels above the first rows come along.
            let top = if r.1 < 140.0 { 0.0 } else { r.1 - 12.0 };
            y = y.min(top).max(r.2 + 12.0 - h);
        }
        y = y.clamp(0.0, self.max);
        if y != self.scroll {
            self.scroll = y;
            cx.redraw();
        }
        if self.max - self.scroll < h {
            self.load_more();
        }
    }

    fn edited(&mut self, cx: &mut Cx<Self>, e: Edit) {
        let changed = matches!(e, Edit::Changed | Edit::Cut(_));
        match e {
            Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
            Edit::Paste => cx.paste(),
            _ => {}
        }
        if changed {
            self.typed(cx);
        }
    }

    fn cover_path(&self, name: &str) -> Option<std::path::PathBuf> {
        (!name.is_empty() && !name.contains('/')).then(|| self.lists.dir.join("covers").join(name))
    }

    /// A podcast's cover, or its initials.
    pub fn cover(&self, cx: &Cx<Self>, c: &mut Canvas, t: &Theme, r: [f32; 3], cover: &str, name: &str) {
        let [x, y, s] = r;
        let round = (s * 0.17).min(18.0);
        if let Some(p) = self.cover_path(cover) {
            let key = cx.images.file(&p);
            // Small covers share one size; it also stands in until a large one is loaded.
            let small = c.image_px(48.0, 48.0);
            if (s > 48.0 && c.image(x, y, s, s, round, key)) || c.image_scaled(x, y, s, s, round, key, small) {
                return;
            }
        }
        c.rrect(x, y, s, s, round, tint(name));
        if cover.is_empty() {
            let w: String = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(2).collect();
            centred(c, x + s / 2.0, y + s / 2.0, &w.to_uppercase(), ui(t, (s * 0.36).round(), true), Rgba(0, 0, 0, 150));
        }
    }

    fn press_seek(&mut self, x: f32, bx: f32, bw: f32) {
        self.dragging = Some(((x - bx) / bw).clamp(0.0, 1.0) as f64 * self.playing.secs);
    }

    /// A note goes by itself.
    fn age_note(&mut self, cx: &mut Cx<Self>) {
        if self.note != self.shown_note {
            self.shown_note = self.note.clone();
            self.note_at = Instant::now();
            if self.note.is_some() {
                cx.after(Duration::from_millis(6100), |a: &mut Podcasts, cx| {
                    if a.note_at.elapsed() >= Duration::from_secs(6) {
                        a.note = None;
                        cx.redraw();
                    }
                });
            }
        }
    }
}

impl luneo_kit::App for Podcasts {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        self.age_note(cx);
        c.rect(0.0, 0.0, w, h, t.surface);
        let narrow = self.narrow(cx);
        // The page of what plays has the controls itself.
        let bar = self.playing.id.is_some_and(|id| self.page != Page::Episode(id));
        let h = if bar { h - BAR_H } else { h };
        let x = if narrow { 0.0 } else { SIDE_W };
        page::paint(self, cx, c, &t, [x, 0.0, w - x, h], narrow);
        if !narrow {
            side::paint(self, cx, c, &t, SIDE_W, h);
        }
        if bar {
            bar::paint(self, cx, c, &t, [0.0, h, w, BAR_H], narrow);
        }
        if let Some(n) = self.note.clone() {
            let f = ui(&t, t.fs_body, false);
            let s = fit(c, &n, f, w - x - 80.0);
            let nw = c.measure(&s, f) + 32.0;
            let r = [x + (w - x - nw) / 2.0, h - 58.0, nw, 40.0];
            c.rrect(r[0], r[1], r[2], r[3], 12.0, t.surface_hi);
            c.border(r[0], r[1], r[2], r[3], 12.0, 1.0, t.line_strong);
            c.text(r[0] + 16.0, r[1] + 20.0, &s, f, t.text);
            self.hits.push(r, Hit::ClearNote);
        }
        if self.help {
            page::help(c, &t, w, h);
        }
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        cx.redraw();
        if std::mem::take(&mut self.help) {
            return;
        }
        let m = cx.mods;
        match e.keysym {
            Keysym::F1 => {
                self.help = true;
                return;
            }
            Keysym::f | Keysym::k if m.ctrl => {
                self.finding = true;
                self.find.field.select_all();
                if self.narrow(cx) && !matches!(self.page, Page::New | Page::Find) {
                    self.go(Page::New);
                    self.finding = true;
                }
                return;
            }
            Keysym::Up | Keysym::Down if !m.alt => return self.step(e.keysym == Keysym::Down),
            Keysym::Page_Up | Keysym::Page_Down => {
                let d = cx.size().1 * 0.75;
                self.scroll = (self.scroll + if e.keysym == Keysym::Page_Down { d } else { -d }).clamp(0.0, self.max);
                self.sel = None;
                return;
            }
            Keysym::Escape => {
                if self.finding || self.page == Page::Find {
                    self.clear_find();
                } else if self.sel.is_some() {
                    self.sel = None;
                } else if self.page != Page::New {
                    self.back();
                }
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                if self.sel.is_none() && self.page == Page::Find {
                    return self.first_hit(cx);
                }
                if self.sel.is_none() && self.finding && !self.find.text().trim().is_empty() {
                    // Back to the results of the text that still stands there.
                    return self.typed(cx);
                }
                let h = self.sel.and_then(|i| self.rows.get(i)).map(|r| r.0.clone());
                match h {
                    // Enter plays; a page opens by the right arrow.
                    Some(Hit::Go(Page::Episode(id))) => self.click(cx, Hit::Play(id)),
                    Some(h) => self.click(cx, h),
                    None => {}
                }
                return;
            }
            _ => {}
        }
        if self.finding {
            let r = self.find.key(e, m);
            return self.edited(cx, r);
        }
        let id = self.target();
        let ep = id.and_then(|i| self.known(i)).cloned();
        let loading = |a: &Self, i: i64| a.lists.loading.iter().any(|l| l.0 == i);
        let h = match e.keysym {
            Keysym::space => match (self.playing.id, id) {
                (None, Some(i)) => Hit::Play(i),
                _ => Hit::Toggle,
            },
            Keysym::Left if m.alt => Hit::Back,
            Keysym::BackSpace => Hit::Back,
            Keysym::Left => Hit::Skip(BACK),
            Keysym::Right => match self.sel.and_then(|i| self.rows.get(i)) {
                Some(r) => r.0.clone(),
                None => Hit::Skip(ON),
            },
            Keysym::n if !m.ctrl => Hit::Next,
            Keysym::p if !m.ctrl => match self.playing.id {
                Some(i) => Hit::Go(Page::Episode(i)),
                None => return,
            },
            Keysym::s if !m.ctrl => Hit::Silence,
            Keysym::r | Keysym::F5 => Hit::Refresh,
            Keysym::q if !m.ctrl => match id {
                Some(i) if self.lists.queue.iter().any(|e| e.id == i) => Hit::Dequeue(i),
                Some(i) => Hit::Enqueue(i),
                None => return,
            },
            Keysym::d if !m.ctrl => match ep {
                Some(e) if e.file || loading(self, e.id) => Hit::Undownload(e.id),
                Some(e) => Hit::Download(e.id),
                None => return,
            },
            Keysym::h if !m.ctrl => match ep {
                Some(e) => Hit::Heard(e.id, !e.heard),
                None => return,
            },
            Keysym::slash => {
                self.finding = true;
                return;
            }
            Keysym::v if m.ctrl => {
                // An address in the clipboard goes into the search.
                self.finding = true;
                return cx.paste();
            }
            _ => return,
        };
        self.click(cx, h);
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        self.at = (x, y);
        match p {
            Pointer::Move => {
                match self.press.as_ref().map(|p| &p.2) {
                    Some(Hit::Seek(bx, bw)) => {
                        let (bx, bw) = (*bx, *bw);
                        self.press_seek(x, bx, bw);
                        return cx.redraw();
                    }
                    Some(Hit::Find) => {
                        self.find.drag(x, y);
                        return cx.redraw();
                    }
                    _ => {}
                }
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                if h != self.hover {
                    cx.cursor(match h {
                        None => Shape::Default,
                        Some(Hit::Find) => Shape::Text,
                        Some(_) => Shape::Pointer,
                    });
                    self.hover = h;
                    cx.redraw();
                }
            }
            Pointer::Leave => {
                self.at = (-1.0, -1.0);
                self.hover = None;
                cx.redraw();
            }
            Pointer::Press { button: 0x110, clicks } => {
                self.help = false;
                let h = self.hits.at(x, y).map(|h| h.1.clone());
                match &h {
                    Some(Hit::Find) => {
                        self.finding = true;
                        self.find.press(x, y, clicks, cx.mods.shift);
                    }
                    Some(Hit::Seek(bx, bw)) => self.press_seek(x, *bx, *bw),
                    _ => {}
                }
                self.press = h.map(|h| (x, y, h));
                cx.redraw();
            }
            // The mouse's back button.
            Pointer::Press { button: 0x113, .. } => {
                if self.page != Page::New {
                    self.back();
                }
                cx.redraw();
            }
            Pointer::Release { button: 0x110 } => {
                cx.redraw();
                let Some((px, py, h)) = self.press.take() else { return };
                if let Some(to) = self.dragging.take() {
                    self.playing.pos = to;
                    return self.pod.tell(json!({ "cmd": "seek", "to": to }));
                }
                let moved = (x - px).abs().max((y - py).abs()) > 6.0;
                if !moved && self.hits.at(x, y).is_some_and(|q| q.1 == h) {
                    self.click(cx, h);
                }
            }
            Pointer::Scroll { dy, .. } => {
                if x < SIDE_W && !self.narrow(cx) {
                    self.side_scroll = (self.side_scroll + dy).clamp(0.0, self.side_max);
                } else {
                    self.scroll = (self.scroll + dy).clamp(0.0, self.max);
                }
                cx.redraw();
            }
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {
        match p {
            Paste::Text(s) => {
                self.finding = true;
                self.find.insert(s.trim());
                self.typed(cx);
            }
            p => self.dropped(cx, 0.0, 0.0, p),
        }
        cx.redraw();
    }

    fn drag_over(&mut self, _: &mut Cx<Self>, _: Option<(f32, f32)>) -> bool {
        true
    }

    /// A list of podcasts (OPML), or a feed's address.
    fn dropped(&mut self, cx: &mut Cx<Self>, _: f32, _: f32, p: Paste) {
        match p {
            Paste::Files(f) => {
                if let Some(p) = f.first() {
                    self.import_file(p.to_string_lossy().into_owned());
                }
            }
            Paste::Text(s) => {
                if let Some(u) = model::address(&s) {
                    self.open_url(u);
                }
            }
            Paste::Picture(..) => {}
        }
        cx.redraw();
    }

    fn focus(&mut self, cx: &mut Cx<Self>, on: bool) {
        if on {
            // The theme may have changed.
            cx.spawn(link::theme, |_: &mut Podcasts, cx, t| {
                if let Some(t) = t {
                    cx.theme = t.theme();
                    cx.redraw();
                }
            });
        }
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1180, 820)
    }
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120, mut page) = (false, 120, Page::New);
    let mut now = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "--feed" => page = Page::Feed(args.next().and_then(|s| s.parse().ok()).ok_or("--feed needs a number")?),
            "--now" => now = true,
            "-h" | "--help" => {
                println!("usage: luneo-podcasts [--feed ID | --now] [--theme T] [--override K=V]… [--scale120 N]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if !given {
        theme = link::theme().unwrap_or_default();
    }
    let o = Options {
        app_id: APP_ID,
        title: "Podcasts".into(),
        min_size: Some((380, 420)),
        theme: theme.theme(),
        scale120,
        image_budget: 48 << 20,
    };
    luneo_kit::run(o, |cx| {
        // The first frame already has its content (at most this wait).
        cx.hold(Duration::from_millis(150));
        link::start(cx);
        let mut a = Podcasts::new(page);
        a.want_now = now;
        Ok(a)
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-podcasts: {e}");
        std::process::exit(1);
    }
}
