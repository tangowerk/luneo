//! luneo-pod: luneo's podcasts without a window. It keeps subscriptions, positions and downloads, plays through
//! mpv and answers the Podcasts window and luneod over a socket (JSON lines). It ends by itself when no window is
//! open and nothing plays.
//!
//! `luneo-pod`          the service (started by luneo_proto::apps::start)
//! `luneo-pod --check`  fetches the subscribed feeds once and prints a toast for new episodes, one JSON line each (luneod, hourly)

mod feed;
mod net;
mod player;
mod store;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use player::{News, Player};
use store::Store;

pub enum Ev {
    Client(UnixStream),
    Line(u64, String),
    Gone(u64),
    Mpv(u64, Option<Value>),
    /// The result of a job on a thread.
    Do(Box<dyn FnOnce(&mut Pod) + Send>),
    Term,
}

/// Of the unit and the socket.
const NAME: &str = "luneo-pod";
/// More new episodes than this at once (after a holiday) end in one toast for the rest.
const TOASTS: usize = 6;
/// Feeds fetched at once.
const FETCH: usize = 6;
/// Without a window and with nothing to do the service stays this long.
const LINGER: Duration = Duration::from_secs(4);
/// A paused episode without a window waits this long for the play key.
const PAUSED: Duration = Duration::from_secs(600);
/// A window that opens fetches the feeds again after this.
const STALE: i64 = 600;
const SAVE: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(1);

pub struct Pod {
    store: Store,
    tx: Sender<Ev>,
    clients: HashMap<u64, UnixStream>,
    next: u64,
    player: Option<Player>,
    runs: u64,
    silence: bool,
    downloads: HashMap<i64, (Arc<AtomicBool>, f64)>,
    /// Feeds whose cover is being fetched.
    covers: HashSet<i64>,
    /// Feeds still being fetched.
    fetching: usize,
    jobs: usize,
    dirty: bool,
    /// Paused as the index says it (None: nothing plays).
    was_paused: Option<bool>,
    /// Since when there is nothing to do (no window, nothing plays).
    quiet: Instant,
    saved: Instant,
    /// When mpv is asked for its position again.
    tick: Instant,
}

type Answer = Result<Value, String>;

fn db(e: rusqlite::Error) -> String {
    format!("podcasts.db: {e}")
}

impl Pod {
    /// Runs `f` on a thread and `done` with its result here.
    fn job<T: Send + 'static>(&mut self, f: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut Pod, T) + Send + 'static) {
        self.jobs += 1;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let r = f();
            let _ = tx.send(Ev::Do(Box::new(move |p| {
                p.jobs -= 1;
                done(p, r);
            })));
        });
    }

    fn tell(&mut self, v: &Value) {
        let line = format!("{v}\n");
        // A window that doesn't read any more is dropped; it connects again.
        self.clients.retain(|_, c| c.write_all(line.as_bytes()).is_ok());
    }

    fn note(&mut self, s: impl Into<String>) {
        let s = s.into();
        self.tell(&json!({ "ev": "note", "text": s }));
    }

    fn reply(&mut self, client: u64, req: &Value, r: Answer) {
        let ok = r.is_ok();
        let mut v = match r {
            Ok(v) if v.is_object() => v,
            Ok(_) => json!({}),
            Err(e) => json!({ "error": e }),
        };
        v["ok"] = json!(ok);
        v["ev"] = json!("reply");
        v["req"] = req.clone();
        if let Some(c) = self.clients.get_mut(&client)
            && writeln!(c, "{v}").is_err()
        {
            self.clients.remove(&client);
        }
    }

    fn state(&self) -> Value {
        match &self.player {
            Some(p) => json!({ "ev": "player", "id": p.cur.id, "feed": p.cur.feed, "title": p.cur.title, "podcast": p.cur.podcast, "cover": p.cur.cover,
                               "pos": p.pos, "secs": p.secs, "paused": p.paused, "buffering": p.buffering, "next": p.has_next(), "silence": self.silence }),
            None => json!({ "ev": "player", "id": null, "silence": self.silence }),
        }
    }

    fn show_state(&mut self) {
        if !self.clients.is_empty() {
            let v = self.state();
            self.tell(&v);
        }
    }

    fn lists(&self) -> Answer {
        let l = |r: store::Res<Vec<Value>>| r.map_err(db);
        let loads: Vec<Value> = self.downloads.iter().map(|(id, d)| json!([id, d.1])).collect();
        Ok(json!({ "feeds": l(self.store.feeds())?, "started": l(self.store.started(20))?, "fresh": l(self.store.fresh())?,
                   "queue": l(self.store.queue())?, "downloads": l(self.store.downloads())?, "loading": loads, "fetching": self.fetching,
                   "dir": self.store.dir }))
    }

    fn save(&mut self) {
        self.saved = Instant::now();
        if let Some(p) = &self.player
            && p.cur.id != 0
            && p.pos > 1.0
        {
            self.store.at(p.cur.id, p.pos, p.secs);
        }
    }

    fn play(&mut self, id: i64, at: Option<f64>) -> Result<(), String> {
        if let Some(p) = self.player.as_mut().filter(|p| p.cur.id == id) {
            if let Some(t) = at {
                p.seek(t);
            }
            p.pause(false);
            self.show_state();
            return Ok(());
        }
        let e = self.store.ep(id).map_err(|_| "this episode isn't there any more")?;
        if !feed::web(&e.url) {
            return Err("this episode has no sound".into());
        }
        self.save();
        if self.player.is_none() {
            self.runs += 1;
            self.player = Some(Player::start(self.runs, self.silence, &self.tx)?);
        }
        // From the very end it would be over at once.
        let from = at.unwrap_or(if e.secs > 60.0 && e.pos > e.secs - 20.0 { 0.0 } else { e.pos });
        self.store.at(id, from, 0.0);
        self.store.dequeue(id);
        let dir = self.store.dir.clone();
        if let Some(p) = &mut self.player {
            p.play(e, &dir, from);
        }
        self.dirty = true;
        self.show_state();
        Ok(())
    }

    /// Goes on with what was heard last.
    fn resume(&mut self) -> Result<(), String> {
        if let Some(p) = &mut self.player {
            p.pause(false);
            return Ok(());
        }
        let id = self.store.started(1).map_err(db)?.first().and_then(|e| e["id"].as_i64()).or(self.store.next_up());
        self.play(id.ok_or("nothing to continue")?, None)
    }

    fn stop(&mut self) {
        self.save();
        if let Some(p) = self.player.take() {
            p.quit();
            self.dirty = true;
        }
        self.show_state();
    }

    fn heard(&mut self, id: i64, on: bool) {
        if let Some(f) = self.store.heard(id, on) {
            let _ = std::fs::remove_file(f);
        }
        self.dirty = true;
    }

    fn mpv(&mut self, run: u64, v: Option<Value>) {
        let Some(p) = self.player.as_mut().filter(|p| p.run == run) else { return };
        let Some(v) = v else {
            // mpv is gone (killed, crashed).
            return self.stop();
        };
        let id = p.cur.id;
        match p.event(&v) {
            News::Nothing => {}
            News::State => {
                self.save();
                self.show_state();
                self.index();
            }
            News::Pos => {
                if self.saved.elapsed() >= SAVE {
                    self.save();
                }
                self.show_state();
            }
            News::Now(n) => {
                // The last position of the one before is what the tick saw.
                self.save();
                if let Ok(e) = self.store.ep(n) {
                    let at = e.pos;
                    self.store.at(n, at, 0.0);
                    if let Some(p) = &mut self.player {
                        p.show(e, at);
                    }
                }
                self.store.dequeue(n);
                self.dirty = true;
                self.show_state();
            }
            News::Heard => {
                if let Some(p) = &mut self.player {
                    p.pos = 0.0;
                }
                self.heard(id, true);
            }
            News::Failed(e) => {
                self.save();
                let title = self.player.as_ref().map(|p| p.cur.title.clone()).unwrap_or_default();
                eprintln!("luneo-pod: episode {id}: {e}");
                self.note(format!("“{title}” stopped: {e}"));
            }
            News::Done => {
                if let Some(p) = self.player.take() {
                    p.quit();
                }
                self.dirty = true;
                self.show_state();
            }
            News::Chapters(c) => {
                if self.store.details(id).is_ok_and(|d| d["chapters"].as_array().is_none_or(|a| a.is_empty())) {
                    self.store.set_chapters(id, &c);
                    self.tell(&json!({ "ev": "episode", "id": id }));
                }
            }
        }
    }

    /// Fetches feed `id`, or all subscribed ones.
    fn refresh(&mut self, id: Option<i64>) {
        if id.is_none() {
            if self.fetching > 0 {
                return;
            }
            self.store.set("refreshed", &store::now().to_string());
        }
        let todo = self.store.to_fetch(id).unwrap_or_default();
        self.fetching += todo.len();
        let n = todo.len().min(FETCH);
        let todo = Arc::new(Mutex::new(todo));
        for _ in 0..n {
            let (todo, tx) = (todo.clone(), self.tx.clone());
            std::thread::spawn(move || {
                loop {
                    let Some((id, url, etag, modified)) = todo.lock().ok().and_then(|mut t| t.pop()) else { return };
                    let r = net::feed(&url, &etag, &modified);
                    let done = move |p: &mut Pod| {
                        p.fetching -= 1;
                        p.fetched(id, r);
                    };
                    if tx.send(Ev::Do(Box::new(done))).is_err() {
                        return;
                    }
                }
            });
        }
        self.dirty = true;
    }

    fn fetched(&mut self, id: i64, r: Result<Option<net::Got>, String>) {
        // With the window open new episodes are seen there; else the next check tells of them.
        let quiet = !self.clients.is_empty();
        take(&mut self.store, id, r, quiet);
        self.want_cover(id);
        self.dirty = true;
    }

    fn want_cover(&mut self, id: i64) {
        let Some((url, name)) = self.store.cover_wanted(id) else { return };
        if !self.covers.insert(id) {
            return;
        }
        let to = self.store.dir.join("covers").join(&name);
        self.job(
            move || net::cover(&url, &to),
            move |p, r| {
                p.covers.remove(&id);
                match r {
                    Ok(()) => {
                        p.store.set_cover(id, &name);
                        p.dirty = true;
                    }
                    Err(e) => eprintln!("luneo-pod: cover of feed {id}: {e}"),
                }
            },
        );
    }

    fn download(&mut self, id: i64) -> Result<(), String> {
        let e = self.store.ep(id).map_err(db)?;
        if !e.file.is_empty() || self.downloads.contains_key(&id) {
            return Ok(());
        }
        let path = e.url.split(['?', '#']).next().unwrap_or("");
        let ext: String = path.rsplit_once('.').map_or("", |x| x.1).chars().take(5).collect();
        let ext = if !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()) { ext } else { "mp3".into() };
        let name = format!("{id}.{ext}");
        let to = self.store.dir.join("files").join(&name);
        let stop = Arc::new(AtomicBool::new(false));
        self.downloads.insert(id, (stop.clone(), 0.0));
        let tx = self.tx.clone();
        let mut last = Instant::now();
        let part = move |k: f64| {
            if last.elapsed() > Duration::from_millis(400) {
                last = Instant::now();
                let _ = tx.send(Ev::Do(Box::new(move |p| {
                    if let Some(d) = p.downloads.get_mut(&id) {
                        d.1 = k;
                    }
                    p.tell(&json!({ "ev": "download", "id": id, "part": k }));
                })));
            }
        };
        self.job(
            move || net::download(&e.url, &to, &stop, part),
            move |p, r| {
                p.downloads.remove(&id);
                match r {
                    Ok(()) => p.store.set_file(id, &name),
                    Err(m) if m.is_empty() => {}
                    Err(m) => p.note(format!("Not downloaded: {m}")),
                }
                p.dirty = true;
            },
        );
        self.dirty = true;
        Ok(())
    }

    /// One command of a client. None: answered later.
    fn command(&mut self, client: u64, v: &Value) -> Option<Answer> {
        let id = v["id"].as_i64().unwrap_or(0);
        let req = v["req"].clone();
        let done = |r: Result<(), String>| Some(r.map(|_| Value::Null));
        match v["cmd"].as_str().unwrap_or("") {
            "hello" => {
                if store::now() - self.store.get("refreshed").parse::<i64>().unwrap_or(0) > STALE {
                    self.refresh(None);
                }
                self.show_state();
            }
            "lists" => return Some(self.lists()),
            "refresh" => self.refresh(v["id"].as_i64()),
            "feed" => return Some(self.store.feed(id).map_err(db)),
            "episodes" => {
                let (from, n) = (v["from"].as_i64().unwrap_or(0), v["n"].as_i64().unwrap_or(100).clamp(1, 500));
                return Some(self.store.of_feed(id, from, n).map(|e| json!({ "episodes": e })).map_err(db));
            }
            "episode" => {
                let d = self.store.details(id).map_err(db);
                if let Some(u) = d.as_ref().ok().and_then(|d| d["chapters_url"].as_str()).filter(|u| !u.is_empty()).map(String::from) {
                    self.job(
                        move || net::bytes(&u, 4 << 20),
                        move |p, r| {
                            if let Ok(b) = r {
                                p.store.set_chapters(id, &feed::chapters(&b));
                                p.tell(&json!({ "ev": "episode", "id": id }));
                            }
                        },
                    );
                }
                return Some(d);
            }
            "transcript" => {
                let (url, kind) = match self.store.transcript_at(id) {
                    Ok(t) => t,
                    Err(e) => return Some(Err(db(e))),
                };
                self.job(
                    move || net::bytes(&url, 16 << 20).map(|b| json!({ "lines": feed::transcript(&b, &kind) })),
                    move |p, r| p.reply(client, &req, r),
                );
                return None;
            }
            "find" => {
                let q = v["q"].as_str().unwrap_or("").trim().to_string();
                return Some(self.store.find(&q).map(|e| json!({ "episodes": e })).map_err(db));
            }
            "search" => {
                let q = v["q"].as_str().unwrap_or("").trim().to_string();
                self.job(move || net::search(&q).map(|r| json!({ "results": r })), move |p, r| p.reply(client, &req, r));
                return None;
            }
            // Looks at a podcast by its address (nothing is subscribed yet).
            "open" => {
                let u = v["url"].as_str().unwrap_or("").trim().to_string();
                if !feed::web(&u) {
                    return Some(Err("not a web address".into()));
                }
                self.job(
                    move || net::resolve(&u),
                    move |p, r| {
                        let r = r.and_then(|(url, got)| {
                            let id = p.store.feed_id(&url).map_err(db)?;
                            p.fetched(id, Ok(Some(got)));
                            Ok(json!({ "id": id }))
                        });
                        p.reply(client, &req, r);
                    },
                );
                return None;
            }
            "subscribe" => {
                self.dirty = true;
                return done(self.store.subscribe(id, v["on"] != false).map_err(db));
            }
            "import" => return Some(self.import(Path::new(v["path"].as_str().unwrap_or("")))),
            "export" => return Some(self.export(Path::new(v["path"].as_str().unwrap_or("")))),
            "play" if v["id"].is_null() => return done(self.resume()),
            "play" => return done(self.play(id, v["at"].as_f64())),
            "resume" => return done(self.resume()),
            "pause" => {
                if let Some(p) = &mut self.player {
                    p.pause(v["on"].as_bool().unwrap_or(!p.paused));
                    self.save();
                    self.show_state();
                } else if v["on"] != true {
                    return done(self.resume());
                }
            }
            "seek" => {
                if let Some(p) = &mut self.player {
                    let to = v["to"].as_f64().unwrap_or(p.pos + v["by"].as_f64().unwrap_or(0.0));
                    p.seek(to);
                    self.save();
                    self.show_state();
                }
            }
            "next" => {
                if let Some(p) = &mut self.player {
                    p.skip();
                }
            }
            "stop" => self.stop(),
            "silence" => {
                self.silence = v["on"] == true;
                self.store.set("silence", if self.silence { "1" } else { "" });
                if let Some(p) = &mut self.player {
                    p.silence(self.silence);
                }
                self.show_state();
            }
            "enqueue" => {
                self.store.enqueue(id, v["first"] == true);
                self.dirty = true;
            }
            "dequeue" => {
                self.store.dequeue(id);
                self.dirty = true;
            }
            "heard" => {
                let on = v["on"] != false;
                if on && self.player.as_ref().is_some_and(|p| p.cur.id == id) {
                    // Heard while it plays: on to the next, or the end.
                    if let Some(p) = self.player.as_mut().filter(|p| p.has_next()) {
                        p.pos = 0.0;
                        p.skip();
                    } else {
                        self.stop();
                    }
                }
                self.heard(id, on);
            }
            "download" => return done(self.download(id)),
            "undownload" => {
                match self.downloads.get(&id) {
                    Some(d) => d.0.store(true, Ordering::Relaxed),
                    None => {
                        if let Some(f) = self.store.drop_file(id) {
                            let _ = std::fs::remove_file(f);
                        }
                    }
                }
                self.dirty = true;
            }
            // Another program wants the window to show something.
            "show" => self.tell(&json!({ "ev": "show", "feed": v["feed"], "now": v["now"] })),
            // A check beside us changed the database.
            "changed" => self.dirty = true,
            c => return Some(Err(format!("unknown command {c:?}"))),
        }
        Some(Ok(Value::Null))
    }

    fn import(&mut self, path: &Path) -> Answer {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if len > 16 << 20 {
            return Err("the file is too large for a list of podcasts".into());
        }
        let list = feed::opml(&std::fs::read(path).map_err(|e| e.to_string())?)?;
        let had: Vec<i64> = self.store.to_fetch(None).map_err(db)?.iter().map(|f| f.0).collect();
        let mut new = Vec::new();
        for (url, title) in &list {
            let id = self.store.feed_id(url).map_err(db)?;
            if !had.contains(&id) {
                let _ = self.store.db.execute("UPDATE feeds SET title = ?2 WHERE id = ?1 AND title = ''", rusqlite::params![id, title]);
                self.store.subscribe(id, true).map_err(db)?;
                new.push(id);
            }
        }
        if !new.is_empty() {
            // All at once: one pool of threads. A refresh that runs keeps its count (its fetches still report).
            let running = std::mem::take(&mut self.fetching);
            self.refresh(None);
            self.fetching += running;
        }
        self.dirty = true;
        Ok(json!({ "added": new.len(), "listed": list.len() }))
    }

    fn export(&self, path: &Path) -> Answer {
        let mut q = self.store.db.prepare("SELECT url, title FROM feeds WHERE sub = 1 ORDER BY title COLLATE NOCASE").map_err(db)?;
        let l: Vec<(String, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db)?.flatten().collect();
        std::fs::write(path, feed::to_opml(&l)).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(json!({ "written": l.len() }))
    }

    fn index(&self) {
        let now = match &self.player {
            Some(p) => json!({ "pid": p.pid(), "id": p.cur.id, "title": p.cur.title, "artist": p.cur.podcast, "paused": p.paused,
                               "cover": if p.cur.cover.is_empty() { PathBuf::new() } else { self.store.dir.join("covers").join(&p.cur.cover) } }),
            None => Value::Null,
        };
        self.store.publish(Some(now));
    }

    /// After every event: what changed goes out once.
    fn settle(&mut self) {
        // Paused or not (the media keys too) decides whether the search offers to go on.
        let paused = self.player.as_ref().map(|p| p.paused);
        let turned = std::mem::replace(&mut self.was_paused, paused) != paused;
        if !std::mem::take(&mut self.dirty) {
            if turned {
                self.index();
            }
            return;
        }
        if self.player.is_some() {
            let next = self.store.next_up().and_then(|id| self.store.ep(id).ok());
            let dir = self.store.dir.clone();
            if let Some(p) = &mut self.player {
                p.set_next(next, &dir);
            }
        }
        self.index();
        self.show_state();
        self.tell(&json!({ "ev": "changed" }));
    }

    /// Asks mpv where it is, once a second while it plays.
    fn ask(&mut self) {
        if self.tick.elapsed() >= TICK
            && let Some(m) = self.player.as_mut().filter(|m| !m.paused)
        {
            self.tick = Instant::now();
            m.ask_pos();
        }
    }

    /// How long until something is due (None: until the next event).
    fn due(&mut self) -> Option<Duration> {
        let playing = self.player.as_ref().is_some_and(|p| !p.paused);
        if playing || !self.clients.is_empty() || self.jobs > 0 || self.fetching > 0 {
            self.quiet = Instant::now();
            return playing.then(|| (self.tick + TICK).saturating_duration_since(Instant::now()));
        }
        let wait = if self.player.is_some() { PAUSED } else { LINGER };
        Some(wait.saturating_sub(self.quiet.elapsed()))
    }

    /// No window, nothing plays, nothing under way for long enough.
    fn over(&self) -> bool {
        let wait = if self.player.is_some() { PAUSED } else { LINGER };
        self.quiet.elapsed() >= wait
    }
}

/// Stores what fetching a feed gave.
fn take(s: &mut Store, id: i64, r: Result<Option<net::Got>, String>, quiet: bool) {
    let r = match r {
        Ok(Some(g)) => s.update(id, &g.feed, &g.etag, &g.modified, quiet).map(|_| ()).map_err(db),
        Ok(None) => {
            s.failed(id, "");
            Ok(())
        }
        Err(e) => Err(e),
    };
    if let Err(e) = r {
        eprintln!("luneo-pod: feed {id}: {e}");
        s.failed(id, &e);
    }
}

fn check() -> Result<(), String> {
    let dir = luneo_proto::apps::dir("podcasts");
    if !dir.join("podcasts.db").exists() {
        return Ok(());
    }
    let mut s = Store::open(&dir)?;
    let todo = s.to_fetch(None).map_err(db)?;
    s.set("refreshed", &store::now().to_string());
    let todo = Mutex::new(todo);
    let (tx, rx) = channel();
    std::thread::scope(|sc| {
        for _ in 0..FETCH {
            let (tx, todo) = (tx.clone(), &todo);
            sc.spawn(move || {
                while let Some((id, url, etag, modified)) = todo.lock().ok().and_then(|mut t| t.pop()) {
                    let _ = tx.send((id, net::feed(&url, &etag, &modified)));
                }
            });
        }
        drop(tx);
        for (id, r) in rx {
            take(&mut s, id, r, false);
            if let Some((url, name)) = s.cover_wanted(id)
                && net::cover(&url, &dir.join("covers").join(&name)).is_ok()
            {
                s.set_cover(id, &name);
            }
        }
    });
    let new = s.untold().map_err(db)?;
    s.publish(None);
    // A service that runs shows it in its window.
    if let Ok(mut c) = luneo_proto::apps::socket(NAME).and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string())) {
        let _ = writeln!(c, "{}", json!({ "cmd": "changed" }));
    }
    for t in toasts(&new, &dir.join("covers")) {
        println!("{t}");
    }
    Ok(())
}

/// The toasts for new episodes; many at once end in one for the rest.
fn toasts(new: &[Value], covers: &Path) -> Vec<Value> {
    let text = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_string();
    let shown = if new.len() <= TOASTS + 1 { new.len() } else { TOASTS };
    let mut v: Vec<Value> = new[..shown]
        .iter()
        .map(|e| {
            let min = e["secs"].as_i64().unwrap_or(0) / 60;
            let body = if min > 0 { format!("{} · {min} min", text(e, "title")) } else { text(e, "title") };
            let cover = text(e, "cover");
            let icon = if cover.is_empty() { "podcast".to_string() } else { covers.join(cover).to_string_lossy().into_owned() };
            json!({ "tag": e["id"].to_string(), "title": e["podcast"], "body": body, "icon": icon, "buttons": [
                { "label": "Open", "action": "open", "params": { "feed": e["feed"] } },
                { "label": "Play", "send": { "cmd": "play", "id": e["id"] } },
                { "label": "Queue", "send": { "cmd": "enqueue", "id": e["id"] } },
            ] })
        })
        .collect();
    if new.len() > shown {
        let names: std::collections::BTreeSet<String> = new[shown..].iter().map(|e| text(e, "podcast")).collect();
        v.push(json!({ "title": format!("{} more new episodes", new.len() - shown), "body": names.into_iter().collect::<Vec<_>>().join(", "),
                       "icon": "podcast", "buttons": [{ "label": "Open", "action": "open" }] }));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_new_episodes_end_in_one_toast() {
        let e = |n: usize| -> Vec<Value> {
            (0..n).map(|i| json!({ "id": i, "feed": 7, "title": "T", "podcast": format!("P{}", i % 2), "cover": "", "secs": 120 })).collect()
        };
        let t = toasts(&e(1), Path::new("/c"));
        assert_eq!((t.len(), &t[0]["body"], &t[0]["buttons"][0]["params"]["feed"]), (1, &json!("T · 2 min"), &json!(7)));
        assert_eq!(toasts(&e(7), Path::new("/c")).len(), 7, "a rest of one is shown itself");
        let t = toasts(&e(10), Path::new("/c"));
        assert_eq!((t.len(), &t[6]["title"], &t[6]["body"]), (7, &json!("4 more new episodes"), &json!("P0, P1")));
    }
}

fn serve() -> Result<(), String> {
    let sock = luneo_proto::apps::socket(NAME)?;
    if UnixStream::connect(&sock).is_ok() {
        return Err("already running".into());
    }
    // SAFETY: before any thread starts.
    unsafe { libc::umask(0o077) };
    let store = Store::open(&luneo_proto::apps::dir("podcasts"))?;
    if let Err(e) = store.sweep() {
        eprintln!("luneo-pod: sweep: {e}");
    }
    let (tx, rx) = channel::<Ev>();
    signals(tx.clone());
    let _ = std::fs::remove_file(&sock);
    let l = UnixListener::bind(&sock).map_err(|e| format!("{}: {e}", sock.display()))?;
    let t = tx.clone();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            if t.send(Ev::Client(s)).is_err() {
                return;
            }
        }
    });
    let silence = store.get("silence") == "1";
    let mut p = Pod {
        store, tx, clients: HashMap::new(), next: 0, player: None, runs: 0, silence, downloads: HashMap::new(), covers: HashSet::new(), fetching: 0, jobs: 0, dirty: true, was_paused: None,
        quiet: Instant::now(), saved: Instant::now(), tick: Instant::now(),
    };
    loop {
        p.settle();
        p.ask();
        let ev = match p.due() {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(_) if p.over() => break,
            Some(d) => rx.recv_timeout(d),
        };
        match ev {
            Ok(Ev::Client(s)) => p.client(s),
            Ok(Ev::Line(c, l)) => {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                if let Some(r) = p.command(c, &v) {
                    p.reply(c, &v["req"], r);
                }
            }
            Ok(Ev::Gone(c)) => {
                p.clients.remove(&c);
            }
            Ok(Ev::Mpv(run, v)) => p.mpv(run, v),
            Ok(Ev::Do(f)) => f(&mut p),
            Ok(Ev::Term) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = std::fs::remove_file(&sock);
    p.stop();
    for d in p.downloads.values() {
        d.0.store(true, Ordering::Relaxed);
    }
    p.store.publish(Some(Value::Null));
    Ok(())
}

impl Pod {
    fn client(&mut self, s: UnixStream) {
        self.next += 1;
        let id = self.next;
        let Ok(r) = s.try_clone() else { return };
        let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
        self.clients.insert(id, s);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(r).lines().map_while(Result::ok) {
                if tx.send(Ev::Line(id, l)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Ev::Gone(id));
        });
    }
}

/// SIGTERM and SIGINT end the service in order (the position is saved, mpv goes too).
fn signals(tx: Sender<Ev>) {
    // SAFETY: plain signal-set calls; the mask is inherited by the threads started later.
    let set = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    std::thread::spawn(move || {
        let mut n = 0;
        // SAFETY: waits for the blocked signals above.
        unsafe { libc::sigwait(&set, &mut n) };
        let _ = tx.send(Ev::Term);
    });
}

fn main() {
    let r = match std::env::args().nth(1).as_deref() {
        None => serve(),
        Some("--check") => check(),
        Some("--version") => {
            println!("luneo-pod {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprintln!("usage: luneo-pod [--check | --version]");
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("luneo-pod: {e}");
        std::process::exit(1);
    }
}
