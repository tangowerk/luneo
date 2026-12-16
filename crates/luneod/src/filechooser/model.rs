//! The file chooser's model, without drawing or D-Bus: folder listings, the app's filters (globs
//! and MIME types), the save name and its extension, and the URIs that go back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// One folder entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
    /// Modified, seconds since the epoch (0: unknown).
    pub mtime: i64,
    /// Where it is, for entries from elsewhere (Recent, file search); None: in the shown folder.
    pub at: Option<PathBuf>,
}

impl Entry {
    pub fn hidden(&self) -> bool {
        self.name.starts_with('.')
    }
}

/// The entries of `dir`: folders first, then files, each by name (case-insensitive, digits by value).
/// Links count as what they point to; broken ones as files.
pub fn list(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let meta = std::fs::metadata(e.path()).or_else(|_| e.metadata());
        let (isdir, size, mtime) = match meta {
            Ok(m) => {
                let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
                (m.is_dir(), if m.is_dir() { 0 } else { m.len() }, t)
            }
            Err(_) => (false, 0, 0),
        };
        v.push(Entry { name, dir: isdir, size, mtime, at: None });
    }
    sort(&mut v);
    Ok(v)
}

pub fn sort(v: &mut [Entry]) {
    v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| natural(&a.name, &b.name)));
}

/// Name order as people expect it: case-insensitive, runs of digits by their value (file2 < file10).
pub fn natural(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let num = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        s.push(c);
                        it.next();
                    }
                    s
                };
                let (p, q) = (num(&mut x), num(&mut y));
                let (p0, q0) = (p.trim_start_matches('0'), q.trim_start_matches('0'));
                let o = p0.len().cmp(&q0.len()).then_with(|| p0.cmp(q0));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(c), Some(d)) => {
                let o = c.to_lowercase().cmp(d.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                x.next();
                y.next();
            }
        }
    }
}

/// One of the app's filters: a name and patterns (globs as given, MIME types turned into globs).
#[derive(Clone, Debug, PartialEq)]
pub struct Filter {
    pub name: String,
    /// The app's own list (0 glob, 1 MIME type), sent back as `current_filter`.
    pub raw: Vec<(u32, String)>,
    /// Lower-case globs; `*` alone matches everything.
    pub globs: Vec<String>,
}

impl Filter {
    pub fn new(name: String, raw: Vec<(u32, String)>) -> Filter {
        let mut globs = Vec::new();
        for (kind, p) in &raw {
            match kind {
                0 => globs.push(p.to_lowercase()),
                1 => globs.extend(mime_globs(p)),
                _ => {}
            }
        }
        Filter { name, raw, globs }
    }

    pub fn matches(&self, name: &str) -> bool {
        let n = name.to_lowercase();
        self.globs.iter().any(|g| glob(g, &n))
    }

    /// The extension a saved file of this filter gets: its first `*.ext` glob (`.png`).
    pub fn ext(&self) -> Option<String> {
        self.globs.iter().find_map(|g| g.strip_prefix("*.").filter(|e| !e.is_empty() && !e.contains(['*', '?', '['])).map(|e| format!(".{e}")))
    }
}

/// A shell glob (`*`, `?`, `[abc]`, `[a-z]`, `[!x]`) against `s`, both lower case.
pub fn glob(p: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (p.chars().collect(), s.chars().collect());
    // Iterative matching with one star to fall back to.
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < s.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
            continue;
        }
        if i < p.len() {
            if p[i] == '[' {
                if let Some((ok, len)) = class(&p[i..], s[j]) {
                    if ok {
                        i += len;
                        j += 1;
                        continue;
                    }
                } else if s[j] == '[' {
                    i += 1;
                    j += 1;
                    continue;
                }
            } else if p[i] == '?' || p[i] == s[j] {
                i += 1;
                j += 1;
                continue;
            }
        }
        match star {
            Some((si, sj)) => {
                i = si + 1;
                j = sj + 1;
                star = Some((si, sj + 1));
            }
            None => return false,
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// A `[…]` class at the start of `p`: whether `c` is in it, and the class's length.
fn class(p: &[char], c: char) -> Option<(bool, usize)> {
    let end = p.iter().skip(2).position(|&x| x == ']')? + 2;
    let body = &p[1..end];
    let (neg, body) = match body.first() {
        Some('!' | '^') => (true, &body[1..]),
        _ => (false, body),
    };
    let mut hit = false;
    let mut k = 0;
    while k < body.len() {
        if k + 2 < body.len() && body[k + 1] == '-' {
            hit |= body[k] <= c && c <= body[k + 2];
            k += 3;
        } else {
            hit |= body[k] == c;
            k += 1;
        }
    }
    Some((hit != neg, end + 1))
}

/// shared-mime-info's globs: MIME type → lower-case globs (globs2 of the system and the user).
fn mime_table() -> &'static HashMap<String, Vec<String>> {
    static T: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();
    T.get_or_init(|| {
        let mut dirs = vec![PathBuf::from("/usr/share/mime/globs2")];
        if let Some(h) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(h).join(".local/share/mime/globs2"));
        }
        let mut t = HashMap::new();
        for d in dirs {
            if let Ok(text) = std::fs::read_to_string(d) {
                parse_globs2(&text, &mut t);
            }
        }
        t
    })
}

pub fn parse_globs2(text: &str, t: &mut HashMap<String, Vec<String>>) {
    for l in text.lines().filter(|l| !l.starts_with('#')) {
        let mut f = l.split(':');
        let (Some(_w), Some(mime), Some(g)) = (f.next(), f.next(), f.next()) else { continue };
        let v: &mut Vec<String> = t.entry(mime.to_string()).or_default();
        let g = g.to_lowercase();
        if !v.contains(&g) {
            v.push(g);
        }
    }
}

/// Globs for a MIME type (`image/*` takes every image type); an unknown type matches nothing,
/// `*/*` or `application/octet-stream` everything.
pub fn mime_globs(mime: &str) -> Vec<String> {
    mime_globs_in(mime_table(), mime)
}

pub fn mime_globs_in(t: &HashMap<String, Vec<String>>, mime: &str) -> Vec<String> {
    let mime = mime.to_lowercase();
    if mime == "*/*" || mime == "*" || mime == "application/octet-stream" {
        return vec!["*".into()];
    }
    let mut out: Vec<String> = match mime.strip_suffix("/*") {
        Some(top) => {
            let mut keys: Vec<&String> = t.keys().filter(|k| k.split('/').next() == Some(top)).collect();
            keys.sort();
            keys.into_iter().flat_map(|k| t[k].iter().cloned()).collect()
        }
        None => t.get(&mime).cloned().unwrap_or_default(),
    };
    out.dedup();
    out
}

/// `name` split before its extension (`photo.tar.gz` → `photo.tar` + `.gz`; `.bashrc` has none).
pub fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// The save name after the type changed to `f`: its extension replaces the old one.
pub fn swap_ext(name: &str, f: &Filter) -> String {
    match f.ext() {
        Some(e) => format!("{}{e}", split_ext(name).0),
        None => name.to_string(),
    }
}

/// A `file://` URI for `p`, percent-encoded as RFC 8089 wants it.
pub fn uri(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// A byte string from the portal (`ay`, NUL-terminated) as a path.
pub fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let b = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    (!b.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(b)))
}

/// A size as people read it (B, KiB, MiB …).
pub fn size_text(n: u64) -> String {
    const U: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < U.len() {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", U[u])
}

/// A short time: "today 12:22", "Dec 15 21:53" this year, else "Aug 03 2025".
pub fn time_text(t: i64, now: i64) -> String {
    let (Some(d), Some(n)) = (local(t), local(now)) else { return String::new() };
    const MON: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mon = MON[d.tm_mon.clamp(0, 11) as usize];
    if (d.tm_year, d.tm_yday) == (n.tm_year, n.tm_yday) {
        format!("today {:02}:{:02}", d.tm_hour, d.tm_min)
    } else if d.tm_year == n.tm_year {
        format!("{mon} {:02} {:02}:{:02}", d.tm_mday, d.tm_hour, d.tm_min)
    } else {
        format!("{mon} {:02} {}", d.tm_mday, d.tm_year + 1900)
    }
}

fn local(ts: i64) -> Option<libc::tm> {
    if ts <= 0 {
        return None;
    }
    // SAFETY: localtime_r with valid pointers; tm is plain data.
    unsafe {
        let t: libc::time_t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&t, &mut tm).is_null()).then_some(tm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_like_a_shell() {
        assert!(glob("*.png", "cut.png"));
        assert!(!glob("*.png", "cut.png.txt"));
        assert!(glob("*", ".env"));
        assert!(glob("img_??.jp[e]g", "img_01.jpeg"));
        assert!(glob("*.[ch]", "main.c") && glob("*.[ch]", "x.h") && !glob("*.[ch]", "x.o"));
        assert!(glob("*.[!o]", "x.c") && !glob("*.[!o]", "x.o"));
        assert!(glob("[a-c]*", "beta") && !glob("[a-c]*", "delta"));
        assert!(glob("a*b*c", "axxbyyc") && !glob("a*b*c", "axxbyy"));
        assert!(glob("[", "[") && !glob("x", ""));
    }

    #[test]
    fn mime_filters_become_globs() {
        let mut t = HashMap::new();
        parse_globs2("# comment\n50:image/png:*.png\n50:image/jpeg:*.jpg\n50:image/jpeg:*.jpeg\n50:text/plain:*.txt\n50:image/png:*.PNG\n", &mut t);
        assert_eq!(mime_globs_in(&t, "image/png"), vec!["*.png"]);
        assert_eq!(mime_globs_in(&t, "image/*"), vec!["*.jpg", "*.jpeg", "*.png"]);
        assert_eq!(mime_globs_in(&t, "application/octet-stream"), vec!["*"]);
        assert!(mime_globs_in(&t, "audio/x-none").is_empty());
        let f = Filter { name: "Images".into(), raw: vec![(1, "image/*".into())], globs: mime_globs_in(&t, "image/*") };
        assert!(f.matches("Photo.JPG") && !f.matches("notes.txt"));
    }

    #[test]
    fn save_names_swap_their_extension() {
        assert_eq!(split_ext("photo.tar.gz"), ("photo.tar", ".gz"));
        assert_eq!(split_ext(".bashrc"), (".bashrc", ""));
        assert_eq!(split_ext("Untitled"), ("Untitled", ""));
        let jpg = Filter::new("JPEG".into(), vec![(0, "*.jpg".into()), (0, "*.jpeg".into())]);
        assert_eq!(swap_ext("wan-frame.png", &jpg), "wan-frame.jpg");
        assert_eq!(swap_ext("Untitled", &jpg), "Untitled.jpg");
        let all = Filter::new("All".into(), vec![(0, "*".into())]);
        assert_eq!(swap_ext("a.png", &all), "a.png");
    }

    #[test]
    fn uris_are_percent_encoded() {
        assert_eq!(uri(Path::new("/home/user/a b/ü#1.png")), "file:///home/user/a%20b/%C3%BC%231.png");
        assert_eq!(path_of(b"/tmp/x\0"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(path_of(b"\0"), None);
    }

    #[test]
    fn names_sort_folders_first_and_numbers_by_value() {
        let e = |n: &str, d: bool| Entry { name: n.into(), dir: d, size: 0, mtime: 0, at: None };
        let mut v = vec![e("file10", false), e("b", true), e("File2", false), e("A", true), e(".env", false)];
        sort(&mut v);
        let names: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["A", "b", ".env", "File2", "file10"]);
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(size_text(812), "812 B");
        assert_eq!(size_text(1_258_291), "1.2 MiB");
    }
}
