//! luneo-tunes: luneo's music without a window. It searches YouTube (tube.rs), keeps the queue and plays it with mpv
//! (player.rs), and answers the Music window and luneod over a socket (JSON lines). It ends by itself when no window is
//! open and nothing plays. Needs `yt-dlp`, `mpv` and `mpv-mpris`.

mod player;
mod tube;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use luneo_proto::mpv::Said;
use luneo_proto::service::{self, Clients, Net};
use serde_json::{Value, json};

use player::{Kept, Player};
use tube::{Stream, Track};

pub enum Ev {
    Net(Net),
    Mpv(u64, Said),
    /// The result of a job on a thread.
    Do(Box<dyn FnOnce(&mut Tunes) + Send>),
}

impl From<Net> for Ev {
    fn from(n: Net) -> Ev {
        Ev::Net(n)
    }
}

/// Of the unit and the socket.
pub const NAME: &str = "luneo-tunes";
/// Results resolved ahead as soon as they are found.
const AHEAD: usize = 3;
/// yt-dlp runs resolving ahead at most at once.
const AT_ONCE: usize = 4;
/// A resolved address is used this long (YouTube's expire after about 6 h).
const FRESH: Duration = Duration::from_secs(30 * 60);
/// Longest wait for a resolution under way when something is played; then mpv resolves itself. Long on purpose:
/// YouTube's wait differs per video and request (8–31 s measured), and mpv starting over would wait again. A failed
/// one hands over to mpv at once.
const WAIT: Duration = Duration::from_secs(45);
/// Without a window and with nothing to do the service stays this long.
const LINGER: Duration = Duration::from_secs(20);
/// Paused music without a window waits this long for the play key; then its queue and place are kept (`KEPT`).
const PAUSED: Duration = Duration::from_secs(600);
const KEPT: &str = "kept.json";
/// What a window is to show waits this long for it.
const SHOW: Duration = Duration::from_secs(20);
/// Thumbnails kept.
const PICTURES: usize = 64;

/// A play that waits for its first track's stream.
struct Pending {
    what: Kept,
    until: Instant,
}

pub struct Tunes {
    dir: PathBuf,
    tx: Sender<Ev>,
    clients: Clients,
    /// Clients that said hello: windows.
    windows: HashSet<u64>,
    /// The query a window is to show.
    show: Option<(String, Instant)>,
    player: Option<Player>,
    /// What a long pause left: shown as the queue until something plays.
    kept: Option<Kept>,
    runs: u64,
    pending: Option<Pending>,
    streams: HashMap<String, Stream>,
    resolving: HashSet<String>,
    pictures: HashSet<String>,
    jobs: usize,
    /// What the window and luneod were told last.
    told: Value,
    published: Value,
    quiet: Instant,
}

type Answer = Result<Value, String>;

impl Tunes {
    /// Runs `f` on a thread and `done` with its result here.
    fn job<T: Send + 'static>(&mut self, f: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut Tunes, T) + Send + 'static) {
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

    fn fresh(&self, id: &str) -> Option<&Stream> {
        self.streams.get(id).filter(|s| s.at.elapsed() < FRESH)
    }

    /// Resolves `t`'s stream ahead, unless it is there, under way, or a list (mpv resolves those itself).
    fn ahead(&mut self, t: &Track) {
        if !t.single() || !t.valid() || self.fresh(&t.id).is_some() || self.resolving.contains(&t.id) || self.resolving.len() >= AT_ONCE {
            return;
        }
        self.resolving.insert(t.id.clone());
        let (id, url) = (t.id.clone(), t.url());
        self.job(
            move || tube::resolve(&url),
            move |p, r| {
                p.resolving.remove(&id);
                match r {
                    Ok(s) => {
                        p.streams.retain(|_, s| s.at.elapsed() < FRESH);
                        p.streams.insert(id, s);
                    }
                    Err(e) => eprintln!("{NAME}: resolving {id} ahead: {e}"),
                }
            },
        );
    }

    fn play(&mut self, queue: Vec<Track>, volume: Option<i64>) -> Answer {
        if queue.is_empty() {
            return Err("tracks: empty".into());
        }
        if !queue.iter().all(Track::valid) {
            return Err("tracks: give them as search returns them".into());
        }
        Ok(self.play_from(Kept { queue, volume: volume.map(|v| v as f64), ..Kept::default() }))
    }

    fn play_from(&mut self, what: Kept) -> Value {
        let first = what.queue[what.at].clone();
        self.stop();
        self.ahead(&first);
        self.pending = Some(Pending { what, until: Instant::now() + WAIT });
        self.begin();
        let effect = format!("{} {}", if self.pending.is_some() { "starting" } else { "playing" }, first.title);
        json!({ "effect": effect, "undo": { "action": "stop", "params": {}, "key": "play" } })
    }

    /// Starts a waiting play once its stream is served, resolving failed, or the wait is over.
    fn begin(&mut self) {
        let Some(p) = &self.pending else { return };
        let id = &p.what.queue[p.what.at].id;
        let over = Instant::now() >= p.until;
        let served = self.fresh(id).filter(|s| s.available_at <= tube::unix_now()).cloned();
        if served.is_none() && !over && (self.resolving.contains(id) || self.fresh(id).is_some()) {
            return;
        }
        let Some(p) = self.pending.take() else { return };
        self.runs += 1;
        match Player::start(self.runs, p.what, served, &self.tx) {
            Ok(m) => self.player = Some(m),
            Err(e) => {
                eprintln!("{NAME}: {e}");
                self.clients.tell(&json!({ "ev": "note", "text": e }));
            }
        }
    }

    fn stop(&mut self) -> bool {
        self.keep(None);
        let waited = self.pending.take().is_some();
        let played = self.player.take().map(Player::quit).is_some();
        waited || played
    }

    /// What to go on with later, also after this service (None: nothing any more).
    fn keep(&mut self, k: Option<Kept>) {
        if k == self.kept {
            return;
        }
        let f = self.dir.join(KEPT);
        let r = match &k {
            Some(k) => std::fs::write(&f, json!(k).to_string()),
            None => std::fs::remove_file(&f),
        };
        if let Err(e) = r {
            eprintln!("{NAME}: {}: {e}", f.display());
        }
        self.kept = k;
    }

    /// One command of a client. None: answered later.
    fn command(&mut self, client: u64, v: &Value) -> Option<Answer> {
        let req = v["req"].clone();
        let index = |p: &Player| v["index"].as_u64().map(|i| i as usize).filter(|i| *i < p.queue.len()).ok_or("no such track in the queue");
        Some(match v["cmd"].as_str().unwrap_or("") {
            "hello" => {
                let s = self.state();
                self.clients.say(client, &s);
                self.windows.insert(client);
                self.shown();
                Ok(Value::Null)
            }
            "search" => {
                let q = v["query"].as_str().unwrap_or("").trim().to_string();
                if q.is_empty() {
                    return Some(Err("query is empty".into()));
                }
                self.job(
                    move || tube::search(&q),
                    move |p, r| {
                        for t in r.iter().flatten().take(AHEAD) {
                            p.ahead(t);
                        }
                        p.clients.reply(client, &req, r.map(|t| json!({ "effect": format!("{} results", t.len()), "state": t })));
                    },
                );
                return None;
            }
            // The selected result is looked at: Enter then plays at once.
            "ahead" => {
                if let Ok(t) = serde_json::from_value::<Track>(v["track"].clone()) {
                    self.ahead(&t);
                }
                Ok(Value::Null)
            }
            "play" => match serde_json::from_value::<Vec<Track>>(v["tracks"].clone()) {
                Ok(t) => self.play(t, v["volume"].as_i64()),
                Err(e) => Err(format!("tracks: {e}")),
            },
            "stop" => Ok(json!({ "effect": if self.stop() { "music stopped" } else { "no music playing" } })),
            "jump" if self.player.is_none() && self.kept.is_some() => (|| {
                let mut k = self.kept.clone().ok_or("no music playing")?;
                let i = v["index"].as_u64().map_or(k.at, |i| i as usize);
                if i >= k.queue.len() {
                    return Err("no such track in the queue".into());
                }
                if i != k.at {
                    (k.at, k.secs) = (i, 0.0);
                }
                Ok(self.play_from(k))
            })(),
            "remove" if self.player.is_none() && self.kept.is_some() => (|| {
                let mut k = self.kept.clone().ok_or("no music playing")?;
                let i = v["index"].as_u64().map(|i| i as usize).filter(|i| *i < k.queue.len()).ok_or("no such track in the queue")?;
                let t = k.queue.remove(i);
                if i == k.at {
                    k.secs = 0.0;
                }
                if i < k.at || k.at == k.queue.len() {
                    k.at = k.at.saturating_sub(1);
                }
                self.keep(Some(k).filter(|k| !k.queue.is_empty()));
                Ok(json!({ "effect": format!("removed {}", t.title) }))
            })(),
            "jump" => (|| {
                let p = self.player.as_mut().ok_or("no music playing")?;
                let i = index(p)?;
                p.jump(i)?;
                Ok(json!({ "effect": format!("playing {}", p.queue[i].title) }))
            })(),
            "remove" => (|| {
                let p = self.player.as_mut().ok_or("no music playing")?;
                let i = index(p)?;
                if p.queue.len() == 1 {
                    self.stop();
                    return Ok(json!({ "effect": "music stopped" }));
                }
                Ok(json!({ "effect": format!("removed {}", p.remove(i)?.title) }))
            })(),
            // luneod wants the window to show something: it may only just be opening.
            "show" => {
                self.show = v["query"].as_str().map(|q| (q.to_string(), Instant::now()));
                self.shown();
                Ok(Value::Null)
            }
            "settings" => {
                self.clients.tell(&json!({ "ev": "settings", "settings": v["settings"] }));
                Ok(Value::Null)
            }
            c => Err(format!("unknown command {c:?}")),
        })
    }

    /// What the window shows.
    fn state(&self) -> Value {
        let kept = self.kept.as_ref().filter(|_| self.player.is_none() && self.pending.is_none());
        json!({
            "ev": "state",
            "queue": self.player.as_ref().map(|p| &p.queue).or(kept.map(|k| &k.queue)),
            "current": self.player.as_ref().and_then(Player::current).or(kept.map(|k| k.at)),
            "kept": kept.is_some(),
            "starting": self.pending.as_ref().map(|p| &p.what.queue[p.what.at].title),
        })
    }

    /// Hands the window the query it is to show, once there is one.
    fn shown(&mut self) {
        self.windows.retain(|w| self.clients.has(*w));
        if self.windows.is_empty() {
            return;
        }
        if let Some((q, at)) = self.show.take()
            && at.elapsed() < SHOW
        {
            self.clients.tell(&json!({ "ev": "show", "query": q }));
        }
    }

    /// The thumbnail of video `id`; fetched when it isn't there.
    fn picture(&mut self, id: &str) -> PathBuf {
        if id.is_empty() {
            return PathBuf::new();
        }
        let file = self.dir.join("covers").join(format!("{id}.jpg"));
        if file.is_file() {
            return file;
        }
        if self.pictures.insert(id.to_string()) {
            let id = id.to_string();
            self.job(
                move || tube::picture(&id, &file),
                |p, r| {
                    if let Err(e) = r {
                        eprintln!("{NAME}: thumbnail: {e}");
                    }
                    p.sweep();
                },
            );
        }
        PathBuf::new()
    }

    fn sweep(&self) {
        let dir = std::fs::read_dir(self.dir.join("covers"));
        let mut v: Vec<_> = dir.into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
        v.sort();
        for (_, p) in v.iter().rev().skip(PICTURES) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// After every event: what changed goes to the window and into publish.json (what luneod shows).
    fn settle(&mut self) {
        self.begin();
        let s = self.state();
        if s != self.told {
            self.clients.tell(&s);
            self.told = s;
        }
        let now = self.player.as_ref().map(|p| (p.pid(), p.now(), p.paused));
        let playing = now.map(|(pid, (title, artist, id), paused)| {
            let cover = self.picture(&id);
            json!({ "pid": pid, "title": title, "artist": artist, "cover": cover, "paused": paused })
        });
        let v = json!({ "playing": playing });
        if v != self.published {
            let (f, part) = (self.dir.join("publish.json"), self.dir.join("publish.part"));
            if let Err(e) = std::fs::write(&part, v.to_string()).and_then(|_| std::fs::rename(&part, &f)) {
                eprintln!("{NAME}: {}: {e}", f.display());
            }
            self.published = v;
        }
    }

    /// How long until something is due (None: until the next event).
    fn due(&mut self) -> Option<Duration> {
        let playing = self.player.as_ref().is_some_and(|p| !p.paused);
        if playing || !self.clients.is_empty() || self.jobs > 0 || self.pending.is_some() {
            self.quiet = Instant::now();
            // A stream that is there, but not served yet, or the end of the wait.
            return self.pending.is_some().then_some(Duration::from_millis(250));
        }
        Some(self.linger().saturating_sub(self.quiet.elapsed()))
    }

    fn linger(&self) -> Duration {
        if self.player.is_some() { PAUSED } else { LINGER }
    }

    fn over(&self) -> bool {
        self.quiet.elapsed() >= self.linger()
    }
}

fn serve() -> Result<(), String> {
    let (door, tx, rx) = service::open::<Ev>(NAME)?;
    let dir = luneo_proto::apps::dir("music");
    std::fs::create_dir_all(dir.join("covers")).map_err(|e| format!("{}: {e}", dir.display()))?;
    // A file by hand could name what isn't there.
    let kept = std::fs::read(dir.join(KEPT)).ok().and_then(|b| serde_json::from_slice::<Kept>(&b).ok());
    let kept = kept.filter(|k| k.at < k.queue.len() && k.queue.iter().all(Track::valid));
    let mut p = Tunes {
        kept, dir, tx, clients: Clients::default(), windows: HashSet::new(), show: None, player: None, runs: 0, pending: None, streams: HashMap::new(), resolving: HashSet::new(), pictures: HashSet::new(),
        jobs: 0, told: Value::Null, published: Value::Null, quiet: Instant::now(),
    };
    let mut paused = None;
    loop {
        p.settle();
        let due = p.due();
        if due.is_some() && p.over() {
            paused = p.player.as_ref().and_then(Player::keep);
            break;
        }
        match service::next(&rx, due) {
            Some(Ev::Net(Net::Client(c, s))) => p.clients.add(c, s),
            Some(Ev::Net(Net::Line(c, v))) => {
                if let Some(r) = p.command(c, &v) {
                    p.clients.reply(c, &v["req"], r);
                }
            }
            Some(Ev::Net(Net::Gone(c))) => p.clients.remove(c),
            Some(Ev::Net(Net::Term)) => break,
            Some(Ev::Mpv(run, said)) => {
                let Some(m) = p.player.as_mut().filter(|m| m.run == run) else { continue };
                match said {
                    Said::Up(s) => m.connected(s),
                    Said::Event(v) => _ = m.event(&v),
                    Said::Gone => _ = p.stop(),
                }
            }
            Some(Ev::Do(f)) => f(&mut p),
            None => {}
        }
    }
    drop(door);
    // Without a player there is nothing to stop, and what an earlier pause left stays.
    if p.player.is_some() || p.pending.is_some() {
        p.stop();
        p.keep(paused);
    }
    p.settle();
    Ok(())
}

fn main() {
    service::main(NAME, env!("CARGO_PKG_VERSION"), serve);
}
