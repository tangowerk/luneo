//! Covers from the libretro-thumbnails collection on GitHub, found by the usual file names. Blocking, run on a thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::catalogue::System;
use crate::library::title;

const AGENT: &str = concat!("luneo/", env!("CARGO_PKG_VERSION"));
/// The list of names and a cover that wasn't found are asked for again after this.
const STALE: Duration = Duration::from_secs(30 * 86_400);

fn agent(limit: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .user_agent(AGENT)
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

pub fn get(url: &str) -> Result<Vec<u8>, String> {
    get_within(url, Duration::from_secs(40))
}

pub fn get_within(url: &str, limit: Duration) -> Result<Vec<u8>, String> {
    let mut r = agent(limit).get(url).call().map_err(|e| e.to_string())?;
    r.body_mut().with_config().limit(24 << 20).read_to_vec().map_err(|e| e.to_string())
}

fn dir() -> PathBuf {
    crate::state_dir().join("covers")
}

pub fn path(s: &System, name: &str) -> PathBuf {
    dir().join(s.id).join(format!("{name}.png"))
}

fn fresh(p: &Path) -> bool {
    p.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() < STALE)
}

/// Whether it makes sense to ask for this cover.
pub fn wanted(s: &System, name: &str) -> bool {
    let p = path(s, name);
    !p.exists() && !fresh(&p.with_extension("none"))
}

/// The names of all covers of a system.
fn names(s: &System) -> Result<Vec<String>, String> {
    let kept = dir().join(format!("{}.txt", s.id));
    if !fresh(&kept) {
        let v = get(&format!("https://api.github.com/repos/libretro-thumbnails/{}/git/trees/master:Named_Boxarts", s.covers))
            .and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string()));
        match v {
            Ok(v) => {
                let l: Vec<&str> = v["tree"].as_array().into_iter().flatten().filter_map(|f| f["path"].as_str()?.strip_suffix(".png")).collect();
                std::fs::create_dir_all(dir()).and_then(|()| std::fs::write(&kept, l.join("\n"))).map_err(|e| e.to_string())?;
            }
            // An old list is better than none.
            Err(e) if !kept.exists() => return Err(e),
            Err(_) => {}
        }
    }
    Ok(std::fs::read_to_string(&kept).map_err(|e| e.to_string())?.lines().map(String::from).collect())
}

/// Letters and digits of the title, without a leading or trailing article.
fn key(name: &str) -> String {
    let t = title(name).to_lowercase().replace('&', "and");
    let t = t.strip_prefix("the ").unwrap_or(&t);
    t.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The best cover for a file name: the same name, else the same title, best with the same region.
fn best<'a>(all: &'a [String], name: &str) -> Option<&'a String> {
    // These can't be in the collection's names.
    let same = name.replace(['&', '*', '/', ':', '`', '<', '>', '?', '\\', '|', '"'], "_");
    let region = |n: &str| n.split('(').nth(1).map(|r| r.trim().trim_end_matches(')').to_string());
    let (k, r) = (key(name), region(name));
    all.iter().find(|n| **n == same).or_else(|| {
        let mut same: Vec<&String> = all.iter().filter(|n| !k.is_empty() && key(n) == k).collect();
        same.sort_by_key(|n| (region(n) != r, n.len()));
        same.first().copied()
    })
}

fn encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Fetches a game's cover. `Ok(false)`: there is none.
pub fn fetch(s: &System, name: &str) -> Result<bool, String> {
    let to = path(s, name);
    std::fs::create_dir_all(to.parent().unwrap_or(&to)).map_err(|e| e.to_string())?;
    let all = names(s)?;
    let none = || std::fs::write(to.with_extension("none"), "").map(|()| false).map_err(|e| e.to_string());
    let Some(found) = best(&all, &crate::arcade::full(s, name)) else { return none() };
    let url = |n: &str| format!("https://raw.githubusercontent.com/libretro-thumbnails/{}/master/Named_Boxarts/{}", s.covers, encoded(n));
    let mut b = get(&url(&format!("{found}.png")))?;
    // Links in the collection arrive as the name they point to.
    if b.len() < 300 && !b.starts_with(b"\x89PNG") {
        let other = String::from_utf8_lossy(&b).trim().to_string();
        if !other.ends_with(".png") || other.contains('/') {
            return none();
        }
        b = get(&url(&other))?;
    }
    if !b.starts_with(b"\x89PNG") {
        return none();
    }
    let tmp = to.with_extension("part");
    std::fs::write(&tmp, b).and_then(|()| std::fs::rename(&tmp, &to)).map(|()| true).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_by_name() {
        let all: Vec<String> =
            ["Great Moss Sisters, The (USA)", "Great Moss Sisters, The (Europe)", "Owl _ Bear (USA)", "Comet (Japan)"].map(String::from).into();
        let f = |n: &str| best(&all, n).map(String::as_str);
        assert_eq!(f("Owl & Bear (USA)"), Some("Owl _ Bear (USA)"));
        assert_eq!(f("Great Moss Sisters (Europe) (Rev 1)"), Some("Great Moss Sisters, The (Europe)"));
        assert_eq!(f("Comet (USA)"), Some("Comet (Japan)"));
        assert_eq!(f("Comet 2 (USA)"), None);
        assert_eq!(encoded("A b(ü).png"), "A%20b%28%C3%BC%29.png");
    }
}
