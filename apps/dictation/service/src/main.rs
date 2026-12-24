//! luneo-ear: luneo's dictation without a window. It records the microphone while it is told to (mic.rs), finds the
//! pauses in the speech, has the parts recognised (speech.rs) and hands the words to luneod, which owns the keys, the
//! display and the typing. It runs as long as Dictation is on, so that a held key records at once; while nothing is
//! dictated it only waits. Audio files are transcribed too (voice messages in Chats).
//!
//! Socket: JSON lines, `docs/b061-dictation.md`. What a client dictates goes to this client only.

mod mic;
mod speech;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use mic::{Buf, Mic};

pub const RATE: u32 = 16_000;
/// Of the unit and the socket.
const NAME: &str = "luneo-ear";
/// Level, pauses and previews are looked at this often while recording.
const TICK: Duration = Duration::from_millis(66);
/// How long the warm-up waits for a local server to come up (it starts with the session).
const WARM_WAIT: Duration = Duration::from_secs(120);
/// While no recognizer answers it is looked for this often.
const LOOK_EVERY: Duration = Duration::from_secs(30);
/// Live words: the current part is recognised again this often while recording.
const PREVIEW_EVERY: Duration = Duration::from_millis(900);
/// Silence kept in front of the next part after a cut (ms).
const PART_LEAD_MS: usize = 200;
/// A preview sent this long into a pause covers the part's speech: it can stand in for the part.
const CLOSE_MS: usize = 150;
/// Test hook: this WAV file stands in for the microphone.
const TEST_FILE: &str = "LUNEO_DICTATE_FILE";

pub enum Ev {
    Client(UnixStream),
    Line(u64, String),
    Gone(u64),
    /// Sound of a recording.
    Pcm(u64, Vec<i16>),
    /// The microphone of a recording failed.
    MicGone(u64, String),
    Done(Job, u64, Result<String, String>),
    Term,
}

/// Where speech is recognised.
#[derive(Clone, PartialEq, Debug)]
pub struct Server {
    endpoint: String,
    model: String,
}

/// The app's settings that concern the service (app.toml); luneod sends all of them.
#[derive(Deserialize, Clone, Debug)]
struct Settings {
    endpoint: String,
    model: String,
    warm: bool,
    silence_ms: u64,
    segment_ms: u64,
    preview: bool,
    speech_dbfs: f32,
    speech_margin_db: f32,
    min_speech_ms: u64,
    max_s: u64,
    replace: String,
}

impl Settings {
    fn server(&self) -> Server {
        Server { endpoint: self.endpoint.clone(), model: self.model.clone() }
    }
}

struct Rec {
    id: u64,
    client: u64,
    /// None: the test file.
    _mic: Option<Mic>,
    buf: Buf,
    started: Instant,
    /// Held key: ends when it is told to; else at a pause once speech was heard.
    hold: bool,
    language: String,
    /// Sample where the current part starts, and `Buf::voiced` at that point.
    part_start: usize,
    part_voiced: usize,
    parts: u32,
    /// The test file, and the samples fed from it so far.
    test: Vec<i16>,
    fed: usize,
    /// Preview of the part being spoken: (part start, samples covered, text).
    preview: Option<(usize, usize, String)>,
}

/// A recording whose words aren't all recognised yet.
struct Open {
    client: u64,
    /// Parts at the server.
    busy: u32,
    ended: bool,
    /// The recognised parts.
    words: Vec<String>,
    /// Cancelled by the user: no word on what came of it.
    quiet: bool,
    /// Why nothing came of it, for the user.
    note: Option<&'static str>,
    error: Option<String>,
}

pub struct Job {
    server: Server,
    language: String,
    wav: Vec<u8>,
    audio_ms: u64,
    rec: u64,
    /// Start sample of the part, and the samples it covers from the recording's start.
    start: usize,
    upto: usize,
    kind: Kind,
}

enum Kind {
    Part,
    Preview,
    /// A whole audio file for a client's request.
    File(PathBuf, u64, Value),
}

struct Ear {
    tx: Sender<Ev>,
    jobs: Sender<Job>,
    clients: HashMap<u64, UnixStream>,
    next: u64,
    set: Option<Settings>,
    warmed: Option<Server>,
    rec: Option<Rec>,
    open: HashMap<u64, Open>,
    preview_busy: bool,
    preview_at: Option<Instant>,
    /// What the newest preview covers: (recording, part start, samples).
    preview_len: Option<(u64, usize, usize)>,
    /// The preview under way becomes this part when it returns: (recording, part start).
    promote: Option<(u64, usize)>,
    /// The last recognition worked (None: none yet), and how long it took.
    last: Option<Result<(u64, u64), ()>>,
    /// The endpoint asked last, when, and whether something answers there.
    looked: Option<(String, Instant, bool)>,
    published: Value,
}

fn ms(samples: usize) -> u64 {
    samples as u64 * 1000 / RATE as u64
}

fn samples(ms: usize) -> usize {
    ms * RATE as usize / 1000
}

impl Ear {
    fn say(&mut self, client: u64, v: &Value) {
        if self.clients.get_mut(&client).is_some_and(|c| writeln!(c, "{v}").is_err()) {
            self.clients.remove(&client);
        }
    }

    fn reply(&mut self, client: u64, req: &Value, r: Result<Value, String>) {
        let mut v = match r {
            Ok(v) => json!({ "ok": true, "text": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        };
        (v["ev"], v["req"]) = (json!("reply"), req.clone());
        self.say(client, &v);
    }

    fn command(&mut self, client: u64, v: &Value) {
        let rec = v["rec"].as_u64().unwrap_or(0);
        let mine = self.rec.as_ref().is_some_and(|r| r.id == rec && r.client == client);
        let r = match v["cmd"].as_str().unwrap_or("") {
            "settings" => self.settings(&v["settings"]),
            "start" => {
                self.start(client, rec, v["hold"] == true, v["language"].as_str().unwrap_or(""));
                return;
            }
            // The held key was only tapped: on until a pause.
            "tapped" if mine => {
                if let Some(r) = &mut self.rec {
                    r.hold = false;
                }
                return;
            }
            "stop" if mine => return self.stop(),
            // Nothing more of this recording; `all`: nor of its parts at the server.
            "cancel" => {
                if mine {
                    self.rec = None;
                }
                if let Some(o) = self.open.get_mut(&rec).filter(|o| o.client == client) {
                    (o.ended, o.quiet) = (true, true);
                    o.busy = if v["all"] == true { 0 } else { o.busy };
                    self.finish(rec);
                }
                return;
            }
            // Ended by itself a moment ago.
            "tapped" | "stop" => return,
            "transcribe" => match (v["path"].as_str(), &self.set) {
                (Some(p), Some(s)) => {
                    let kind = Kind::File(p.into(), client, v["req"].clone());
                    let job = Job { server: s.server(), language: String::new(), wav: Vec::new(), audio_ms: 0, rec: 0, start: 0, upto: 0, kind };
                    match self.jobs.send(job) {
                        Ok(()) => return,
                        Err(_) => Err("the recognizer's thread is gone".into()),
                    }
                }
                _ => Err("transcribe: no path or no settings".into()),
            },
            c => Err(format!("unknown command {c:?}")),
        };
        self.reply(client, &v["req"], r.map(|()| Value::Null));
    }

    fn settings(&mut self, v: &Value) -> Result<(), String> {
        let s: Settings = serde_json::from_value(v.clone()).map_err(|e| format!("settings: {e}"))?;
        let server = s.server();
        if s.warm && self.warmed.as_ref() != Some(&server) {
            self.warmed = Some(server.clone());
            warm(server);
        }
        self.set = Some(s);
        Ok(())
    }

    fn start(&mut self, client: u64, id: u64, hold: bool, language: &str) {
        self.open.insert(id, Open { client, busy: 0, ended: false, words: Vec::new(), quiet: false, note: None, error: None });
        let test = std::env::var_os(TEST_FILE);
        let made = (|| {
            let s = self.set.as_ref().ok_or("no settings yet")?;
            speech::reachable(&s.endpoint).map_err(|e| {
                eprintln!("{NAME}: speech recognizer: {e}");
                "No speech recognizer is running".to_string()
            })?;
            let pcm = match &test {
                Some(p) => speech::wav_samples(&std::fs::read(p).map_err(|e| format!("test file: {e}"))?)?,
                None if std::env::var_os("LUNEO_GUEST").is_some_and(|g| !g.is_empty() && g != "0") => return Err("no microphone in a test guest".into()),
                None => Vec::new(),
            };
            let mic = if test.is_none() { Some(mic::open(id, self.tx.clone())?) } else { None };
            let buf = Buf::new(s.speech_dbfs, s.speech_margin_db);
            Ok::<_, String>((pcm, mic, buf))
        })();
        match made {
            Ok((test, mic, buf)) => {
                self.rec = Some(Rec {
                    id, client, _mic: mic, buf, started: Instant::now(), hold, language: language.to_string(),
                    part_start: 0, part_voiced: 0, parts: 0, test, fed: 0, preview: None,
                });
            }
            Err(e) => self.broke(id, e),
        }
    }

    /// Recording `id` ends with an error; what was recognised so far still counts.
    fn broke(&mut self, id: u64, e: String) {
        eprintln!("{NAME}: {e}");
        if self.rec.as_ref().is_some_and(|r| r.id == id) {
            self.rec = None;
        }
        if let Some(o) = self.open.get_mut(&id) {
            o.ended = true;
            o.error = Some(e);
        }
        self.ended(id);
        self.finish(id);
    }

    fn ended(&mut self, id: u64) {
        let Some(client) = self.open.get(&id).map(|o| o.client) else { return };
        let v = json!({ "ev": "ended", "rec": id, "text": self.live(id) });
        self.say(client, &v);
    }

    /// Recording `id` is over and all its parts are back: says so.
    fn finish(&mut self, id: u64) {
        if !self.open.get(&id).is_some_and(|o| o.ended && o.busy == 0) {
            return;
        }
        let Some(o) = self.open.remove(&id) else { return };
        let note = o.note.or((o.words.is_empty() && o.error.is_none() && !o.quiet).then_some("No speech recognised"));
        self.say(o.client, &json!({ "ev": "done", "rec": id, "note": note, "error": o.error }));
    }

    /// The words of recording `id` so far, with the preview.
    fn live(&self, id: u64) -> Option<String> {
        let mut words: Vec<&str> = self.open.get(&id)?.words.iter().map(String::as_str).collect();
        if let Some((_, _, t)) = self.rec.as_ref().filter(|r| r.id == id).and_then(|r| r.preview.as_ref().filter(|p| p.0 == r.part_start)) {
            words.push(t);
        }
        (!words.is_empty()).then(|| words.join(" "))
    }

    /// Test hook: the file as if spoken, up to `upto` (None: all of it); silence follows it.
    fn feed(r: &mut Rec, upto: Option<Duration>) {
        let end = upto.map_or(r.test.len(), |d| samples(d.as_millis() as usize));
        if end > r.fed {
            let mut chunk = r.test.get(r.fed.min(r.test.len())..end.min(r.test.len())).unwrap_or_default().to_vec();
            chunk.resize(end - r.fed, 0);
            r.buf.push_all(&chunk);
            r.fed = end;
        }
    }

    /// Stops recording; what is left goes to the server (if it holds speech).
    fn stop(&mut self) {
        let Some(mut r) = self.rec.take() else { return };
        let Some(s) = self.set.clone() else { return };
        if !r.test.is_empty() {
            Self::feed(&mut r, None);
        }
        let b = &r.buf;
        eprintln!(
            "{NAME}: {} ms recorded, {} ms speech, noise floor {:.0} dBFS, {} parts before the end",
            ms(b.pcm.len()), ms(b.voiced), b.floor_db.unwrap_or(-120.0), r.parts
        );
        let id = r.id;
        let speech = ms(b.voiced - r.part_voiced);
        let len = b.pcm.len();
        if speech < s.min_speech_ms {
            // With parts before, the rest was only silence after them.
            if r.parts == 0
                && let Some(o) = self.open.get_mut(&id)
            {
                o.note = Some(if ms(len) < 400 { "Too short" } else { "No speech heard" });
            }
        } else {
            self.part(&r, len);
        }
        if let Some(o) = self.open.get_mut(&id) {
            o.ended = true;
        }
        self.ended(id);
        self.finish(id);
    }

    /// Recognises a finished part up to sample `len`. A preview that already covers its speech (sent once the pause
    /// began) stands in for it: its text is used at once, or when it returns; otherwise the part goes to the server.
    fn part(&mut self, r: &Rec, len: usize) {
        let Some(s) = &self.set else { return };
        let covers = |l: usize| l >= r.buf.last_voice + samples(CLOSE_MS);
        let audio_ms = ms(len - r.part_start);
        if let Some(o) = self.open.get_mut(&r.id) {
            o.busy += 1;
        }
        if let Some((_, _, text)) = r.preview.as_ref().filter(|(start, l, _)| *start == r.part_start && covers(*l)) {
            let text = Some(text.clone());
            return self.part_done(r.id, audio_ms, 0, Ok(text));
        }
        if self.preview_busy && self.preview_len.is_some_and(|(rec, st, l)| rec == r.id && st == r.part_start && covers(l)) {
            self.promote = Some((r.id, r.part_start));
            return;
        }
        let job = Job {
            server: s.server(), language: r.language.clone(), wav: speech::wav(&r.buf.pcm[r.part_start..len]), audio_ms, rec: r.id, start: r.part_start, upto: len, kind: Kind::Part,
        };
        if self.jobs.send(job).is_err() {
            self.part_done(r.id, audio_ms, 0, Err("the recognizer's thread is gone".into()));
        }
    }

    fn tick(&mut self) {
        let (Some(mut r), Some(s)) = (self.rec.take(), self.set.clone()) else { return };
        let gone = r.started.elapsed();
        if !r.test.is_empty() {
            Self::feed(&mut r, Some(gone));
        }
        let (len, last, voiced) = (r.buf.pcm.len(), r.buf.last_voice, r.buf.voiced);
        // luneod ends a held one that lasts too long (its key may be lost); this is only the last resort.
        let max = Duration::from_secs(s.max_s.max(1)) + if r.hold { Duration::from_secs(5) } else { Duration::ZERO };
        let paused = !r.hold && voiced > 0 && ms(len - last) >= s.silence_ms;
        if gone >= max || paused {
            self.rec = Some(r);
            return self.stop();
        }
        // A pause inside the speech: the part so far.
        if s.segment_ms > 0 && last > r.part_start && ms(voiced - r.part_voiced) >= s.min_speech_ms && ms(len - last) >= s.segment_ms {
            self.part(&r, len);
            r.part_start = len - samples(PART_LEAD_MS).min(len - last);
            r.part_voiced = voiced;
            r.parts += 1;
            r.preview = None;
        }
        self.preview(&r, &s);
        let level = (((r.buf.level_db + 60.0) / 50.0).clamp(0.0, 1.0) * 100.0) as u8;
        let (id, client) = (r.id, r.client);
        let mut v = json!({ "ev": "level", "rec": id, "level": level, "db": r.buf.level_db, "speech_ms": ms(voiced), "parts": r.parts });
        self.rec = Some(r);
        v["text"] = json!(self.live(id));
        self.say(client, &v);
    }

    /// Live words: recognises the current part again (one request at a time, never while a part waits for its text).
    fn preview(&mut self, r: &Rec, s: &Settings) {
        if !s.preview || self.preview_busy || self.open.values().any(|o| o.busy > 0) {
            return;
        }
        let (len, last, voiced) = (r.buf.pcm.len(), r.buf.last_voice, r.buf.voiced);
        let close = samples(CLOSE_MS);
        // Nothing new since the last preview of this part (it already reaches into the pause): no request.
        let fresh = self.preview_len.is_none_or(|(rec, start, l)| rec != r.id || start != r.part_start || l < last + close);
        // Every PREVIEW_EVERY while speaking, and at once when a pause begins (that one can stand in for the part).
        let due = self.preview_at.is_none_or(|t| t.elapsed() >= PREVIEW_EVERY) || len - last >= close;
        if !due || !fresh || last <= r.part_start || ms(voiced - r.part_voiced) < s.min_speech_ms {
            return;
        }
        let wav = speech::wav(&r.buf.pcm[r.part_start..len]);
        let job = Job { server: s.server(), language: r.language.clone(), wav, audio_ms: ms(len - r.part_start), rec: r.id, start: r.part_start, upto: len, kind: Kind::Preview };
        if self.jobs.send(job).is_ok() {
            self.preview_busy = true;
            self.preview_at = Some(Instant::now());
            self.preview_len = Some((r.id, r.part_start, len));
        }
    }

    fn clean(&self, t: &str) -> Option<String> {
        speech::clean(t, &speech::replacements(self.set.as_ref().map_or("", |s| &s.replace)))
    }

    /// The server answered.
    fn answered(&mut self, j: Job, took: u64, r: Result<String, String>) {
        let r = r.map(|t| self.clean(&t));
        match j.kind {
            Kind::File(_, client, req) => self.reply(client, &req, r.map(|t| json!(t.unwrap_or_default()))),
            Kind::Part => self.part_done(j.rec, j.audio_ms, took, r),
            Kind::Preview => {
                self.preview_busy = false;
                if self.promote == Some((j.rec, j.start)) {
                    self.promote = None;
                    return self.part_done(j.rec, j.audio_ms, took, r);
                }
                if let (Some(rec), Ok(Some(t))) = (self.rec.as_mut().filter(|x| x.id == j.rec && x.part_start == j.start), r) {
                    rec.preview = Some((j.start, j.upto, t));
                }
            }
        }
    }

    fn part_done(&mut self, id: u64, audio_ms: u64, took: u64, r: Result<Option<String>, String>) {
        eprintln!("{NAME}: {audio_ms} ms audio recognised in {took} ms");
        self.last = Some(r.as_ref().map(|_| (audio_ms, took)).map_err(|_| ()));
        // Not there any more: thrown away.
        let Some(o) = self.open.get_mut(&id) else { return };
        o.busy = o.busy.saturating_sub(1);
        let client = o.client;
        match r {
            Ok(Some(t)) => {
                o.words.push(t.clone());
                self.say(client, &json!({ "ev": "part", "rec": id, "text": t, "audio_ms": audio_ms, "server_ms": took }));
            }
            Ok(None) => {}
            Err(e) => o.error = Some(format!("Speech recognition failed: {e}")),
        }
        self.finish(id);
    }

    fn gone(&mut self, client: u64) {
        self.clients.remove(&client);
        if self.rec.as_ref().is_some_and(|r| r.client == client) {
            self.rec = None;
        }
        self.open.retain(|_, o| o.client != client);
    }

    /// The line Setup → Features and `luneo doctor` show.
    fn publish(&mut self) {
        let Some(s) = &self.set else { return };
        // Until something was recognised: whether anything is there to do it (asked again now and then, it may start later).
        if !matches!(self.last, Some(Ok(_))) && self.looked.as_ref().is_none_or(|(e, at, _)| *e != s.endpoint || at.elapsed() >= LOOK_EVERY) {
            self.looked = Some((s.endpoint.clone(), Instant::now(), speech::reachable(&s.endpoint).is_ok()));
        }
        let there = self.looked.as_ref().is_none_or(|(_, _, there)| *there);
        let (status, warn) = match self.last {
            _ if !there && !matches!(self.last, Some(Ok(_))) => {
                (format!("No speech recognizer answers at {}: install one (guide: Dictation) or set its address below", s.endpoint), true)
            }
            Some(Err(())) => ("The speech recognizer failed; luneo doctor shows more".to_string(), true),
            Some(Ok((a, t))) if t > 0 => (format!("{} · last: {:.1} s of speech in {:.1} s", s.model, a as f32 / 1000.0, t as f32 / 1000.0), false),
            _ => (format!("Hold the key while you speak · {}", s.model), false),
        };
        let v = json!({ "status": status, "warn": warn });
        if v != self.published {
            let dir = luneo_proto::apps::dir("dictation");
            let (f, part) = (dir.join("publish.json"), dir.join("publish.part"));
            if let Err(e) = std::fs::write(&part, v.to_string()).and_then(|_| std::fs::rename(&part, &f)) {
                eprintln!("{NAME}: {}: {e}", f.display());
            }
            self.published = v;
        }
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

/// One request at a time, in order: FastFlowLM handles overlapping ones badly (two at once took 9–10 s, not ~1 s each).
fn worker(tx: Sender<Ev>) -> Sender<Job> {
    let (jobs, rx) = channel::<Job>();
    std::thread::spawn(move || {
        let agent = speech::agent();
        for j in rx {
            let t = Instant::now();
            let r = match &j.kind {
                Kind::File(p, ..) => speech::to_wav(p).and_then(|w| speech::transcribe(&agent, &j.server, &j.language, &w)),
                _ => speech::transcribe(&agent, &j.server, &j.language, &j.wav),
            };
            if tx.send(Ev::Done(j, t.elapsed().as_millis() as u64, r)).is_err() {
                return;
            }
        }
    });
    jobs
}

/// Once the server answers, half a second of silence for it: its first recognition is ~1 s slower.
fn warm(to: Server) {
    std::thread::spawn(move || {
        let until = Instant::now() + WARM_WAIT;
        while let Err(e) = speech::reachable(&to.endpoint) {
            if Instant::now() >= until {
                return eprintln!("{NAME}: no warm-up, server not reachable ({e})");
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let t = Instant::now();
        match speech::transcribe(&speech::agent(), &to, "", &speech::wav(&vec![0; samples(500)])) {
            Ok(_) => eprintln!("{NAME}: server warmed up in {} ms", t.elapsed().as_millis()),
            Err(e) => eprintln!("{NAME}: warm-up failed: {e}"),
        }
    });
}

fn serve() -> Result<(), String> {
    let sock = luneo_proto::apps::socket(NAME)?;
    if UnixStream::connect(&sock).is_ok() {
        return Err("already running".into());
    }
    // SAFETY: before any thread starts.
    unsafe { libc::umask(0o077) };
    let dir = luneo_proto::apps::dir("dictation");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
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
    let mut e = Ear {
        jobs: worker(tx.clone()), tx, clients: HashMap::new(), next: 0, set: None, warmed: None, rec: None, open: HashMap::new(),
        preview_busy: false, preview_at: None, preview_len: None, promote: None, last: None, looked: None, published: Value::Null,
    };
    let mut due = Instant::now();
    loop {
        e.publish();
        let ev = if e.rec.is_some() {
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                due = Instant::now() + TICK;
                e.tick();
                continue;
            }
            rx.recv_timeout(left)
        } else {
            due = Instant::now() + TICK;
            // It may start later: Setup shows then that all is well.
            if e.looked.as_ref().is_some_and(|l| !l.2) {
                rx.recv_timeout(LOOK_EVERY)
            } else {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            }
        };
        match ev {
            Ok(Ev::Client(s)) => e.client(s),
            Ok(Ev::Line(c, l)) => {
                if let Ok(v) = serde_json::from_str::<Value>(&l) {
                    e.command(c, &v);
                }
            }
            Ok(Ev::Gone(c)) => e.gone(c),
            Ok(Ev::Pcm(id, pcm)) => {
                if let Some(r) = e.rec.as_mut().filter(|r| r.id == id) {
                    r.buf.push(&pcm);
                }
            }
            Ok(Ev::MicGone(id, err)) => {
                if e.rec.as_ref().is_some_and(|r| r.id == id) {
                    e.broke(id, err);
                }
            }
            Ok(Ev::Done(j, took, r)) => e.answered(j, took, r),
            Ok(Ev::Term) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    let _ = std::fs::remove_file(&sock);
    Ok(())
}

/// SIGTERM and SIGINT end the service in order.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// An Ear with one client whose lines are read back, and the jobs it sends to the server.
    fn ear() -> (Ear, BufReader<UnixStream>, std::sync::mpsc::Receiver<Job>) {
        let (tx, _) = channel();
        let (jobs, rx) = channel();
        let (a, b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let set = Settings {
            endpoint: "https://x".into(), model: "m".into(), warm: false, silence_ms: 1500, segment_ms: 600, preview: false, speech_dbfs: -45.0,
            speech_margin_db: 10.0, min_speech_ms: 250, max_s: 120, replace: "Bild = Build".into(),
        };
        let e = Ear {
            tx, jobs, clients: HashMap::from([(1, a)]), next: 1, set: Some(set), warmed: None, rec: None, open: HashMap::new(),
            preview_busy: false, preview_at: None, preview_len: None, promote: None, last: None, looked: None, published: Value::Null,
        };
        (e, BufReader::new(b), rx)
    }

    fn recording(e: &mut Ear, id: u64) {
        e.open.insert(id, Open { client: 1, busy: 0, ended: false, words: Vec::new(), quiet: false, note: None, error: None });
        let buf = Buf::new(-45.0, 10.0);
        e.rec = Some(Rec {
            id, client: 1, _mic: None, buf, started: Instant::now(), hold: true, language: "de".into(), part_start: 0, part_voiced: 0, parts: 0,
            test: Vec::new(), fed: 0, preview: None,
        });
    }

    fn sound(e: &mut Ear, speech_ms: usize, pause_ms: usize) {
        let loud: Vec<i16> = (0..samples(speech_ms)).map(|i| if i % 2 == 0 { 3000 } else { -3000 }).collect();
        let b = &mut e.rec.as_mut().unwrap().buf;
        b.push_all(&vec![0; samples(100)]);
        b.push_all(&loud);
        b.push_all(&vec![0; samples(pause_ms)]);
    }

    fn line(r: &mut BufReader<UnixStream>) -> Value {
        let mut l = String::new();
        r.read_line(&mut l).unwrap();
        serde_json::from_str(&l).unwrap()
    }

    #[test]
    fn a_pause_sends_a_part_and_the_end_the_rest() {
        let (mut e, mut out, jobs) = ear();
        recording(&mut e, 7);
        sound(&mut e, 1000, 700);
        e.tick();
        let first = jobs.try_recv().expect("the part before the pause");
        assert_eq!((first.rec, first.start), (7, 0));
        assert_eq!(line(&mut out)["ev"], "level");
        sound(&mut e, 1000, 0);
        e.command(1, &json!({ "cmd": "stop", "rec": 7 }));
        let rest = jobs.try_recv().expect("the rest");
        assert!(rest.start > 0);
        assert_eq!(line(&mut out)["ev"], "ended");
        e.answered(first, 5, Ok("Das Bild".into()));
        assert_eq!((line(&mut out)["text"].clone(), e.open.len()), (json!("Das Build"), 1));
        e.answered(rest, 5, Ok("läuft.".into()));
        assert_eq!(line(&mut out)["text"], "läuft.");
        let done = line(&mut out);
        assert_eq!((&done["ev"], &done["note"], &done["error"]), (&json!("done"), &Value::Null, &Value::Null));
        assert!(e.open.is_empty());
    }

    #[test]
    fn a_discarded_recording_says_nothing_more() {
        let (mut e, mut out, jobs) = ear();
        recording(&mut e, 3);
        sound(&mut e, 1000, 700);
        e.tick();
        line(&mut out);
        let part = jobs.try_recv().unwrap();
        e.command(1, &json!({ "cmd": "cancel", "rec": 3, "all": true }));
        assert_eq!(line(&mut out), json!({ "ev": "done", "rec": 3, "note": null, "error": null }));
        e.answered(part, 5, Ok("late".into()));
        assert!(e.rec.is_none() && out.read_line(&mut String::new()).is_err());
    }

    #[test]
    fn silence_and_errors_are_told_at_the_end() {
        let (mut e, mut out, jobs) = ear();
        recording(&mut e, 1);
        sound(&mut e, 0, 900);
        e.stop();
        assert_eq!((line(&mut out)["ev"].clone(), line(&mut out)["note"].clone()), (json!("ended"), json!("No speech heard")));
        recording(&mut e, 2);
        sound(&mut e, 800, 0);
        e.stop();
        line(&mut out);
        e.answered(jobs.try_recv().unwrap(), 5, Err("refused".into()));
        assert!(line(&mut out)["error"].as_str().unwrap().contains("refused"));
        assert!(e.last == Some(Err(())));
    }

    #[test]
    fn a_preview_into_the_pause_stands_in_for_the_part() {
        let (mut e, mut out, jobs) = ear();
        e.set.as_mut().unwrap().preview = true;
        recording(&mut e, 4);
        sound(&mut e, 1000, 200);
        e.tick();
        let p = jobs.try_recv().expect("a preview");
        assert!(matches!(p.kind, Kind::Preview));
        line(&mut out);
        e.stop();
        assert!(jobs.try_recv().is_err(), "no second request");
        assert_eq!(line(&mut out)["ev"], "ended");
        e.answered(p, 5, Ok("Hallo.".into()));
        assert_eq!((line(&mut out)["text"].clone(), line(&mut out)["ev"].clone()), (json!("Hallo."), json!("done")));
    }

    #[test]
    fn only_its_own_client_ends_a_recording() {
        let (mut e, _out, _jobs) = ear();
        recording(&mut e, 9);
        e.command(2, &json!({ "cmd": "stop", "rec": 9 }));
        e.command(2, &json!({ "cmd": "cancel", "rec": 9 }));
        assert!(e.rec.is_some());
        e.gone(1);
        assert!(e.rec.is_none() && e.open.is_empty());
    }
}
