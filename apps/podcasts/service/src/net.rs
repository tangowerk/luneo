//! Everything from the internet: feeds, Apple's podcast directory, covers, downloads. Blocking, run on threads.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use crate::feed::{self, Feed};

pub const AGENT: &str = concat!("luneo/", env!("CARGO_PKG_VERSION"));
const MAX_FEED: u64 = 64 << 20;
const MAX_PICTURE: u64 = 24 << 20;
const MAX_EPISODE: u64 = 4 << 30;
/// Side of a stored cover in pixels.
const COVER: u32 = 640;

fn agent(all: Option<Duration>) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(all)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .user_agent(AGENT)
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// An error in words for the window.
fn say(e: ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(404 | 410) => "it isn't there any more (404)".into(),
        ureq::Error::StatusCode(c) => format!("the server answered {c}"),
        ureq::Error::HostNotFound => "no such server (or no internet)".into(),
        ureq::Error::Timeout(_) => "the server didn't answer in time".into(),
        e => e.to_string(),
    }
}

pub struct Got {
    pub feed: Feed,
    pub etag: String,
    pub modified: String,
}

/// Fetches a feed; None: unchanged since `etag` / `modified`.
pub fn feed(url: &str, etag: &str, modified: &str) -> Result<Option<Got>, String> {
    let mut q = agent(Some(Duration::from_secs(60))).get(url).header("Accept", "application/rss+xml, application/xml, text/xml, */*;q=0.5");
    if !etag.is_empty() {
        q = q.header("If-None-Match", etag);
    }
    if !modified.is_empty() {
        q = q.header("If-Modified-Since", modified);
    }
    let mut r = q.call().map_err(say)?;
    if r.status().as_u16() == 304 {
        return Ok(None);
    }
    let h = |k: &str| r.headers().get(k).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let (etag, modified) = (h("etag"), h("last-modified"));
    let b = r.body_mut().with_config().limit(MAX_FEED).read_to_vec().map_err(say)?;
    Ok(Some(Got { feed: feed::parse(&b)?, etag, modified }))
}

/// The feed behind an address the user pasted: the feed itself, a page in Apple's directory, or a web page
/// that names its feed.
pub fn resolve(url: &str) -> Result<(String, Got), String> {
    if url.contains("://podcasts.apple.com/") || url.contains("://itunes.apple.com/") {
        let id: String = url.rsplit("/id").next().unwrap_or("").chars().take_while(char::is_ascii_digit).collect();
        let v: Value = serde_json::from_slice(&bytes(&format!("https://itunes.apple.com/lookup?id={id}"), 1 << 20)?).unwrap_or_default();
        let u = v["results"][0]["feedUrl"].as_str().filter(|u| feed::web(u)).ok_or("Apple names no feed for this podcast")?.to_string();
        let g = feed(&u, "", "")?.ok_or("no answer")?;
        return Ok((u, g));
    }
    let e = match feed(url, "", "") {
        Ok(Some(g)) => return Ok((url.into(), g)),
        Ok(None) => "no answer".to_string(),
        Err(e) => e,
    };
    let page = bytes(url, 4 << 20).map_err(|_| e.clone())?;
    let u = feed::named_in(&String::from_utf8_lossy(&page), url).ok_or(e)?;
    let g = feed(&u, "", "")?.ok_or("no answer")?;
    Ok((u, g))
}

pub fn bytes(url: &str, max: u64) -> Result<Vec<u8>, String> {
    if !feed::web(url) {
        return Err("not a web address".into());
    }
    agent(Some(Duration::from_secs(60))).get(url).call().map_err(say)?.body_mut().with_config().limit(max).read_to_vec().map_err(say)
}

/// Apple's directory by name. `LUNEO_POD_DIRECTORY` replaces its address in tests.
pub fn search(q: &str) -> Result<Vec<Value>, String> {
    let base = std::env::var("LUNEO_POD_DIRECTORY").unwrap_or_else(|_| "https://itunes.apple.com/search".into());
    let lang = std::env::var("LANG").unwrap_or_default();
    let country = lang.split(['_', '.']).nth(1).filter(|c| c.len() == 2 && c.is_ascii()).unwrap_or("US").to_string();
    let mut r = agent(Some(Duration::from_secs(15)))
        .get(&base)
        .query("media", "podcast")
        .query("limit", "25")
        .query("country", &country)
        .query("term", q)
        .call()
        .map_err(say)?;
    let b = r.body_mut().with_config().limit(4 << 20).read_to_vec().map_err(say)?;
    let v: Value = serde_json::from_slice(&b).map_err(|_| "the directory gave no list")?;
    let s = |x: &Value, k: &str| x[k].as_str().unwrap_or("").to_string();
    Ok(v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|x| feed::web(x["feedUrl"].as_str().unwrap_or("")))
        .map(|x| json!({ "url": s(x, "feedUrl"), "title": s(x, "collectionName"), "author": s(x, "artistName"), "genre": s(x, "primaryGenreName"), "count": x["trackCount"] }))
        .collect())
}

/// Fetches a cover and stores it small (publishers send up to 3000×3000).
pub fn cover(url: &str, to: &Path) -> Result<(), String> {
    let b = bytes(url, MAX_PICTURE)?;
    let raw = to.with_extension("raw");
    let small = to.with_extension("tmp.jpg");
    std::fs::write(&raw, b).map_err(|e| e.to_string())?;
    let vf = format!("scale={COVER}:{COVER}:force_original_aspect_ratio=increase,crop={COVER}:{COVER}");
    let r = luneo_proto::spawn::command("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-protocol_whitelist", "file", "-i"])
        .arg(&raw)
        .args(["-frames:v", "1", "-vf", &vf, "-q:v", "3"])
        .arg(&small)
        .output();
    let _ = std::fs::remove_file(&raw);
    match r {
        Ok(o) if o.status.success() => std::fs::rename(&small, to).map_err(|e| e.to_string()),
        Ok(_) => {
            let _ = std::fs::remove_file(&small);
            Err("not a picture".into())
        }
        Err(e) => Err(format!("ffmpeg: {e}")),
    }
}

/// Downloads an episode to `to`; `part` hears how far it is (0–1), `stop` ends it.
pub fn download(url: &str, to: &Path, stop: &AtomicBool, mut part: impl FnMut(f64)) -> Result<(), String> {
    if !feed::web(url) {
        return Err("not a web address".into());
    }
    let r = agent(None).get(url).call().map_err(say)?;
    let len = r.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let mut body = r.into_body().into_with_config().limit(MAX_EPISODE).reader();
    let tmp = to.with_extension("part");
    let mut run = || -> Result<(), String> {
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 128 << 10];
        let mut done = 0u64;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(String::new());
            }
            let n = body.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            if len > 0 {
                part(done as f64 / len as f64);
            }
        }
        if done == 0 || done < len {
            return Err("the download broke off".into());
        }
        f.sync_all().map_err(|e| e.to_string())
    };
    let r = run().and_then(|_| std::fs::rename(&tmp, to).map_err(|e| e.to_string()));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}
