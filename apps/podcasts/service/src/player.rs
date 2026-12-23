//! mpv as the player: one process while something plays, driven over its JSON socket. It shows itself to the
//! desktop through mpv-mpris (media keys, the panel's player).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::{Value, json};

use crate::Ev;
use crate::feed::Chapter;
use crate::store::Ep;

/// The request number of position questions.
const POS: u64 = 1;
/// Pauses in speech from this long and quiet are passed at [`FAST`] speed (shorten silence).
const SILENCE: &str = "@sil:lavfi=[silencedetect=n=-38dB:d=0.45]";
const FAST: f64 = 4.0;

pub struct Player {
    child: Child,
    out: UnixStream,
    /// Which mpv the events belong to.
    pub run: u64,
    /// What mpv was given: address or file → episode.
    given: HashMap<String, i64>,
    pub cur: Ep,
    pub pos: f64,
    pub secs: f64,
    pub paused: bool,
    pub buffering: bool,
    /// It has begun to load something (mpv starts idle).
    begun: bool,
    /// The episode after this one that mpv already knows.
    next: Option<i64>,
    /// The last silence_start / silence_end mpv reported.
    sil: (String, String),
    fast: bool,
}

/// What an event of mpv means for the service.
#[derive(Debug, PartialEq)]
pub enum News {
    Nothing,
    /// Pause, length, buffering: show it.
    State,
    Pos,
    /// mpv went on to this episode.
    Now(i64),
    /// The current episode is over.
    Heard,
    Failed(String),
    /// Nothing left to play.
    Done,
    Chapters(Vec<Chapter>),
}

fn socket() -> Result<PathBuf, String> {
    let p = luneo_proto::apps::socket("luneo-pod")?;
    Ok(p.with_extension("mpv"))
}

impl Player {
    pub fn start(run: u64, silence: bool, tx: &Sender<Ev>) -> Result<Player, String> {
        let sock = socket()?;
        let _ = std::fs::remove_file(&sock);
        let mut c = luneo_proto::spawn::command("mpv");
        c.args(["--idle=yes", "--no-video", "--no-terminal", "--force-window=no", "--ytdl=no", "--save-position-on-quit=no", "--resume-playback=no"]);
        c.args(["--cache=yes", "--demuxer-max-bytes=48MiB", "--demuxer-readahead-secs=180", "--network-timeout=30", "--gapless-audio=no"]);
        c.args(["--audio-client-name=Podcasts", "--loop-file=no", "--loop-playlist=no", "--shuffle=no", "--keep-open=no", "--speed=1"]);
        c.arg(format!("--user-agent={}", crate::net::AGENT)).arg(format!("--input-ipc-server={}", sock.display()));
        // Tests: never on the real speakers.
        if let Ok(ao) = std::env::var("LUNEO_POD_AO") {
            c.arg(format!("--ao={ao}"));
        }
        if silence {
            c.arg(format!("--af={SILENCE}"));
        }
        let mut child = c.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "mpv isn't installed".to_string(),
            _ => format!("mpv: {e}"),
        })?;
        let mut out = None;
        for _ in 0..200 {
            if let Ok(s) = UnixStream::connect(&sock) {
                out = Some(s);
                break;
            }
            if child.try_wait().is_ok_and(|s| s.is_some()) {
                return Err("mpv ended at once".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let Some(out) = out else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("mpv doesn't answer".into());
        };
        let _ = out.set_write_timeout(Some(Duration::from_secs(1)));
        let r = out.try_clone().map_err(|e| e.to_string())?;
        let tx = tx.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(r).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str(&l)
                    && tx.send(Ev::Mpv(run, Some(v))).is_err()
                {
                    return;
                }
            }
            let _ = tx.send(Ev::Mpv(run, None));
        });
        let mut p = Player {
            child, out, run, given: HashMap::new(), cur: Ep::default(), pos: 0.0, secs: 0.0, paused: false, buffering: true, begun: false, next: None,
            sil: Default::default(), fast: false,
        };
        for (i, n) in ["pause", "duration", "path", "paused-for-cache", "chapter-list", "idle-active", "af-metadata/sil"].iter().enumerate() {
            p.cmd(json!(["observe_property", i + 1, n]));
        }
        Ok(p)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    fn cmd(&mut self, c: Value) {
        if let Err(e) = writeln!(self.out, "{}", json!({ "command": c })) {
            eprintln!("luneo-pod: mpv: {e}");
        }
    }

    fn load(&mut self, e: &Ep, dir: &std::path::Path, how: &str, at: f64) {
        let file = dir.join("files").join(&e.file);
        let what = if !e.file.is_empty() && file.exists() { file.to_string_lossy().into_owned() } else { e.url.clone() };
        self.given.insert(what.clone(), e.id);
        self.cmd(json!(["loadfile", what, how, -1, { "start": format!("{at:.2}"), "force-media-title": e.title }]));
    }

    /// Plays `e` from `at` in place of what plays.
    pub fn play(&mut self, e: Ep, dir: &std::path::Path, at: f64) {
        self.load(&e, dir, "replace", at);
        self.cmd(json!(["set_property", "pause", false]));
        self.next = None;
        self.show(e, at);
    }

    /// `e` is what plays now.
    pub fn show(&mut self, e: Ep, at: f64) {
        (self.pos, self.secs, self.buffering) = (at, e.secs, true);
        self.cur = e;
        self.steady();
    }

    /// Tells mpv what comes next, so it goes on by itself and the "next" media key works.
    pub fn set_next(&mut self, e: Option<Ep>, dir: &std::path::Path) {
        if self.next == e.as_ref().map(|e| e.id) {
            return;
        }
        self.cmd(json!(["playlist-clear"]));
        self.next = e.as_ref().map(|e| e.id);
        if let Some(e) = e {
            let at = e.pos;
            self.load(&e, dir, "append", at);
        }
    }

    pub fn has_next(&self) -> bool {
        self.next.is_some()
    }

    pub fn skip(&mut self) {
        self.cmd(json!(["playlist-next", "weak"]));
    }

    pub fn pause(&mut self, on: bool) {
        self.paused = on;
        self.cmd(json!(["set_property", "pause", on]));
    }

    pub fn seek(&mut self, to: f64) {
        self.pos = to.clamp(0.0, if self.secs > 1.0 { self.secs - 0.5 } else { f64::MAX });
        self.cmd(json!(["seek", self.pos, "absolute"]));
        self.steady();
    }

    pub fn silence(&mut self, on: bool) {
        self.cmd(if on { json!(["af", "add", SILENCE]) } else { json!(["af", "remove", "@sil"]) });
        self.steady();
    }

    fn steady(&mut self) {
        if std::mem::take(&mut self.fast) {
            self.cmd(json!(["set_property", "speed", 1.0]));
        }
    }

    pub fn ask_pos(&mut self) {
        let _ = writeln!(self.out, "{}", json!({ "command": ["get_property", "time-pos"], "request_id": POS }));
    }

    pub fn event(&mut self, v: &Value) -> News {
        if v["request_id"] == POS {
            return match v["data"].as_f64() {
                Some(p) => {
                    self.pos = p.max(0.0);
                    News::Pos
                }
                None => News::Nothing,
            };
        }
        match v["event"].as_str().unwrap_or("") {
            "end-file" => match v["reason"].as_str().unwrap_or("") {
                "eof" if self.secs < 1.0 || self.pos > self.secs - 90.0 || self.pos > self.secs * 0.98 => News::Heard,
                "eof" => News::Failed("the connection broke off".into()),
                "error" => News::Failed(v["file_error"].as_str().unwrap_or("it can't be played").into()),
                _ => News::Nothing,
            },
            "property-change" => {
                let d = &v["data"];
                match v["name"].as_str().unwrap_or("") {
                    "pause" => {
                        self.paused = d == true;
                        News::State
                    }
                    "paused-for-cache" => {
                        self.buffering = d == true;
                        News::State
                    }
                    "duration" => match d.as_f64() {
                        Some(s) => {
                            (self.secs, self.buffering) = (s, false);
                            News::State
                        }
                        None => News::Nothing,
                    },
                    "path" => {
                        let Some(id) = d.as_str().and_then(|p| self.given.get(p)).copied() else { return News::Nothing };
                        self.begun = true;
                        if self.next == Some(id) {
                            self.next = None;
                        }
                        if id == self.cur.id { News::Nothing } else { News::Now(id) }
                    }
                    "idle-active" if d == true && self.begun => News::Done,
                    "chapter-list" => {
                        let one = |c: &Value| Some(Chapter { at: c["time"].as_f64()?, title: c["title"].as_str()?.trim().into() });
                        let c: Vec<Chapter> = d.as_array().into_iter().flatten().filter_map(one).collect();
                        if c.len() > 1 { News::Chapters(c) } else { News::Nothing }
                    }
                    "af-metadata/sil" => {
                        self.silent(d);
                        News::Nothing
                    }
                    _ => News::Nothing,
                }
            }
            _ => News::Nothing,
        }
    }

    /// Fast while the filter hears nothing. It works a little ahead of the speakers, so the next word starts at
    /// normal speed. The position stays the episode's own (nothing is cut out).
    fn silent(&mut self, d: &Value) {
        let s = |k: &str| d[k].as_str().unwrap_or("").to_string();
        let new = (s("lavfi.silence_start"), s("lavfi.silence_end"));
        let (from, to) = (new.0 != self.sil.0, new.1 != self.sil.1);
        let later = || new.0.parse::<f64>().unwrap_or(0.0) > new.1.parse::<f64>().unwrap_or(0.0);
        let fast = match (from, to) {
            (true, true) => later(),
            (true, false) => !new.0.is_empty(),
            (false, true) => false,
            _ => return,
        };
        self.sil = new;
        if fast != self.fast {
            self.fast = fast;
            self.cmd(json!(["set_property", "speed", if fast { FAST } else { 1.0 }]));
        }
    }

    pub fn quit(mut self) {
        self.cmd(json!(["quit"]));
        for _ in 0..50 {
            if self.child.try_wait().is_ok_and(|s| s.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = socket().map(std::fs::remove_file);
    }
}
