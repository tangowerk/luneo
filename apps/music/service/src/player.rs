//! mpv plays the queue: one process per play, followed over its JSON socket. It shows itself to the desktop through
//! mpv-mpris (media keys, the frame's player, repeat, the position).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::{Value, json};

use crate::Ev;
use crate::tube::{Stream, Track};

/// A channel or playlist plays its first 25 videos (yt-dlp would resolve a whole channel first).
const PLAYLIST_END: &str = "--ytdl-raw-options-append=playlist-end=25";

pub struct Player {
    child: Child,
    out: Option<UnixStream>,
    /// Which mpv the events belong to.
    pub run: u64,
    pub queue: Vec<Track>,
    /// The first track's stream address, when mpv got that instead of the track's own.
    first: Option<String>,
    /// mpv's playlist: file name, and the list a video came from.
    list: Vec<(String, String)>,
    pos: Option<usize>,
    /// mpv's title of what plays.
    title: String,
    pub paused: bool,
}

fn socket(run: u64) -> Result<PathBuf, String> {
    Ok(luneo_proto::apps::socket(crate::NAME)?.with_extension(format!("mpv{run}")))
}

impl Player {
    pub fn start(run: u64, queue: Vec<Track>, stream: Option<Stream>, volume: Option<i64>, tx: &Sender<Ev>) -> Result<Player, String> {
        let sock = socket(run)?;
        let _ = std::fs::remove_file(&sock);
        let mut c = luneo_proto::spawn::command("mpv");
        c.args(["--no-video", "--no-terminal", "--force-window=no", "--ytdl-format=bestaudio/best", PLAYLIST_END, "--title=luneo music"]);
        c.arg("--audio-client-name=Music").arg(format!("--input-ipc-server={}", sock.display()));
        if let Some(v) = volume {
            c.arg(format!("--volume={}", v.clamp(0, 100)));
        }
        // Tests: never on the real speakers (`null`, or a device such as `pipewire/SINK`).
        if let Ok(ao) = std::env::var("LUNEO_MUSIC_AO") {
            c.arg(format!("--{}={ao}", if ao.contains('/') { "audio-device" } else { "ao" }));
        }
        for (i, t) in queue.iter().enumerate() {
            match stream.as_ref().filter(|_| i == 0) {
                // Its options only for this entry.
                Some(s) => {
                    c.arg("--{").arg(format!("--force-media-title={}", t.title));
                    if !s.user_agent.is_empty() {
                        c.arg(format!("--user-agent={}", s.user_agent));
                    }
                    c.arg(&s.url).arg("--}");
                }
                None => {
                    c.arg(t.url());
                }
            }
        }
        let child = c.stdin(Stdio::null()).stdout(Stdio::null()).spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "mpv isn't installed".to_string(),
            _ => format!("mpv: {e}"),
        })?;
        let tx = tx.clone();
        let pid = child.id();
        std::thread::spawn(move || follow(run, pid, &sock, &tx));
        Ok(Player { child, out: None, run, queue, first: stream.map(|s| s.url), list: Vec::new(), pos: Some(0), title: String::new(), paused: false })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn connected(&mut self, out: UnixStream) {
        let _ = out.set_write_timeout(Some(Duration::from_secs(1)));
        self.out = Some(out);
        for (i, n) in ["pause", "playlist", "playlist-pos", "media-title"].iter().enumerate() {
            let _ = self.cmd(json!(["observe_property", i + 1, n]));
        }
    }

    fn cmd(&mut self, c: Value) -> Result<(), String> {
        let out = self.out.as_mut().ok_or("the player is just starting")?;
        writeln!(out, "{}", json!({ "command": c })).map_err(|e| format!("mpv: {e}"))
    }

    /// Whether mpv's entry `e` is queue entry `i` (or one of its videos).
    fn is(&self, i: usize, e: &(String, String)) -> bool {
        let u = self.queue[i].url();
        e.0 == u || e.1 == u || (i == 0 && self.first.as_ref() == Some(&e.0))
    }

    /// The queue entry that plays.
    pub fn current(&self) -> Option<usize> {
        let p = self.pos?;
        let Some(e) = self.list.get(p) else { return (p < self.queue.len()).then_some(p) };
        // The same track twice in the queue: the place decides.
        if self.list.len() == self.queue.len() && self.is(p, e) {
            return Some(p);
        }
        (0..self.queue.len()).find(|&i| self.is(i, e))
    }

    /// Title, artist and video id of what plays.
    pub fn now(&self) -> (String, String, String) {
        let Some(t) = self.current().and_then(|i| self.queue.get(i)) else { return (self.title.clone(), String::new(), String::new()) };
        if t.single() {
            return (t.title.clone(), t.channel.clone(), t.id.clone());
        }
        // One of a channel's or playlist's videos; mpv names it by its address until yt-dlp has resolved it.
        let file = self.pos.and_then(|p| self.list.get(p)).map_or("", |e| &e.0);
        let id = file.split_once("watch?v=").map_or("", |x| x.1).split('&').next().unwrap_or("");
        let known = !self.title.is_empty() && !self.title.contains("watch?v=") && !self.title.starts_with("http");
        (if known { self.title.clone() } else { t.title.clone() }, if t.channel.is_empty() { t.title.clone() } else { t.channel.clone() }, id.into())
    }

    pub fn jump(&mut self, i: usize) -> Result<(), String> {
        let at = if self.list.len() == self.queue.len() { Some(i) } else { self.list.iter().position(|e| self.is(i, e)) };
        self.cmd(json!(["playlist-play-index", at.ok_or("the player doesn't have this track any more")?]))?;
        self.cmd(json!(["set_property", "pause", false]))
    }

    /// Takes entry `i` out (the one playing: the next one plays).
    pub fn remove(&mut self, i: usize) -> Result<Track, String> {
        let all: Vec<usize> = if self.list.len() == self.queue.len() { vec![i] } else { (0..self.list.len()).filter(|&k| self.is(i, &self.list[k])).collect() };
        for k in all.into_iter().rev() {
            self.cmd(json!(["playlist-remove", k]))?;
            // mpv tells the new list in a moment; until then this one counts.
            self.list.remove(k);
            if let Some(p) = self.pos.as_mut().filter(|p| **p > k) {
                *p -= 1;
            }
        }
        if i == 0 {
            self.first = None;
        }
        Ok(self.queue.remove(i))
    }

    /// Whether something changed that is shown.
    pub fn event(&mut self, v: &Value) -> bool {
        if v["event"] != "property-change" {
            return false;
        }
        let d = &v["data"];
        match v["name"].as_str().unwrap_or("") {
            "pause" => self.paused = d == true,
            "playlist-pos" => self.pos = d.as_u64().map(|p| p as usize),
            "media-title" => self.title = d.as_str().unwrap_or("").to_string(),
            "playlist" => {
                let s = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_string();
                self.list = d.as_array().into_iter().flatten().map(|e| (s(e, "filename"), s(e, "playlist-path"))).collect();
            }
            _ => return false,
        }
        true
    }

    pub fn quit(mut self) {
        let _ = self.cmd(json!(["quit"]));
        for _ in 0..25 {
            if self.out.is_none() || self.child.try_wait().is_ok_and(|s| s.is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = socket(self.run).map(std::fs::remove_file);
    }
}

/// Connects to mpv once it listens and passes on what it says, until it ends.
fn follow(run: u64, pid: u32, sock: &std::path::Path, tx: &Sender<Ev>) {
    let there = || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
    let s = loop {
        if let Ok(s) = UnixStream::connect(sock) {
            break Some(s);
        }
        if !there() {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Some((s, w)) = s.and_then(|s| s.try_clone().ok().map(|w| (s, w)))
        && tx.send(Ev::Up(run, w)).is_ok()
    {
        for l in BufReader::new(s).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str(&l) else { continue };
            if tx.send(Ev::Mpv(run, Some(v))).is_err() {
                return;
            }
        }
    }
    let _ = tx.send(Ev::Mpv(run, None));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(ids: &[&str]) -> Player {
        let queue = ids.iter().map(|i| Track { id: i.to_string(), title: format!("T {i}"), channel: "C".into(), duration: 9 }).collect();
        let child = luneo_proto::spawn::command("true").spawn().unwrap();
        Player { child, out: None, run: 1, queue, first: Some("https://stream/1".into()), list: Vec::new(), pos: Some(0), title: String::new(), paused: false }
    }

    fn list(p: &mut Player, l: &[(&str, &str)], pos: usize) {
        let l: Vec<Value> = l.iter().map(|(f, from)| json!({ "filename": f, "playlist-path": from })).collect();
        assert!(p.event(&json!({ "event": "property-change", "name": "playlist", "data": l })));
        assert!(p.event(&json!({ "event": "property-change", "name": "playlist-pos", "data": pos })));
    }

    #[test]
    fn finds_the_queue_entry() {
        let mut p = player(&["aaaaaaaaaaa", "bbbbbbbbbbb"]);
        assert_eq!(p.current(), Some(0), "before mpv answers");
        list(&mut p, &[("https://stream/1", ""), ("https://www.youtube.com/watch?v=bbbbbbbbbbb", "")], 1);
        assert_eq!((p.current(), p.now().0.as_str()), (Some(1), "T bbbbbbbbbbb"));
    }

    #[test]
    fn a_channel_becomes_its_videos() {
        let ch = "UCpiM1VjFQ5Ke7lW6LICmYzA";
        let mut p = player(&["aaaaaaaaaaa", ch, "bbbbbbbbbbb"]);
        let from = p.queue[1].url();
        let (v1, v2) = ("https://www.youtube.com/watch?v=v1v1v1v1v1v", "https://www.youtube.com/watch?v=v2v2v2v2v2v");
        list(&mut p, &[("https://stream/1", ""), (v1, &from), (v2, &from), ("https://www.youtube.com/watch?v=bbbbbbbbbbb", "")], 2);
        assert_eq!((p.current(), p.now().2.as_str()), (Some(1), "v2v2v2v2v2v"));
        p.event(&json!({ "event": "property-change", "name": "media-title", "data": "A video" }));
        assert_eq!(p.now().0, "A video");
    }
}
