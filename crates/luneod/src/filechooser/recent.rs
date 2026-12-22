//! "Recent" and the last folder per app (B-173 step 4): files other apps opened
//! (`recently-used.xbel`) and those picked through luneo (palette and dialog, the palette's
//! frecency under `file:<path>`), ranked by how often and how lately; and the folder each app's
//! dialog was last answered in (`$XDG_STATE_HOME/luneo/filechooser.json`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::model::Entry;

/// Entries shown under Recent.
const MAX: usize = 80;

/// One use record: path, last use (seconds since the epoch), how often.
pub type Use = (PathBuf, u64, u32);

/// The bookmarks of a `recently-used.xbel` (local files only).
pub fn parse_xbel(text: &str) -> Vec<Use> {
    let mut v = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("<bookmark ") {
        rest = &rest[i + 10..];
        let end = rest.find("</bookmark>").unwrap_or(rest.len());
        let (body, tail) = rest.split_at(end);
        rest = tail;
        let head = body.split('>').next().unwrap_or("");
        let Some(href) = attr(head, "href") else { continue };
        let Some(p) = xml_unescape(&href).strip_prefix("file://").map(super::unescape) else { continue };
        let last = ["modified", "visited", "added"].iter().filter_map(|a| attr(head, a)).filter_map(|t| iso_time(&t)).max().unwrap_or(0);
        let mut count = 0u32;
        let mut b = body;
        while let Some(k) = b.find("count=\"") {
            b = &b[k + 7..];
            count += b.split('"').next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        }
        v.push((PathBuf::from(p), last, count.max(1)));
    }
    v
}

fn attr(head: &str, name: &str) -> Option<String> {
    let key = format!(" {name}=\"");
    let i = format!(" {head}").find(&key)?;
    let s = &head[i + key.len() - 1..];
    Some(s.split('"').next()?.to_string())
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// `2026-12-10T08:16:23.340814Z` as seconds since the epoch (UTC).
pub fn iso_time(s: &str) -> Option<u64> {
    let n = |a: usize, b: usize| s.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, mi, se) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + mi * 60 + se).ok()
}

/// Uses merged by path, best first: how often × a weight for how lately (the palette's frecency).
pub fn rank(uses: Vec<Use>, now: u64) -> Vec<Use> {
    let mut m: HashMap<PathBuf, (u64, u32)> = HashMap::new();
    for (p, last, n) in uses {
        let e = m.entry(p).or_insert((0, 0));
        e.0 = e.0.max(last);
        e.1 = e.1.saturating_add(n);
    }
    let mut v: Vec<Use> = m.into_iter().map(|(p, (l, n))| (p, l, n)).collect();
    let score = |u: &Use| u.2.min(50) as f32 * crate::frecency::recency(now.saturating_sub(u.1));
    v.sort_by(|a, b| score(b).total_cmp(&score(a)).then(b.1.cmp(&a.1)));
    v
}

/// Uses of files by other apps (`recently-used.xbel`).
fn foreign() -> Vec<Use> {
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| crate::wsdir::expand(crate::wsdir::HOME).join(".local/share"));
    std::fs::read_to_string(xdg.join("recently-used.xbel")).map(|t| parse_xbel(&t)).unwrap_or_default()
}

/// The `max` files and folders used last that still exist (path, folder or not, last use), newest first. `own`: luneo's uses.
pub fn latest(own: Vec<(String, u32, u64)>, max: usize) -> Vec<(PathBuf, bool, u64)> {
    let mut uses = foreign();
    uses.extend(own.into_iter().filter(|(k, ..)| k.starts_with('/')).map(|(k, n, last)| (PathBuf::from(k), last, n)));
    let mut v = rank(uses, crate::items::unix_now());
    v.sort_by_key(|u| std::cmp::Reverse(u.1));
    v.into_iter().filter_map(|(p, last, _)| std::fs::metadata(&p).ok().map(|m| (p, m.is_dir(), last))).take(max).collect()
}

/// The Recent listing: existing files and folders, best first.
pub fn list(fr: Option<&crate::frecency::Frecency>) -> Vec<Entry> {
    let mut uses = foreign();
    if let Some(f) = fr {
        uses.extend(f.uses("file:").into_iter().filter(|(k, ..)| k.starts_with('/')).map(|(k, n, last)| (PathBuf::from(k), last, n)));
    }
    let mut out = Vec::new();
    for (p, ..) in rank(uses, crate::items::unix_now()) {
        let Ok(m) = std::fs::metadata(&p) else { continue };
        let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
        out.push(Entry { name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() }, mtime, at: Some(p) });
        if out.len() >= MAX {
            break;
        }
    }
    out
}

fn folders_path() -> PathBuf {
    crate::frecency::default_path().with_file_name("filechooser.json")
}

/// The folder `app`'s dialog was last answered in, when it still exists.
pub fn last_folder(app: &str) -> Option<PathBuf> {
    if app.is_empty() {
        return None;
    }
    let m: HashMap<String, PathBuf> = std::fs::read(folders_path()).ok().and_then(|b| serde_json::from_slice(&b).ok())?;
    m.get(app).filter(|p| p.is_dir()).cloned()
}

pub fn set_last_folder(app: &str, dir: &Path) {
    if app.is_empty() {
        return;
    }
    let path = folders_path();
    let mut m: HashMap<String, PathBuf> = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if m.get(app).is_some_and(|p| p == dir) {
        return;
    }
    m.insert(app.to_string(), dir.to_path_buf());
    // Apps that have not asked for a long time don't matter: keep the file small.
    if m.len() > 200 {
        let drop: Vec<String> = m.keys().filter(|k| *k != app).take(m.len() - 200).cloned().collect();
        for k in drop {
            m.remove(&k);
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("json.tmp");
    if let Ok(data) = serde_json::to_vec(&m)
        && std::fs::write(&tmp, data).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xbel_bookmarks_are_read() {
        let x = r#"<xbel><bookmark href="file:///home/user/a%20b.txt" added="2026-12-10T08:16:23.3Z" modified="2026-12-11T01:00:00.1Z" visited="2026-12-10T08:16:23Z">
<info><bookmark:application name="x" count="2"/><bookmark:application name="y" count="3"/></info></bookmark>
<bookmark href="https://example.org/" modified="2026-12-11T01:00:00Z"></bookmark>
<bookmark href="file:///tmp/R&amp;D" modified="2026-12-12T00:00:00Z"><info/></bookmark></xbel>"#;
        let v = parse_xbel(x);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, PathBuf::from("/home/user/a b.txt"));
        assert_eq!(v[0].1, iso_time("2026-12-11T01:00:00Z").unwrap());
        assert_eq!(v[0].2, 5);
        assert_eq!(v[1].0, PathBuf::from("/tmp/R&D"));
    }

    #[test]
    fn iso_times_are_utc_seconds() {
        assert_eq!(iso_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_time("2000-03-01T12:30:15.5Z"), Some(951_913_815));
        assert_eq!(iso_time("garbage"), None);
    }

    #[test]
    fn often_and_lately_ranks_first() {
        let now = 10_000_000;
        let v = rank(vec![("/a".into(), now - 30 * 86_400, 9), ("/b".into(), now - 60, 1), ("/b".into(), now - 600, 2), ("/c".into(), now - 3 * 86_400, 1)], now);
        let order: Vec<&str> = v.iter().map(|u| u.0.to_str().unwrap()).collect();
        assert_eq!(order, ["/b", "/a", "/c"]);
        assert_eq!(v[0].2, 3);
    }
}
