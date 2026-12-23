//! YouTube through yt-dlp: search, and a track's audio stream resolved ahead. Blocking, run on threads.
//!
//! YouTube serves a stream address only some seconds after it was requested: yt-dlp's `available_at` says ~6.5 s
//! (mpv's ytdl hook sleeps until then), a request before gets HTTP 403, and in practice the address often works right
//! after yt-dlp returns, at the latest ~4.5 s after the request (measured 2026-12-10). So the first results and the
//! selected one are resolved while the list is shown, and the address is tried every 250 ms until it is served: Enter
//! then plays at once, or as soon as YouTube serves it.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const RESULTS: usize = 15;
/// Between two tries whether YouTube serves an address yet.
const TRY_EVERY: Duration = Duration::from_millis(250);
/// Largest thumbnail.
const PICTURE: u64 = 8 << 20;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Track {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub channel: String,
    /// Seconds (0: unknown, e.g. a live stream).
    #[serde(default)]
    pub duration: u64,
}

impl Track {
    /// A channel hit of the search (YouTube channel ids: `UC` + 22 characters).
    pub fn is_channel(&self) -> bool {
        self.id.len() == 24 && self.id.starts_with("UC")
    }

    /// A playlist hit (ids `PL…`, `OL…`).
    pub fn is_playlist(&self) -> bool {
        self.id.len() > 20 && (self.id.starts_with("PL") || self.id.starts_with("OL"))
    }

    /// One video, no list of them.
    pub fn single(&self) -> bool {
        !self.is_channel() && !self.is_playlist()
    }

    /// What mpv plays: a video, a playlist, or a channel's newest videos (a channel id isn't a video: mpv skipped it
    /// and played the next result instead).
    pub fn url(&self) -> String {
        if self.is_channel() {
            format!("https://www.youtube.com/channel/{}/videos", self.id)
        } else if self.is_playlist() {
            format!("https://www.youtube.com/playlist?list={}", self.id)
        } else {
            format!("https://www.youtube.com/watch?v={}", self.id)
        }
    }

    /// Ids go into addresses and file names: nothing but YouTube's own alphabet.
    pub fn valid(&self) -> bool {
        (6..=64).contains(&self.id.len()) && self.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }
}

/// A track's audio stream resolved ahead.
#[derive(Clone, Debug)]
pub struct Stream {
    pub url: String,
    pub user_agent: String,
    /// Unix seconds before which YouTube refuses the address (0: none).
    pub available_at: u64,
    pub at: Instant,
}

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Runs yt-dlp and returns what it printed; an error is its last line.
fn ytdlp(args: &[&str]) -> Result<String, String> {
    // Tests: a fake one.
    let prog = std::env::var("LUNEO_MUSIC_YTDLP").unwrap_or_else(|_| "yt-dlp".into());
    let mut c = luneo_proto::spawn::command(prog);
    let out = c.args(args).stdin(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "yt-dlp isn't installed: sudo pacman -S yt-dlp mpv".to_string(),
        _ => format!("yt-dlp: {e}"),
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("yt-dlp failed").trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn search(q: &str) -> Result<Vec<Track>, String> {
    parse(&ytdlp(&["--flat-playlist", "-J", "--no-warnings", "--ignore-config", "--", &format!("ytsearch{RESULTS}:{q}")])?)
}

/// yt-dlp's flat search output → tracks.
fn parse(text: &str) -> Result<Vec<Track>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("yt-dlp output: {e}"))?;
    let entries = v["entries"].as_array().ok_or("yt-dlp output: no entries")?;
    let one = |e: &Value| {
        let s = |k: &str| e[k].as_str().map(String::from);
        let channel = s("channel").or_else(|| s("uploader")).unwrap_or_default();
        Some(Track { id: s("id")?, title: s("title")?, channel, duration: e["duration"].as_f64().unwrap_or(0.0) as u64 })
    };
    Ok(entries.iter().filter_map(one).filter(Track::valid).collect())
}

/// Resolves `url`'s audio stream and waits until YouTube serves it.
pub fn resolve(url: &str) -> Result<Stream, String> {
    let mut s = parse_stream(&ytdlp(&["--ignore-config", "--no-warnings", "--no-playlist", "-f", "bestaudio/best", "-J", "--", url])?)?;
    if s.available_at > 0 {
        wait_served(&mut s);
    }
    Ok(s)
}

/// yt-dlp's `-J` output for one format → the stream.
fn parse_stream(text: &str) -> Result<Stream, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("yt-dlp output: {e}"))?;
    let url = v["url"].as_str().filter(|u| u.starts_with("https://")).ok_or("yt-dlp output: no stream url")?.to_string();
    let user_agent = v.pointer("/http_headers/User-Agent").and_then(Value::as_str).unwrap_or("").to_string();
    Ok(Stream { url, user_agent, available_at: v["available_at"].as_u64().unwrap_or(0), at: Instant::now() })
}

fn agent(all: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(Some(all))
        .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// Tries the address (a one-byte range) right away, often served well before `available_at`, until 1 s after it.
/// Served: `available_at` = 0.
fn wait_served(s: &mut Stream) {
    // A short timeout: a stalled try must not hold the start up (one hung ~20 s).
    let agent = agent(Duration::from_secs(2));
    while unix_now() <= s.available_at + 1 {
        let mut req = agent.get(&s.url).header("Range", "bytes=0-0");
        if !s.user_agent.is_empty() {
            req = req.header("User-Agent", &s.user_agent);
        }
        if req.call().is_ok() {
            (s.available_at, s.at) = (0, Instant::now());
            return;
        }
        std::thread::sleep(TRY_EVERY);
    }
}

/// Fetches a video's thumbnail into `to`.
pub fn picture(id: &str, to: &Path) -> Result<(), String> {
    let url = format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg");
    let mut r = agent(Duration::from_secs(15)).get(&url).call().map_err(|e| e.to_string())?;
    let b = r.body_mut().with_config().limit(PICTURE).read_to_vec().map_err(|e| e.to_string())?;
    let part = to.with_extension("part");
    std::fs::write(&part, b).and_then(|_| std::fs::rename(&part, to)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flat_search() {
        let j = r#"{"entries":[{"id":"abcdefghijk","title":"Song","channel":"Band","duration":215.0},{"id":"x"},{"id":"live1234567","title":"Radio","uploader":"Station","duration":null},{"id":"../../../etc","title":"Bad"}]}"#;
        let v = parse(j).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].channel.as_str(), v[0].duration, v[1].channel.as_str(), v[1].duration), ("Band", 215, "Station", 0));
        assert_eq!(v[0].url(), "https://www.youtube.com/watch?v=abcdefghijk");
        let ch = Track { id: "UCpiM1VjFQ5Ke7lW6LICmYzA".into(), ..Track::default() };
        assert_eq!(ch.url(), "https://www.youtube.com/channel/UCpiM1VjFQ5Ke7lW6LICmYzA/videos");
        assert!(ch.valid() && !ch.single() && v[0].single());
    }

    #[test]
    fn parses_stream() {
        let j = r#"{"id":"abc","url":"https://rr1.googlevideo.com/videoplayback?x=1","available_at":1796864967,"http_headers":{"User-Agent":"Mozilla/5.0 X"}}"#;
        let s = parse_stream(j).unwrap();
        assert_eq!((s.available_at, s.user_agent.as_str()), (1796864967, "Mozilla/5.0 X"));
        assert!(parse_stream(r#"{"id":"abc"}"#).is_err());
        assert_eq!(parse_stream(r#"{"url":"https://a/b"}"#).unwrap().available_at, 0);
    }
}
