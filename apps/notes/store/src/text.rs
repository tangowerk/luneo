//! What a note's text says about itself: title, first lines, #tags, and whether a search finds it.

use std::time::SystemTime;

/// The first line that says something, without Markdown's marks before it.
pub fn title(text: &str) -> &str {
    text.lines().map(bare).find(|l| !l.is_empty()).unwrap_or("")
}

/// The first line after the title.
pub fn preview(text: &str) -> String {
    text.lines().map(bare).filter(|l| !l.is_empty()).nth(1).unwrap_or("").chars().take(200).collect()
}

/// A line without the marks of a heading, a list or a box.
fn bare(l: &str) -> &str {
    let l = l.trim();
    let h = l.trim_start_matches('#');
    if h.len() < l.len() && (h.is_empty() || h.starts_with(' ')) {
        return h.trim();
    }
    let l = ["- ", "* ", "+ "].iter().find_map(|m| l.strip_prefix(m)).unwrap_or(l);
    ["[ ] ", "[x] ", "[X] "].iter().find_map(|m| l.strip_prefix(m)).unwrap_or(l).trim()
}

/// Byte ranges of the #tags in a line. One begins a word and has a letter; `#` alone or before a number is none.
pub fn tag_ranges(line: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut before = ' ';
    let mut it = line.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c == '#' && (before.is_whitespace() || "([{,;".contains(before)) {
            let rest = &line[i + 1..];
            let n = rest.find(|c: char| !(c.is_alphanumeric() || "-_/".contains(c))).unwrap_or(rest.len());
            if rest[..n].chars().any(char::is_alphabetic) {
                out.push((i, i + 1 + n));
            }
        }
        before = c;
    }
    out
}

/// Lines with whether each is part of a code block, whose text means nothing to luneo.
pub fn lines(text: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut code = false;
    text.lines().map(move |l| {
        let fence = l.trim_start().starts_with("```");
        let r = (l, code || fence);
        code ^= fence;
        r
    })
}

/// The #tags of a text in lower case, without the mark, each once.
pub fn tags(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (l, code) in lines(text) {
        if code {
            continue;
        }
        for (a, b) in tag_ranges(l) {
            let t = l[a + 1..b].to_lowercase();
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

/// How well a note answers a search: every word must be in it; the title counts most. None: it doesn't.
pub fn score(query: &str, n: &crate::Note) -> Option<u32> {
    let (title, text, path) = (n.title.to_lowercase(), n.text.to_lowercase(), n.path.to_lowercase());
    let mut s = 0;
    for w in query.to_lowercase().split_whitespace() {
        s += match w.strip_prefix('#').filter(|t| !t.is_empty()) {
            Some(t) if n.tags.iter().any(|x| x == t) => 6,
            Some(t) if n.tags.iter().any(|x| x.starts_with(t)) => 4,
            Some(_) => return None,
            None if title.starts_with(w) => 8,
            None if title.contains(w) => 6,
            None if path.contains(w) => 3,
            None if text.contains(w) => 1,
            None => return None,
        };
    }
    Some(s)
}

/// A day in local time, `2026-12-31`.
pub fn day(t: SystemTime) -> String {
    let s = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs() as libc::time_t;
    // SAFETY: an all-zero tm is valid, localtime_r only writes into it.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&s, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
}
