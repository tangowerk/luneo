//! What luneo knows of the browser besides its tabs (B-199 step 4b, SPEC C4/C6): bookmarks and
//! history for the search, downloads for the status line, site icons for app tiles. The extension
//! sends them; luneod keeps them in memory only (Chrome stays their owner).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use serde_json::Value as Json;

use crate::app::App;

/// History rows luneod keeps (newest first); the extension sends at most its own limit.
const HISTORY_MAX: usize = 3000;
/// Finished downloads stay in the status line this long (ms).
const DONE_SHOWN_MS: u64 = 60_000;

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub url: String,
    pub title: String,
    /// The bookmark's folder (empty for history).
    pub folder: String,
    pub visits: u32,
    /// Last visit (ms since the epoch; 0 for bookmarks).
    pub last: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Download {
    pub id: i64,
    pub file: String,
    pub state: String,
    pub received: u64,
    pub total: u64,
    pub paused: bool,
    pub error: String,
    /// When luneod saw it end (ms, monotonic since luneod's start); 0 while it runs.
    pub ended: u64,
}

impl Download {
    pub fn running(&self) -> bool {
        self.state == "in_progress"
    }

    pub fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }
}

#[derive(Default)]
pub struct State {
    pub bookmarks: Vec<Page>,
    pub history: Vec<Page>,
    /// Lists arriving in parts.
    bookmarks_next: Vec<Page>,
    history_next: Vec<Page>,
    pub downloads: BTreeMap<i64, Download>,
    /// Host → its site icon's file (named after its content: a new icon is a new image).
    icons: HashMap<String, PathBuf>,
    /// URLs bookmarked (the star).
    marked: HashSet<String>,
    started: Option<std::time::Instant>,
}

fn now_ms(st: &State) -> u64 {
    st.started.map_or(0, |s| s.elapsed().as_millis() as u64)
}

fn page(v: &Json) -> Option<Page> {
    let url = v["url"].as_str()?.to_string();
    Some(Page {
        url,
        title: v["title"].as_str().unwrap_or("").to_string(),
        folder: v["folder"].as_str().unwrap_or("").to_string(),
        visits: v["visits"].as_u64().unwrap_or(0) as u32,
        last: v["last"].as_u64().unwrap_or(0),
    })
}

/// The folder site icons go to.
fn icon_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")
    });
    let guest = std::env::var_os("LUNEO_GUEST").is_some();
    base.join(if guest { "luneo-guest" } else { "luneo" }).join("site-icons")
}

/// A host fit for a file name (only what a host has: letters, digits, dots, dashes).
fn host_ok(host: &str) -> bool {
    !host.is_empty() && host.len() < 200 && !host.starts_with('.') && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// The icon file for `host` with content hash `hash`: `<host>@<hash>.png`.
fn icon_file(host: &str, hash: u64) -> Option<PathBuf> {
    host_ok(host).then(|| icon_dir().join(format!("{host}@{hash:016x}.png")))
}

/// The site icon of `url`'s host, if the extension sent one.
pub fn icon_path(app: &App, url: &str) -> Option<PathBuf> {
    app.ui.browser.pages.icons.get(url_host(url)).cloned()
}

/// The host of a URL as Chrome names it (no `www.` stripped: the extension names it so).
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    rest.split(':').next().unwrap_or(rest)
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes: Vec<u8> = s.bytes().filter(|c| *c != b'=' && !c.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= val(*c)? << (18 - 6 * i);
        }
        let b = n.to_be_bytes();
        out.extend_from_slice(&b[1..chunk.len().max(1)]);
    }
    Some(out)
}

/// A message about pages, downloads or icons. True when it was one.
pub fn event(app: &mut App, msg: &Json) -> bool {
    let st = &mut app.ui.browser.pages;
    match msg["type"].as_str().unwrap_or("") {
        // Long lists come in parts (`reset` on the first, `done` on the last).
        "bookmarks" => {
            let reset = msg["reset"].as_bool().unwrap_or(true);
            if reset {
                st.bookmarks_next.clear();
            }
            st.bookmarks_next.extend(msg["items"].as_array().into_iter().flatten().filter_map(page));
            if msg["done"].as_bool().unwrap_or(true) {
                st.bookmarks = std::mem::take(&mut st.bookmarks_next);
                st.marked = st.bookmarks.iter().map(|b| b.url.clone()).collect();
                crate::frame::touch(app);
                crate::palette::pages_changed(app);
            }
        }
        "history" => {
            if msg["reset"].as_bool().unwrap_or(true) {
                st.history_next.clear();
            }
            st.history_next.extend(msg["items"].as_array().into_iter().flatten().filter_map(page));
            if msg["done"].as_bool().unwrap_or(true) {
                let mut h = std::mem::take(&mut st.history_next);
                h.sort_by(|a, b| b.last.cmp(&a.last));
                h.truncate(HISTORY_MAX);
                st.history = h;
                crate::palette::pages_changed(app);
            }
        }
        "visit" => {
            if let Some(p) = page(msg) {
                st.history.retain(|h| h.url != p.url);
                st.history.insert(0, p);
                st.history.truncate(HISTORY_MAX);
            }
        }
        "download" => {
            let Some(id) = msg["id"].as_i64() else { return true };
            let now = now_ms(st);
            let st = &mut app.ui.browser.pages;
            let old_ended = st.downloads.get(&id).map_or(0, |d| d.ended);
            let mut d = Download {
                id,
                file: msg["file"].as_str().unwrap_or("").to_string(),
                state: msg["state"].as_str().unwrap_or("in_progress").to_string(),
                received: msg["received"].as_u64().unwrap_or(0),
                total: msg["total"].as_u64().unwrap_or(0),
                paused: msg["paused"].as_bool().unwrap_or(false),
                error: msg["error"].as_str().unwrap_or("").to_string(),
                ended: old_ended,
            };
            if !d.running() && d.ended == 0 {
                // One already over when luneod first hears of it (the list at connect) isn't news.
                let known = st.downloads.contains_key(&id);
                d.ended = if known { now.max(1) } else { 1 };
            }
            st.downloads.insert(id, d);
            crate::frame::touch(app);
        }
        "download-gone" => {
            if let Some(id) = msg["id"].as_i64() {
                st.downloads.remove(&id);
                crate::frame::touch(app);
            }
        }
        "icon" => {
            let (Some(host), Some(png)) = (msg["host"].as_str(), msg["png"].as_str()) else { return true };
            let Some(bytes) = base64_decode(png).filter(|b| b.starts_with(b"\x89PNG")) else { return true };
            let Some(path) = icon_file(host, crate::browser::fnv(&bytes)) else { return true };
            if st.icons.get(host) == Some(&path) {
                return true;
            }
            let _ = std::fs::create_dir_all(icon_dir());
            if std::fs::write(&path, bytes).is_ok() {
                if let Some(old) = st.icons.insert(host.to_string(), path) {
                    let _ = std::fs::remove_file(old);
                }
                crate::frame::touch(app);
            }
        }
        _ => return false,
    }
    true
}

/// At start: icons written before stay known.
pub fn setup(app: &mut App) {
    let st = &mut app.ui.browser.pages;
    st.started = Some(std::time::Instant::now());
    for e in std::fs::read_dir(icon_dir()).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        match name.strip_suffix(".png").and_then(|n| n.split_once('@')) {
            Some((h, _)) if host_ok(h) => {
                st.icons.insert(h.to_string(), e.path());
            }
            _ => {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// Whether `url` is bookmarked.
pub fn marked(app: &App, url: &str) -> bool {
    app.ui.browser.pages.marked.contains(url)
}

/// The star: bookmark the page, or take its bookmark away.
pub fn toggle_mark(app: &mut App, url: &str, title: &str) {
    if url.is_empty() {
        return;
    }
    // Shown at once; the extension's new list follows.
    let st = &mut app.ui.browser.pages;
    if !st.marked.remove(url) {
        st.marked.insert(url.to_string());
    }
    crate::browser::cmd(app, serde_json::json!({ "cmd": "bookmark", "url": url, "title": title }));
    crate::frame::touch(app);
}

/// Downloads the status line shows: running ones, and ones that ended a moment ago.
pub fn shown_downloads(app: &App) -> Vec<Download> {
    let now = now_ms(&app.ui.browser.pages);
    app.ui.browser.pages.downloads.values().filter(|d| d.running() || (d.ended > 1 && now.saturating_sub(d.ended) < DONE_SHOWN_MS)).cloned().collect()
}

/// A URL shortened for a row's detail: host and path, no scheme, no `www.`.
pub fn short_url(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.strip_prefix("www.").unwrap_or(rest);
    rest.trim_end_matches('/').to_string()
}

/// Rows for the search: bookmarks, then history pages that aren't bookmarks (one per URL).
pub fn rows(app: &App) -> (Vec<&Page>, Vec<&Page>) {
    let st = &app.ui.browser.pages;
    let mut seen: HashMap<&str, ()> = HashMap::new();
    let bm: Vec<&Page> = st.bookmarks.iter().filter(|b| seen.insert(b.url.as_str(), ()).is_none()).collect();
    let hist: Vec<&Page> = st.history.iter().filter(|h| !h.url.starts_with("chrome") && seen.insert(h.url.as_str(), ()).is_none()).collect();
    (bm, hist)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64() {
        assert_eq!(base64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(base64_decode("aGVsbG8hIQ==").as_deref(), Some(&b"hello!!"[..]));
        assert_eq!(base64_decode("YWJj").as_deref(), Some(&b"abc"[..]));
        assert!(base64_decode("a*b").is_none());
    }

    #[test]
    fn hosts_and_files() {
        assert_eq!(url_host("https://user@www.example.org:8080/x?y"), "www.example.org");
        assert!(icon_file("../etc", 1).is_none());
        assert!(icon_file("a/b", 1).is_none());
        assert!(icon_file("example.org", 1).is_some_and(|p| p.ends_with("example.org@0000000000000001.png")));
        assert_eq!(short_url("https://www.example.org/a/"), "example.org/a");
    }
}
