//! mpv plays the queue: one process per play, followed over its JSON socket. It shows itself to the desktop through
//! mpv-mpris (media keys, the frame's player, repeat, the position).

use std::os::unix::net::UnixStream;
use std::sync::mpsc::Sender;

use luneo_proto::mpv::Mpv;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Ev;
use crate::tube::{Stream, Track};

/// A channel or playlist plays its first 25 videos (yt-dlp would resolve a whole channel first).
const PLAYLIST_END: &str = "--ytdl-raw-options-append=playlist-end=25";

pub struct Player {
    mpv: Mpv,
    /// Which mpv the events belong to.
    pub run: u64,
    pub queue: Vec<Track>,
    /// The entry whose stream address mpv got instead of the track's own.
    first: Option<(usize, String)>,
    /// mpv's playlist: file name, and the list a video came from.
    list: Vec<(String, String)>,
    pos: Option<usize>,
    /// mpv's title of what plays.
    title: String,
    pub paused: bool,
    volume: Option<f64>,
    /// Seconds into the track, as of the pause.
    secs: f64,
}

/// Request id of the question where mpv is.
const WHERE: u64 = 7;

/// What a player that ended while paused leaves behind: it goes on from here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub queue: Vec<Track>,
    pub at: usize,
    pub secs: f64,
    pub volume: Option<f64>,
}

impl Player {
    /// Plays `k.queue` from entry `k.at` on; `stream` is that entry's.
    pub fn start(run: u64, k: Kept, stream: Option<Stream>, tx: &Sender<Ev>) -> Result<Player, String> {
        let mut c = luneo_proto::spawn::command("mpv");
        c.args(["--no-video", "--no-terminal", "--force-window=no", "--ytdl-format=bestaudio/best", PLAYLIST_END, "--title=luneo music"]);
        c.arg("--audio-client-name=Music");
        if let Some(v) = k.volume {
            c.arg(format!("--volume={}", v.clamp(0.0, 100.0)));
        }
        if k.at > 0 {
            c.arg(format!("--playlist-start={}", k.at));
        }
        // Tests: never on the real speakers (`null`, or a device such as `pipewire/SINK`).
        if let Ok(ao) = std::env::var("LUNEO_MUSIC_AO") {
            c.arg(format!("--{}={ao}", if ao.contains('/') { "audio-device" } else { "ao" }));
        }
        for (i, t) in k.queue.iter().enumerate() {
            let s = stream.as_ref().filter(|_| i == k.at);
            // Options only for this entry.
            c.arg("--{");
            if i == k.at && k.secs > 0.0 {
                c.arg(format!("--start={:.1}", k.secs));
            }
            if let Some(s) = s {
                c.arg(format!("--force-media-title={}", t.title));
                if !s.user_agent.is_empty() {
                    c.arg(format!("--user-agent={}", s.user_agent));
                }
            }
            c.arg(s.map_or_else(|| t.url(), |s| s.url.clone())).arg("--}");
        }
        let tx = tx.clone();
        let mpv = Mpv::start(crate::NAME, run, c, move |s| tx.send(Ev::Mpv(run, s)).is_ok())?;
        Ok(Player {
            mpv, run, queue: k.queue, first: stream.map(|s| (k.at, s.url)), list: Vec::new(), pos: Some(k.at), title: String::new(), paused: false, volume: k.volume, secs: 0.0,
        })
    }

    pub fn pid(&self) -> u32 {
        self.mpv.pid()
    }

    pub fn connected(&mut self, out: UnixStream) {
        if let Err(e) = self.mpv.connected(out) {
            eprintln!("{}: {e}", crate::NAME);
        }
        for (i, n) in ["pause", "playlist", "playlist-pos", "media-title", "volume"].iter().enumerate() {
            let _ = self.cmd(json!(["observe_property", i + 1, n]));
        }
    }

    fn cmd(&mut self, c: Value) -> Result<(), String> {
        self.mpv.cmd(c)
    }

    /// Whether mpv's entry `e` is queue entry `i` (or one of its videos).
    fn is(&self, i: usize, e: &(String, String)) -> bool {
        let u = self.queue[i].url();
        e.0 == u || e.1 == u || self.first.as_ref().is_some_and(|(k, u)| *k == i && *u == e.0)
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

    /// mpv's playlist has one entry per queue entry (also before mpv told it: it was started with the queue).
    fn plain(&self) -> bool {
        self.list.is_empty() || self.list.len() == self.queue.len()
    }

    pub fn jump(&mut self, i: usize) -> Result<(), String> {
        let at = if self.plain() { Some(i) } else { self.list.iter().position(|e| self.is(i, e)) };
        self.cmd(json!(["playlist-play-index", at.ok_or("the player doesn't have this track any more")?]))?;
        self.cmd(json!(["set_property", "pause", false]))
    }

    /// Takes entry `i` out (the one playing: the next one plays).
    pub fn remove(&mut self, i: usize) -> Result<Track, String> {
        let all: Vec<usize> = if self.plain() { vec![i] } else { (0..self.list.len()).filter(|&k| self.is(i, &self.list[k])).collect() };
        for k in all.into_iter().rev() {
            self.cmd(json!(["playlist-remove", k]))?;
            // mpv tells the new list in a moment; until then this one counts.
            if k < self.list.len() {
                self.list.remove(k);
            }
            if let Some(p) = self.pos.as_mut().filter(|p| **p > k) {
                *p -= 1;
            }
        }
        self.first = self.first.take().filter(|(k, _)| *k != i).map(|(k, u)| (if k > i { k - 1 } else { k }, u));
        Ok(self.queue.remove(i))
    }

    /// Whether something changed that is shown.
    pub fn event(&mut self, v: &Value) -> bool {
        if v["request_id"] == WHERE {
            self.secs = v["data"].as_f64().unwrap_or(self.secs);
            return false;
        }
        // Paused, or moved while paused: where it is counts when the pause gets long.
        let moved = v["event"] == "playback-restart" && self.paused;
        if moved || v["event"] == "property-change" && v["name"] == "pause" && v["data"] == true {
            let _ = self.mpv.send(&json!({ "command": ["get_property", "time-pos"], "request_id": WHERE }));
        }
        if v["event"] != "property-change" {
            return false;
        }
        let d = &v["data"];
        match v["name"].as_str().unwrap_or("") {
            "pause" => self.paused = d == true,
            "volume" => self.volume = d.as_f64(),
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

    /// What it takes to go on later (None: mpv plays nothing of the queue).
    pub fn keep(&self) -> Option<Kept> {
        let at = self.current()?;
        // In a channel or playlist the video isn't known by itself: it starts over.
        let secs = if self.queue[at].single() { self.secs } else { 0.0 };
        Some(Kept { queue: self.queue.clone(), at, secs, volume: self.volume })
    }

    pub fn quit(self) {
        self.mpv.quit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(ids: &[&str]) -> Player {
        let queue = ids.iter().map(|i| Track { id: i.to_string(), title: format!("T {i}"), channel: "C".into(), duration: 9 }).collect();
        Player { mpv: luneo_proto::mpv::fake(), run: 1, queue, first: Some((0, "https://stream/1".into())), list: Vec::new(), pos: Some(0), title: String::new(), paused: false, volume: None, secs: 0.0 }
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
    fn before_mpv_tells_its_list() {
        let mut p = player(&["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"]);
        assert_eq!((p.jump(1), p.remove(2).map(|t| t.id)), (Ok(()), Ok("ccccccccccc".into())));
        assert_eq!((p.queue.len(), p.jump(1)), (2, Ok(())));
    }

    #[test]
    fn keeps_where_it_was() {
        let mut p = player(&["aaaaaaaaaaa", "bbbbbbbbbbb", "UCpiM1VjFQ5Ke7lW6LICmYzA"]);
        for (n, d) in [("volume", json!(40.0)), ("playlist-pos", json!(1)), ("pause", json!(true))] {
            p.event(&json!({ "event": "property-change", "name": n, "data": d }));
        }
        p.event(&json!({ "request_id": WHERE, "error": "success", "data": 61.5 }));
        assert_eq!(p.keep().map(|k| (k.at, k.secs, k.volume, k.queue.len())), Some((1, 61.5, Some(40.0), 3)));
        assert_eq!(p.remove(0).map(|t| t.id), Ok("aaaaaaaaaaa".into()));
        assert_eq!((p.first.clone(), p.keep().map(|k| k.at)), (None, Some(0)));
        p.event(&json!({ "event": "property-change", "name": "playlist-pos", "data": 1 }));
        assert_eq!(p.keep().map(|k| k.secs), Some(0.0), "a channel starts over");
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
