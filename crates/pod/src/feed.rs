//! Reading what podcasts publish: RSS feeds, OPML lists, chapters, transcripts, show notes.
//! Everything here comes from strangers: nothing is trusted, broken input gives less, never an error loop.

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use serde_json::{Value, json};

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Feed {
    pub title: String,
    pub author: String,
    pub about: String,
    pub image: String,
    pub link: String,
    pub episodes: Vec<Episode>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Episode {
    pub guid: String,
    pub title: String,
    pub url: String,
    /// Unix seconds (0: unknown).
    pub ts: i64,
    pub secs: i64,
    /// Show notes as published (HTML or text).
    pub notes: String,
    pub chapters: Vec<Chapter>,
    pub chapters_url: String,
    pub transcript_url: String,
    pub transcript_type: String,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Chapter {
    pub at: f64,
    pub title: String,
}

/// Only addresses on the web: a feed must not make mpv or us open files or other protocols.
pub fn web(url: &str) -> bool {
    let u = url.trim();
    (u.starts_with("https://") || u.starts_with("http://")) && u.len() < 4096 && !u.contains(char::is_control)
}

/// A feed as text: UTF-8, or Latin-1 / Windows-1252 when it says so.
fn decode(bytes: &[u8]) -> String {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).to_lowercase();
    if std::str::from_utf8(bytes).is_err() && (head.contains("iso-8859-1") || head.contains("windows-1252")) {
        return bytes.iter().map(|b| *b as char).collect();
    }
    String::from_utf8_lossy(bytes).trim_start_matches('\u{feff}').to_string()
}

fn attr(e: &BytesStart, name: &str) -> String {
    e.attributes()
        .with_checks(false)
        .flatten()
        .find(|a| a.key.as_ref().eq_ignore_ascii_case(name.as_bytes()))
        .map(|a| unescape(&String::from_utf8_lossy(&a.value)).trim().to_string())
        .unwrap_or_default()
}

/// Walks an XML document: `open` for every start tag, `close` with a tag's whole text.
fn walk(xml: &str, mut open: impl FnMut(&str, &BytesStart), mut close: impl FnMut(&str, String)) -> Result<(), String> {
    let mut r = Reader::from_str(xml);
    let c = r.config_mut();
    c.check_end_names = false;
    c.allow_unmatched_ends = true;
    let mut text: Vec<String> = Vec::new();
    loop {
        match r.read_event() {
            Ok(Event::Start(e)) => {
                open(&String::from_utf8_lossy(e.name().as_ref()), &e);
                // Deeper than any real feed: broken or hostile.
                if text.len() > 200 {
                    return Err("nested too deeply".into());
                }
                text.push(String::new());
            }
            Ok(Event::Empty(e)) => {
                let n = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                open(&n, &e);
                close(&n, String::new());
            }
            Ok(Event::Text(t)) => {
                if let Some(s) = text.last_mut() {
                    s.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Ok(Event::CData(t)) => {
                if let Some(s) = text.last_mut() {
                    s.push_str(&String::from_utf8_lossy(&t));
                }
            }
            Ok(Event::GeneralRef(t)) => {
                if let Some(s) = text.last_mut() {
                    let n = String::from_utf8_lossy(&t);
                    match entity(&n) {
                        Some(c) => s.push_str(&c),
                        None => s.push_str(&format!("&{n};")),
                    }
                }
            }
            Ok(Event::End(e)) => {
                if let Some(s) = text.pop() {
                    close(&String::from_utf8_lossy(e.name().as_ref()), s);
                }
            }
            Ok(Event::Eof) => return Ok(()),
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

pub fn parse(bytes: &[u8]) -> Result<Feed, String> {
    let xml = decode(bytes);
    // Both closures write to it.
    let s = std::cell::RefCell::new((Feed::default(), None::<Episode>, false, false));
    let r = walk(
        &xml,
        |name, e| {
            let mut g = s.borrow_mut();
            let (feed, ep, rss, in_image) = &mut *g;
            match (name, ep) {
                ("rss" | "channel" | "rdf:RDF", _) => *rss = true,
                ("item", ep @ None) => *ep = Some(Episode::default()),
                ("image", None) => *in_image = true,
                ("itunes:image", None) => feed.image = attr(e, "href"),
                ("enclosure", Some(ep)) => {
                    let (url, kind) = (attr(e, "url"), attr(e, "type"));
                    // The first sound; a picture beside it doesn't count.
                    if web(&url) && ep.url.is_empty() && !kind.starts_with("image/") && !kind.starts_with("text/") {
                        ep.url = url;
                    }
                }
                ("podcast:chapters", Some(ep)) => ep.chapters_url = attr(e, "url"),
                ("podcast:transcript", Some(ep)) => {
                    let (url, kind) = (attr(e, "url"), attr(e, "type"));
                    let rank = |k: &str| match k {
                        "text/vtt" => 4,
                        "application/x-subrip" | "application/srt" => 3,
                        "application/json" => 2,
                        "text/html" | "text/plain" => 1,
                        _ => 0,
                    };
                    if web(&url) && rank(&kind) > rank(&ep.transcript_type) {
                        (ep.transcript_url, ep.transcript_type) = (url, kind);
                    }
                }
                ("psc:chapter", Some(ep)) => {
                    if let Some(at) = clock(&attr(e, "start")) {
                        ep.chapters.push(Chapter { at, title: attr(e, "title") });
                    }
                }
                _ => {}
            }
        },
        |name, text| {
            let mut g = s.borrow_mut();
            let (feed, ep, _, in_image) = &mut *g;
            let t = text.trim();
            if name == "item" {
                if let Some(mut e) = ep.take()
                    && !e.url.is_empty()
                {
                    if e.guid.is_empty() {
                        e.guid = e.url.clone();
                    }
                    if e.title.is_empty() {
                        e.title = "Untitled".into();
                    }
                    feed.episodes.push(e);
                }
                return;
            }
            if t.is_empty() {
                if name == "image" {
                    *in_image = false;
                }
                return;
            }
            match (name, ep) {
                ("title", Some(e)) => e.title = line(t),
                ("guid", Some(e)) => e.guid = t.into(),
                ("pubDate" | "dc:date", Some(e)) => e.ts = date(t).unwrap_or(0),
                ("itunes:duration", Some(e)) => e.secs = clock(t).unwrap_or(0.0) as i64,
                // The longest of the fields that carry notes.
                ("description" | "content:encoded" | "itunes:summary", Some(e)) if t.len() > e.notes.len() => e.notes = t.into(),
                ("image", None) => *in_image = false,
                ("url", None) if *in_image && feed.image.is_empty() => feed.image = t.into(),
                (_, None) if *in_image => {}
                ("title", None) => feed.title = line(t),
                ("link", None) if web(t) => feed.link = t.into(),
                ("itunes:author", None) => feed.author = line(t),
                ("description" | "itunes:summary", None) if feed.about.is_empty() => feed.about = notes(t).0,
                _ => {}
            }
        },
    );
    let (mut feed, _, rss, _) = s.into_inner();
    if let Err(e) = r
        && feed.episodes.is_empty()
    {
        return Err(format!("not a feed: {e}"));
    }
    if !rss || (feed.title.is_empty() && feed.episodes.is_empty()) {
        return Err("this address isn't a podcast feed".into());
    }
    if !web(&feed.image) {
        feed.image.clear();
    }
    Ok(feed)
}

/// The feed a web page names (`<link rel="alternate" type="application/rss+xml" href="…">`).
pub fn named_in(html: &str, base: &str) -> Option<String> {
    for t in html.split("<link").skip(1) {
        let t = t.split('>').next().unwrap_or("");
        if !t.contains("application/rss+xml") {
            continue;
        }
        let v = t.split("href=").nth(1)?.trim_start();
        let q = v.chars().next()?;
        let u = unescape(if q == '"' || q == '\'' { v[1..].split(q).next()? } else { v.split_whitespace().next()? });
        let host = base.splitn(4, '/').take(3).collect::<Vec<_>>().join("/");
        let u = if u.starts_with("//") { format!("https:{u}") } else if u.starts_with('/') { host + &u } else { u };
        return web(&u).then_some(u);
    }
    None
}

/// The feeds of an OPML list: address and name.
pub fn opml(bytes: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut v: Vec<(String, String)> = Vec::new();
    let mut is = false;
    walk(
        &decode(bytes),
        |name, e| {
            is |= name.eq_ignore_ascii_case("opml");
            if name.eq_ignore_ascii_case("outline") {
                let url = attr(e, "xmlUrl");
                if web(&url) && !v.iter().any(|x| x.0 == url) {
                    let t = attr(e, "text");
                    v.push((url, if t.is_empty() { attr(e, "title") } else { t }));
                }
            }
        },
        |_, _| {},
    )?;
    if is { Ok(v) } else { Err("not an OPML file".into()) }
}

pub fn to_opml(feeds: &[(String, String)]) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    let mut o = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n<head><title>Podcasts</title></head>\n<body>\n");
    for (url, title) in feeds {
        o.push_str(&format!("<outline type=\"rss\" text=\"{}\" xmlUrl=\"{}\"/>\n", esc(title), esc(url)));
    }
    o + "</body>\n</opml>\n"
}

/// One line without tags and entities.
fn line(s: &str) -> String {
    let s = if s.contains('<') || s.contains('&') { notes(s).0 } else { s.to_string() };
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn entity(n: &str) -> Option<String> {
    if let Some(d) = n.strip_prefix('#') {
        let c = match d.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => d.parse().ok()?,
        };
        return char::from_u32(c).filter(|c| !c.is_control() || *c == '\n').map(String::from);
    }
    Some(
        match n {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            "rsquo" => "’",
            "lsquo" => "‘",
            "nbsp" => " ",
            "ndash" => "–",
            "mdash" => "—",
            "hellip" => "…",
            "ldquo" => "“",
            "rdquo" => "”",
            "bdquo" => "„",
            "laquo" => "«",
            "raquo" => "»",
            "bull" => "•",
            "middot" => "·",
            "shy" | "zwnj" => "",
            "euro" => "€",
            "copy" => "©",
            "auml" => "ä",
            "ouml" => "ö",
            "uuml" => "ü",
            "Auml" => "Ä",
            "Ouml" => "Ö",
            "Uuml" => "Ü",
            "szlig" => "ß",
            "eacute" => "é",
            "egrave" => "è",
            "agrave" => "à",
            "ccedil" => "ç",
            _ => return None,
        }
        .into(),
    )
}

pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.char_indices().take(12).find(|(_, c)| *c == ';').map(|(k, _)| k);
        match end.and_then(|k| Some((k, entity(&rest[1..k])?))) {
            Some((k, c)) => {
                out.push_str(&c);
                rest = &rest[k + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

/// Show notes as text, and where its links are (byte range, address).
pub fn notes(html: &str) -> (String, Vec<(usize, usize, String)>) {
    let is_html = html.contains("</") || html.contains("<br") || html.contains("<p>") || html.contains("/>");
    let mut out = String::new();
    let mut links: Vec<(usize, usize, String)> = Vec::new();
    // Trailing blanks and more than one empty line are dropped as it is written.
    fn newline(out: &mut String, n: usize) {
        out.truncate(out.trim_end_matches(' ').len());
        if out.is_empty() {
            return;
        }
        let have = out.len() - out.trim_end_matches('\n').len();
        for _ in have..n {
            out.push('\n');
        }
    }
    fn words(out: &mut String, s: &str, keep_lines: bool) {
        for c in unescape(s).chars() {
            if keep_lines && c == '\n' {
                let have = out.len() - out.trim_end_matches('\n').len();
                newline(out, (have + 1).min(2));
            } else if c.is_whitespace() || c == '\u{a0}' {
                if !out.is_empty() && !out.ends_with([' ', '\n']) {
                    out.push(' ');
                }
            } else if !c.is_control() && c != '\u{200b}' {
                out.push(c);
            }
        }
    }
    if !is_html {
        words(&mut out, html, true);
    } else {
        let mut rest = html;
        let mut href: Option<(usize, String)> = None;
        let mut hidden = false;
        while !rest.is_empty() {
            let Some(i) = rest.find('<') else {
                words(&mut out, rest, false);
                break;
            };
            if !hidden {
                words(&mut out, &rest[..i], false);
            }
            let after = &rest[i + 1..];
            // A lone "<" in text isn't a tag.
            if !after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!') {
                out.push('<');
                rest = after;
                continue;
            }
            if let Some(c) = after.strip_prefix("!--") {
                rest = c.split_once("-->").map_or("", |x| x.1);
                continue;
            }
            let (tag, r) = after.split_once('>').unwrap_or((after, ""));
            rest = r;
            let name: String = tag.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '/').collect::<String>().to_lowercase();
            match name.trim_end_matches('/') {
                "br" => {
                    let have = out.len() - out.trim_end_matches('\n').len();
                    newline(&mut out, (have + 1).min(2));
                }
                "p" | "/p" | "h1" | "h2" | "h3" | "h4" | "/h1" | "/h2" | "/h3" | "/h4" | "/ul" | "/ol" => newline(&mut out, 2),
                "div" | "/div" | "/li" | "tr" | "ul" | "ol" => newline(&mut out, 1),
                "li" => {
                    newline(&mut out, 1);
                    out.push_str("• ");
                }
                "script" | "style" => hidden = true,
                "/script" | "/style" => hidden = false,
                "a" => {
                    let low = tag.to_ascii_lowercase();
                    let url = low.find("href=").map(|k| tag[k + 5..].trim_start()).map(|v| match v.chars().next() {
                        Some(q @ ('"' | '\'')) => v[1..].split(q).next().unwrap_or(""),
                        _ => v.split_whitespace().next().unwrap_or(""),
                    });
                    href = url.map(unescape).filter(|u| web(u)).map(|u| (out.len(), u));
                }
                "/a" => {
                    if let Some((a, u)) = href.take()
                        && out.len() > a
                    {
                        links.push((a, out.len(), u));
                    }
                }
                _ => {}
            }
        }
    }
    out.truncate(out.trim_end().len());
    links.retain(|l| l.1 <= out.len());
    // Addresses written out in the text.
    let mut from = 0;
    while let Some(i) = out[from..].find("http").map(|i| i + from) {
        let len = out[i..].find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | ')' | ']')).unwrap_or(out.len() - i);
        let u = out[i..i + len].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if web(u) && u.len() > 10 && !links.iter().any(|l| i < l.1 && l.0 < i + u.len()) {
            links.push((i, i + u.len(), u.to_string()));
        }
        from = i + len.max(4);
    }
    links.sort_by_key(|l| l.0);
    (out, links)
}

/// "1:02:03", "62:03", "3723" or "00:01:02.500" in seconds.
pub fn clock(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', ".");
    let mut v = 0.0;
    let mut n = 0;
    for p in s.split(':') {
        let x: f64 = p.trim().parse().ok().filter(|x: &f64| x.is_finite() && *x >= 0.0)?;
        v = v * 60.0 + x;
        n += 1;
    }
    (n <= 3 && v < 1e7).then_some(v)
}

/// RFC 2822 ("Tue, 10 Jun 2025 04:00:00 +0200") or ISO 8601 dates in Unix seconds.
pub fn date(s: &str) -> Option<i64> {
    let s = s.trim();
    let num = |x: &str| x.parse::<i64>().ok();
    let days = |y: i64, m: i64, d: i64| {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    };
    let time = |t: &str| {
        let mut p = t.split(':');
        let h = num(p.next()?)?;
        let m = num(p.next().unwrap_or("0"))?;
        let s = p.next().and_then(|x| num(x.split('.').next()?)).unwrap_or(0);
        Some(h * 3600 + m * 60 + s)
    };
    let zone = |z: &str| -> i64 {
        let (sign, d) = match z.as_bytes().first() {
            Some(b'+') => (1, &z[1..]),
            Some(b'-') => (-1, &z[1..]),
            _ => {
                return match z {
                    "EST" | "CDT" => -5 * 3600,
                    "EDT" => -4 * 3600,
                    "CST" | "MDT" => -6 * 3600,
                    "MST" | "PDT" => -7 * 3600,
                    "PST" => -8 * 3600,
                    "CET" => 3600,
                    "CEST" => 7200,
                    _ => 0,
                };
            }
        };
        let d: String = d.chars().filter(char::is_ascii_digit).collect();
        if d.len() < 4 { 0 } else { sign * (num(&d[..2]).unwrap_or(0) * 3600 + num(&d[2..4]).unwrap_or(0) * 60) }
    };
    if s.len() >= 10 && s.is_ascii() && s.as_bytes()[4] == b'-' {
        let (y, m, d) = (num(&s[..4])?, num(&s[5..7])?, num(&s[8..10])?);
        let rest = s[10..].trim_start_matches(['T', ' ']);
        let cut = rest.find(['Z', '+', '-']).unwrap_or(rest.len());
        let t = if rest.is_empty() { 0 } else { time(rest[..cut].trim())? };
        return (1..=12).contains(&m).then(|| days(y, m, d) * 86400 + t - zone(&rest[cut..]));
    }
    let s = s.split_once(',').map_or(s, |x| x.1);
    let p: Vec<&str> = s.split_whitespace().collect();
    let d = num(p.first()?)?;
    let mon = p.get(1)?.get(..3)?.to_lowercase();
    let m = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|x| *x == mon)? as i64 + 1;
    let y = num(p.get(2)?)?;
    let y = if y < 100 { y + 2000 } else { y };
    Some(days(y, m, d) * 86400 + p.get(3).and_then(|t| time(t)).unwrap_or(0) - p.get(4).map_or(0, |z| zone(z)))
}

/// Podcasting 2.0 chapters (JSON).
pub fn chapters(bytes: &[u8]) -> Vec<Chapter> {
    let v: Value = serde_json::from_slice(bytes).unwrap_or_default();
    let mut c: Vec<Chapter> = v["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["toc"] != false)
        .filter_map(|c| Some(Chapter { at: c["startTime"].as_f64()?, title: line(c["title"].as_str().unwrap_or("")) }))
        .collect();
    c.sort_by(|a, b| a.at.total_cmp(&b.at));
    c
}

/// Chapters written into the show notes: lines that start with a time, rising.
pub fn chapters_in(notes: &str) -> Vec<Chapter> {
    let mut v: Vec<Chapter> = Vec::new();
    for l in notes.lines() {
        let l = l.trim_start_matches(['•', '-', '*', ' ', '(', '[']);
        let n = l.find(|c: char| !c.is_ascii_digit() && c != ':').unwrap_or(l.len());
        if !l[..n].contains(':') {
            continue;
        }
        let Some(at) = clock(&l[..n]) else { continue };
        let title = l[n..].trim_start_matches([')', ']', ' ', '-', '–', '—', ':', '|', '.']).trim();
        if !title.is_empty() && v.last().is_none_or(|c| c.at < at) {
            v.push(Chapter { at, title: title.chars().take(160).collect() });
        }
    }
    if v.len() >= 3 && v[0].at < 600.0 { v } else { Vec::new() }
}

/// A transcript as paragraphs with their time (none: -1).
pub fn transcript(bytes: &[u8], kind: &str) -> Vec<(f64, String)> {
    let s = decode(bytes);
    let mut lines: Vec<(f64, String)> = Vec::new();
    match kind {
        "application/json" => {
            let v: Value = serde_json::from_str(&s).unwrap_or_default();
            for x in v["segments"].as_array().into_iter().flatten() {
                let t = x["body"].as_str().or(x["text"].as_str()).unwrap_or("").trim();
                lines.push((x["startTime"].as_f64().or(x["start"].as_f64()).unwrap_or(-1.0), t.into()));
            }
        }
        "text/html" | "text/plain" => {
            return notes(&s).0.split("\n\n").map(|p| (-1.0, p.trim().to_string())).filter(|p| !p.1.is_empty()).collect();
        }
        // WebVTT and SubRip: a line with "-->", then text until an empty line.
        _ => {
            let mut at = None;
            for l in s.lines().map(str::trim) {
                if let Some((a, _)) = l.split_once("-->") {
                    at = clock(a);
                } else if l.is_empty() {
                    at = None;
                } else if let Some(t) = at {
                    let l = notes(&format!("{l}<br/>")).0;
                    match lines.last_mut() {
                        Some(x) if x.0 == t => {
                            x.1.push(' ');
                            x.1.push_str(&l);
                        }
                        _ => lines.push((t, l)),
                    }
                }
            }
        }
    }
    // Captions are short: joined to paragraphs that end with a sentence.
    let mut out: Vec<(f64, String)> = Vec::new();
    for (t, l) in lines.into_iter().filter(|l| !l.1.is_empty()) {
        match out.last_mut() {
            Some(p) if p.1.len() < 280 || (p.1.len() < 900 && !p.1.ends_with(['.', '?', '!', '…', '”', '"'])) => {
                p.1.push(' ');
                p.1.push_str(&l);
            }
            _ => out.push((t, l)),
        }
    }
    out
}

pub fn chapters_json(c: &[Chapter]) -> Value {
    json!(c.iter().map(|c| json!([c.at, c.title])).collect::<Vec<_>>())
}

pub fn chapters_from(v: &Value) -> Vec<Chapter> {
    let one = |c: &Value| Some(Chapter { at: c[0].as_f64()?, title: c[1].as_str()?.into() });
    v.as_array().into_iter().flatten().filter_map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSS: &str = r#"<?xml version="1.0"?><rss xmlns:itunes="x" version="2.0"><channel>
      <title>Orbit &amp; Co</title><description><![CDATA[About <b>space</b>]]></description><itunes:author>Ann</itunes:author>
      <image><url>https://x.example/old.png</url><title>no</title></image><itunes:image href="https://x.example/c.jpg?a=1&amp;b=2"/>
      <item><title><![CDATA[One & only]]></title><guid>g1</guid><pubDate>Tue, 10 Jun 2025 04:00:00 +0200</pubDate>
        <enclosure url="https://x.example/1.mp3" type="audio/mpeg" length="1"/><itunes:duration>1:02:03</itunes:duration>
        <description>short</description><content:encoded><![CDATA[<p>Hello <a href="https://a.example/">there</a></p><ul><li>x</li></ul>]]></content:encoded>
        <podcast:chapters url="https://x.example/1.json" type="application/json+chapters"/>
        <podcast:transcript url="https://x.example/1.html" type="text/html"/><podcast:transcript url="https://x.example/1.vtt" type="text/vtt"/>
        <psc:chapters><psc:chapter start="00:00:00" title="Start"/><psc:chapter start="00:10:00.5" title="Middle"/></psc:chapters></item>
      <item><title>No sound</title></item>
      <item><title>Local</title><enclosure url="file:///etc/passwd" type="audio/mpeg"/></item>
      </channel></rss>"#;

    #[test]
    fn a_feed() {
        let f = parse(RSS.as_bytes()).unwrap();
        assert_eq!((f.title.as_str(), f.author.as_str(), f.about.as_str()), ("Orbit & Co", "Ann", "About space"));
        assert_eq!(f.image, "https://x.example/c.jpg?a=1&b=2");
        assert_eq!(f.episodes.len(), 1);
        let e = &f.episodes[0];
        assert_eq!((e.title.as_str(), e.secs, e.ts), ("One & only", 3723, 1_749_520_800));
        assert_eq!(e.transcript_type, "text/vtt");
        assert_eq!(e.chapters.len(), 2);
        let (t, l) = notes(&e.notes);
        assert_eq!(t, "Hello there\n\n• x");
        assert_eq!(l, [(6, 11, "https://a.example/".to_string())]);
        assert!(parse(b"<html><body>no</body></html>").is_err());
        assert!(parse(b"").is_err());
        assert!(parse(&b"<a>".repeat(5000)).is_err());
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(date("Thu, 01 Jan 1970 00:00:10 GMT"), Some(10));
        assert_eq!(date("2025-06-10T04:00:00+02:00"), Some(1_749_520_800));
        assert_eq!(date("29 Feb 2024 12:00 EST"), Some(1_709_226_000));
        assert_eq!(date("soon"), None);
        assert_eq!(clock("62:03"), Some(3723.0));
        assert_eq!(clock("00:01:02,500"), Some(62.5));
        assert_eq!(clock("x"), None);
    }

    #[test]
    fn text_of_notes() {
        assert_eq!(notes("a\nb\n\n\nc see https://x.example/y.").0, "a\nb\n\nc see https://x.example/y.");
        assert_eq!(notes("see https://x.example/y.").1, [(4, 23, "https://x.example/y".to_string())]);
        assert_eq!(notes("<p>1 < 2 &amp; &uuml;</p><script>x</script><p>b</p>").0, "1 < 2 & ü\n\nb");
        assert_eq!(notes("<a href='javascript:x'>y</a>").1, []);
        let c = chapters_in("Intro\n00:00 Hello\n(05:10) Two – more\n1:00:00 Three\nBye");
        assert_eq!(c.iter().map(|c| c.at).collect::<Vec<_>>(), [0.0, 310.0, 3600.0]);
        assert_eq!(c[1].title, "Two – more");
        assert!(chapters_in("at 12:30 we meet\n12:30 lunch").is_empty());
    }

    #[test]
    fn lists_and_transcripts() {
        let l = vec![("https://x.example/f?a&b".to_string(), "A \"b\" <c>".to_string())];
        assert_eq!(opml(to_opml(&l).as_bytes()).unwrap(), l);
        assert!(opml(b"<rss/>").is_err());
        let page = r#"<head><link rel="icon" href="/i"><link rel="alternate" type="application/rss+xml" href="/f?a=1&amp;b"></head>"#;
        assert_eq!(named_in(page, "https://x.example/show/1").as_deref(), Some("https://x.example/f?a=1&b"));
        let t = transcript(b"WEBVTT\n\n00:01.000 --> 00:02.000\nHello\nyou.\n\n2\n00:00:05,000 --> 00:06\n<v Ann>Yes", "text/vtt");
        assert_eq!(t, [(1.0, "Hello you. Yes".to_string())]);
        assert_eq!(chapters(br#"{"chapters":[{"startTime":5,"title":"b"},{"startTime":0,"title":"a"},{"startTime":9,"toc":false}]}"#).len(), 2);
    }
}
