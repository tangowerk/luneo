//! luneo-tunes: luneo's music without a window. It searches YouTube (tube.rs), keeps the queue and plays it with mpv
//! (player.rs), and answers the Music window and luneod over a socket (JSON lines). It ends by itself when no window is
//! open and nothing plays. Needs `yt-dlp`, `mpv` and `mpv-mpris`.

mod player;
mod tube;

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use player::Player;
use tube::{Stream, Track};

pub enum Ev {
    Client(UnixStream),
    Line(u64, String),
    Gone(u64),
    /// mpv listens.
    Up(u64, UnixStream),
    /// What mpv says; None: it ended.
    Mpv(u64, Option<Value>),
    /// The result of a job on a thread.
    Do(Box<dyn FnOnce(&mut Tunes) + Send>),
    Term,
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
/// What a window is to show waits this long for it.
const SHOW: Duration = Duration::from_secs(20);
/// Thumbnails kept.
const PICTURES: usize = 64;

/// A play that waits for its first track's stream.
struct Pending {
    queue: Vec<Track>,
    volume: Option<i64>,
    until: Instant,
}

pub struct Tunes {
    dir: PathBuf,
    tx: Sender<Ev>,
    clients: HashMap<u64, UnixStream>,
    next: u64,
    /// Clients that said hello: windows.
    windows: HashSet<u64>,
    /// The query a window is to show.
    show: Option<(String, Instant)>,
    player: Option<Player>,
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

    fn reply(&mut self, client: u64, req: &Value, r: Answer) {
        let ok = r.is_ok();
        let mut v = match r {
            Ok(v) if v.is_object() => v,
            Ok(_) => json!({}),
            Err(e) => json!({ "error": e }),
        };
        (v["ok"], v["ev"], v["req"]) = (json!(ok), json!("reply"), req.clone());
        if self.clients.get_mut(&client).is_some_and(|c| writeln!(c, "{v}").is_err()) {
            self.clients.remove(&client);
        }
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
        let first = queue.first().cloned().ok_or("tracks: empty")?;
        if !queue.iter().all(Track::valid) {
            return Err("tracks: give them as search returns them".into());
        }
        self.stop();
        self.ahead(&first);
        self.pending = Some(Pending { queue, volume, until: Instant::now() + WAIT });
        self.begin();
        let effect = format!("{} {}", if self.pending.is_some() { "starting" } else { "playing" }, first.title);
        Ok(json!({ "effect": effect, "undo": { "action": "stop", "params": {}, "key": "play" } }))
    }

    /// Starts a waiting play once its stream is served, resolving failed, or the wait is over.
    fn begin(&mut self) {
        let Some(p) = &self.pending else { return };
        let id = &p.queue[0].id;
        let over = Instant::now() >= p.until;
        let served = self.fresh(id).filter(|s| s.available_at <= tube::unix_now()).cloned();
        if served.is_none() && !over && (self.resolving.contains(id) || self.fresh(id).is_some()) {
            return;
        }
        let Some(p) = self.pending.take() else { return };
        self.runs += 1;
        match Player::start(self.runs, p.queue, served, p.volume, &self.tx) {
            Ok(m) => self.player = Some(m),
            Err(e) => {
                eprintln!("{NAME}: {e}");
                self.tell(&json!({ "ev": "note", "text": e }));
            }
        }
    }

    fn stop(&mut self) -> bool {
        let waited = self.pending.take().is_some();
        let played = self.player.take().map(Player::quit).is_some();
        waited || played
    }

    /// One command of a client. None: answered later.
    fn command(&mut self, client: u64, v: &Value) -> Option<Answer> {
        let req = v["req"].clone();
        let index = |p: &Player| v["index"].as_u64().map(|i| i as usize).filter(|i| *i < p.queue.len()).ok_or("no such track in the queue");
        Some(match v["cmd"].as_str().unwrap_or("") {
            "hello" => {
                let s = self.state();
                if self.clients.get_mut(&client).is_some_and(|c| writeln!(c, "{s}").is_err()) {
                    self.clients.remove(&client);
                }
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
                        p.reply(client, &req, r.map(|t| json!({ "effect": format!("{} results", t.len()), "state": t })));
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
                self.tell(&json!({ "ev": "settings", "settings": v["settings"] }));
                Ok(Value::Null)
            }
            c => Err(format!("unknown command {c:?}")),
        })
    }

    /// What the window shows.
    fn state(&self) -> Value {
        json!({
            "ev": "state",
            "queue": self.player.as_ref().map(|p| &p.queue),
            "current": self.player.as_ref().and_then(Player::current),
            "starting": self.pending.as_ref().map(|p| &p.queue[0].title),
        })
    }

    /// Hands the window the query it is to show, once there is one.
    fn shown(&mut self) {
        self.windows.retain(|w| self.clients.contains_key(w));
        if self.windows.is_empty() {
            return;
        }
        if let Some((q, at)) = self.show.take()
            && at.elapsed() < SHOW
        {
            self.tell(&json!({ "ev": "show", "query": q }));
        }
    }

    fn tell(&mut self, v: &Value) {
        let line = format!("{v}\n");
        // A window that doesn't read any more is dropped; it connects again.
        self.clients.retain(|_, c| c.write_all(line.as_bytes()).is_ok());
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
            self.tell(&s);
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
        if self.player.is_some() || !self.clients.is_empty() || self.jobs > 0 || self.pending.is_some() {
            self.quiet = Instant::now();
            // A stream that is there, but not served yet, or the end of the wait.
            return self.pending.is_some().then_some(Duration::from_millis(250));
        }
        Some(LINGER.saturating_sub(self.quiet.elapsed()))
    }

    fn over(&self) -> bool {
        self.quiet.elapsed() >= LINGER
    }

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

fn serve() -> Result<(), String> {
    let sock = luneo_proto::apps::socket(NAME)?;
    if UnixStream::connect(&sock).is_ok() {
        return Err("already running".into());
    }
    // SAFETY: before any thread starts.
    unsafe { libc::umask(0o077) };
    let dir = luneo_proto::apps::dir("music");
    std::fs::create_dir_all(dir.join("covers")).map_err(|e| format!("{}: {e}", dir.display()))?;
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
    let mut p = Tunes {
        dir, tx, clients: HashMap::new(), next: 0, windows: HashSet::new(), show: None, player: None, runs: 0, pending: None, streams: HashMap::new(), resolving: HashSet::new(), pictures: HashSet::new(),
        jobs: 0, told: Value::Null, published: Value::Null, quiet: Instant::now(),
    };
    loop {
        p.settle();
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
            Ok(Ev::Up(run, s)) => {
                if let Some(m) = p.player.as_mut().filter(|m| m.run == run) {
                    m.connected(s);
                }
            }
            Ok(Ev::Mpv(run, v)) => match (p.player.as_mut().filter(|m| m.run == run), v) {
                (Some(m), Some(v)) => {
                    m.event(&v);
                }
                (Some(_), None) => {
                    p.stop();
                }
                (None, _) => {}
            },
            Ok(Ev::Do(f)) => f(&mut p),
            Ok(Ev::Term) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = std::fs::remove_file(&sock);
    p.stop();
    p.settle();
    Ok(())
}

/// SIGTERM and SIGINT end the service in order (mpv goes too).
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
        Some("--version") => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!("usage: {NAME} [--version]")),
    };
    if let Err(e) = r {
        eprintln!("{NAME}: {e}");
        std::process::exit(1);
    }
}
