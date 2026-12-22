//! The page beside the podcasts: new episodes, one podcast, one episode, the search.

use luneo_kit::Cx;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, SpanStyle};

use crate::model::{self, Ep};
use crate::{BACK, Hit, ON, Page, Podcasts, bar, centred, fit, icon, inside, side, ui};

const ROW: f32 = 72.0;
const LABEL: f32 = 44.0;

/// The column a page is written into.
struct Col {
    x: f32,
    w: f32,
    y: f32,
    /// Visible from … to.
    top: f32,
    bottom: f32,
}

impl Col {
    fn sees(&self, h: f32) -> bool {
        self.y + h > self.top && self.y < self.bottom
    }
}

pub fn paint(a: &mut Podcasts, cx: &mut Cx<Podcasts>, c: &mut Canvas, t: &Theme, r: [f32; 4], narrow: bool) {
    let [x, y, w, h] = r;
    let root = matches!(a.page, Page::New | Page::Find);
    let head = if narrow && root { side::FIND_H } else { 0.0 };
    let pad = if narrow { 12.0 } else { 28.0 };
    let most = if matches!(a.page, Page::Episode(_)) { 1000.0 } else { 900.0 };
    let cw = (w - 2.0 * pad).min(most);
    let mut k = Col { x: x + (w - cw) / 2.0, w: cw, y: y + head - a.scroll, top: y + head, bottom: y + h };
    let start = k.y;
    a.rows.clear();
    let n0 = a.hits.len();
    c.clip(x, y + head, w, h - head);
    if !root {
        let g = [k.x, k.y + 14.0];
        bar::glyph(a, c, t, g[0] + 20.0, g[1] + 18.0, "\u{f060}", 16.0, false, Hit::Back);
        k.y += 56.0;
    }
    match a.page.clone() {
        Page::New => start_page(a, cx, c, t, &mut k, narrow),
        Page::Find => find_page(a, cx, c, t, &mut k),
        Page::Feed(id) => feed_page(a, cx, c, t, &mut k, id, narrow),
        Page::Episode(id) => episode_page(a, cx, c, t, &mut k, id),
    }
    c.unclip();
    a.hits.clip_since(n0, [x, y + head, w, h - head]);
    let page_h = h - head;
    a.max = (k.y - start + 24.0 - page_h).max(0.0);
    for r in &mut a.rows {
        r.1 -= start;
        r.2 -= start;
    }
    if narrow && root {
        side::find(a, cx, c, t, x, y, w);
    }
    a.keep_in_view(cx, page_h);
}

fn episodes(n: usize) -> String {
    if n == 1 { "1 episode".into() } else { format!("{n} episodes") }
}

fn label(c: &mut Canvas, t: &Theme, k: &mut Col, s: &str) {
    if k.sees(LABEL) {
        c.text(k.x + 10.0, k.y + 28.0, s, ui(t, t.fs_small, false), t.faint);
    }
    k.y += LABEL;
}

/// Adds a row for the arrow keys; returns whether it is picked.
fn row(a: &mut Podcasts, k: &Col, h: f32, hit: Hit) -> bool {
    a.rows.push((hit, k.y, k.y + h));
    a.sel == Some(a.rows.len() - 1)
}

/// A pill button; returns its width.
fn pill(a: &mut Podcasts, c: &mut Canvas, t: &Theme, x: f32, y: f32, s: &str, on: bool, hit: Hit) -> f32 {
    let f = ui(t, 13.0, false);
    let w = c.measure(s, f) + 28.0;
    let over = a.hover.as_ref() == Some(&hit);
    if on {
        c.rrect(x, y, w, 30.0, 15.0, t.accent);
    } else {
        if over {
            c.rrect(x, y, w, 30.0, 15.0, t.surface_hi);
        }
        c.border(x, y, w, 30.0, 15.0, 1.0, t.line_strong);
    }
    c.text(x + 14.0, y + 15.0, s, f, if on { t.on_accent } else { t.text });
    a.hits.push([x, y, w, 30.0], hit);
    w
}

/// One episode: a click opens its page, the button plays it.
fn episode(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, k: &mut Col, e: &Ep, cover: bool) {
    let hit = Hit::Go(Page::Episode(e.id));
    let picked = row(a, k, ROW, hit.clone());
    let y = k.y;
    k.y += ROW;
    if y + ROW < k.top || y > k.bottom {
        return;
    }
    let r = [k.x, y, k.w, ROW];
    let over = inside(r, a.at.0, a.at.1) && a.at.1 >= k.top && a.at.1 < k.bottom;
    if picked || over {
        c.rrect(r[0], r[1], r[2], r[3], 12.0, if picked { t.surface_hi } else { t.surface_2 });
    }
    a.hits.push(r, hit);
    let mine = a.playing.id == Some(e.id);
    let playing = mine && !a.playing.paused;
    let mid = y + ROW / 2.0;
    let mut l = k.x + 10.0;
    if cover {
        a.cover(cx, c, t, [l, mid - 24.0, 48.0], &e.cover, &e.podcast);
        l += 64.0;
    }
    // From the right: play, download, queue, heard.
    let mut right = k.x + k.w - 10.0 - 36.0;
    bar::button(a, c, t, right, mid - 18.0, 36.0, mine, playing, Hit::Play(e.id));
    right -= 22.0;
    let full = picked || over;
    let part = a.lists.loading.iter().find(|l| l.0 == e.id).map(|l| l.1);
    if let Some(p) = part {
        c.arc(right, mid, 9.0, 2.5, 0.0, std::f32::consts::TAU, t.line_strong);
        if p > 0.0 {
            let from = -std::f32::consts::FRAC_PI_2;
            c.arc(right, mid, 9.0, 2.5, from, from + std::f32::consts::TAU * p as f32, t.accent);
        }
        a.hits.push([right - 16.0, mid - 18.0, 32.0, 36.0], Hit::Undownload(e.id));
        right -= 34.0;
    } else if e.file {
        // Downloaded: a click removes the file.
        let (g, h) = if full { ("\u{f09e7}", Hit::Undownload(e.id)) } else { ("\u{f0120}", Hit::Undownload(e.id)) };
        bar::glyph(a, c, t, right, mid, g, 18.0, !full, h);
        right -= 34.0;
    } else if full {
        bar::glyph(a, c, t, right, mid, "\u{f0b8f}", 18.0, false, Hit::Download(e.id));
        right -= 34.0;
    }
    if full {
        let queued = a.lists.queue.iter().any(|q| q.id == e.id);
        if !mine {
            let (g, h) = if queued { ("\u{f0413}", Hit::Dequeue(e.id)) } else { ("\u{f0412}", Hit::Enqueue(e.id)) };
            bar::glyph(a, c, t, right, mid, g, 19.0, queued, h);
            right -= 34.0;
        }
        bar::glyph(a, c, t, right, mid, "\u{f05e1}", 18.0, e.heard, Hit::Heard(e.id, !e.heard));
        right -= 34.0;
    }
    let tw = right + 10.0 - l;
    let dim = e.heard && !mine;
    let (tf, sf) = (ui(t, 15.0, false), ui(t, 13.0, false));
    let title = fit(c, &e.title, tf, tw);
    let (pos, secs) = if mine { (a.playing.pos, a.playing.secs) } else { (e.pos, e.secs as f64) };
    let begun = pos > 1.0 && secs > 1.0;
    let up = if begun { 16.0 } else { 11.0 };
    c.text(l, mid - up, &title, tf, if dim { t.faint } else { t.text });
    let mut parts: Vec<String> = Vec::new();
    if cover {
        parts.push(e.podcast.clone());
    }
    if e.heard {
        parts.push("heard".into());
    } else if begun {
        parts.push(format!("{} left", model::length((secs - pos).max(0.0) as i64)));
    } else {
        parts.extend(Some(model::day(e.ts, model::now())).filter(|s| !s.is_empty()));
        if e.secs > 0 {
            parts.push(model::length(e.secs));
        }
    }
    let s = fit(c, &parts.join(" · "), sf, tw);
    c.text(l, mid - up + 22.0, &s, sf, if dim { t.faint } else { t.muted });
    if begun {
        let bw = tw.min(260.0);
        c.rrect(l, mid + 22.0, bw, 4.0, 2.0, t.line_strong);
        c.rrect(l, mid + 22.0, (bw * (pos / secs).clamp(0.0, 1.0) as f32).max(4.0), 4.0, 2.0, t.accent);
    }
}

fn start_page(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, k: &mut Col, narrow: bool) {
    if !a.ready {
        return;
    }
    let l = a.lists.clone();
    let seen = |e: &Ep, l: &[Ep]| l.iter().any(|x| x.id == e.id);
    if l.feeds.is_empty() && l.started.is_empty() && l.queue.is_empty() {
        let mid = k.x + k.w / 2.0;
        k.y = (k.top + (k.bottom - k.top) * 0.36).max(k.y);
        centred(c, mid, k.y - 46.0, "\u{f0994}", icon(40.0), t.faint);
        centred(c, mid, k.y + 6.0, "No podcasts yet", ui(t, 18.0, true), t.text);
        let f = ui(t, t.fs_body, false);
        let s = fit(c, "Search by name, or paste the address of a feed.", f, k.w);
        centred(c, mid, k.y + 34.0, &s, f, t.muted);
        let s = "Import a list (OPML) …";
        let w = c.measure(s, ui(t, 13.0, false)) + 28.0;
        pill(a, c, t, mid - w / 2.0, k.y + 60.0, s, false, Hit::Import);
        k.y += 100.0;
        return;
    }
    // Refresh, import, export at the right of the first label.
    let y = k.y + 16.0;
    let mut right = k.x + k.w - 24.0;
    for (g, h) in [("\u{f0207}", Hit::Export), ("\u{f02fa}", Hit::Import), ("\u{f0450}", Hit::Refresh)] {
        bar::glyph(a, c, t, right, y + 12.0, g, 18.0, false, h.clone());
        if a.hover == Some(h.clone()) {
            let s = match h {
                Hit::Export => "Save the list (OPML)",
                Hit::Import => "Import a list (OPML)",
                _ => "Look for new episodes",
            };
            let f = ui(t, t.fs_small, false);
            let sw = c.measure(s, f);
            c.text(k.x + k.w - 128.0 - sw, y + 12.0, s, f, t.muted);
        }
        right -= 36.0;
    }
    if l.fetching > 0 && !matches!(a.hover, Some(Hit::Export | Hit::Import | Hit::Refresh)) {
        let s = if l.fetching > 1 { format!("Fetching {} podcasts …", l.fetching) } else { "Fetching …".into() };
        let f = ui(t, t.fs_small, false);
        let sw = c.measure(&s, f);
        c.text(k.x + k.w - 128.0 - sw, y + 12.0, &s, f, t.faint);
    }
    // What plays leads.
    let mut going: Vec<&Ep> = l.started.iter().collect();
    going.sort_by_key(|e| a.playing.id != Some(e.id));
    if !going.is_empty() {
        label(c, t, k, "Continue");
        for e in going.iter().take(4) {
            episode(a, cx, c, t, k, e, true);
        }
    }
    if !l.queue.is_empty() {
        label(c, t, k, "Up next");
        for e in &l.queue {
            episode(a, cx, c, t, k, e, true);
        }
    }
    let fresh: Vec<&Ep> = l.fresh.iter().filter(|e| !seen(e, &l.queue) && a.playing.id != Some(e.id)).collect();
    label(c, t, k, "New");
    for e in &fresh {
        episode(a, cx, c, t, k, e, true);
    }
    if fresh.is_empty() {
        c.text(k.x + 10.0, k.y + 12.0, "Nothing new. New episodes appear here.", ui(t, t.fs_body, false), t.muted);
        k.y += 30.0;
    }
    let kept: Vec<&Ep> = l.downloads.iter().filter(|e| !seen(e, &l.queue) && !seen(e, &l.fresh) && !seen(e, &l.started)).collect();
    if !kept.is_empty() {
        label(c, t, k, "Downloaded");
        for e in kept {
            episode(a, cx, c, t, k, e, true);
        }
    }
    if narrow && !l.feeds.is_empty() {
        label(c, t, k, "Podcasts");
        for (i, f) in l.feeds.iter().enumerate() {
            let on = row(a, k, 56.0, Hit::Go(Page::Feed(f.id)));
            if k.sees(56.0) {
                side::podcast(a, cx, c, t, i, [k.x, k.y, k.w], on);
            }
            k.y += 56.0;
        }
    }
}

fn feed_page(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, k: &mut Col, id: i64, narrow: bool) {
    let f = a.feed.clone();
    if f.id == 0 {
        return;
    }
    let size = if narrow { 96.0 } else { 148.0 };
    a.cover(cx, c, t, [k.x + 10.0, k.y, size], &f.cover, &f.title);
    let (x, w) = (k.x + size + 34.0, k.w - size - 44.0);
    let (_, th) = c.text_at(x, k.y - 2.0, &f.title, ui(t, 22.0, true), t.text, Some(w), 1.25);
    let mut y = k.y + th + 4.0;
    let sf = ui(t, 13.0, false);
    if !f.author.is_empty() && f.author != f.title {
        let s = fit(c, &f.author, sf, w);
        c.text(x, y + 10.0, &s, sf, t.muted);
        y += 26.0;
    }
    let mut px = x;
    let (s, on) = if f.sub { ("Subscribed ✓", false) } else { ("Subscribe", true) };
    px += pill(a, c, t, px, y + 4.0, s, on, Hit::Subscribe(id, !f.sub)) + 8.0;
    if f.link.starts_with("http") {
        pill(a, c, t, px, y + 4.0, "Website", false, Hit::Link(f.link.clone()));
    }
    k.y = (y + 44.0).max(k.y + size) + 14.0;
    if !f.about.is_empty() {
        // The first sentences; the rest is on the website.
        let mut about: String = f.about.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(420).collect();
        if about.chars().count() == 420 {
            about.push('…');
        }
        let (_, h) = c.text_at(k.x + 10.0, k.y, &about, ui(t, t.fs_body, false), t.muted, Some(k.w - 20.0), 1.5);
        k.y += h + 4.0;
    }
    if !f.error.is_empty() {
        let s = fit(c, &format!("Not updated: {}", f.error), sf, k.w - 20.0);
        c.text(k.x + 10.0, k.y + 14.0, &s, sf, t.warn);
        k.y += 28.0;
    }
    label(c, t, k, &if f.count > 0 { episodes(f.count) } else { "Episodes".into() });
    let eps = std::mem::take(&mut a.episodes);
    for e in &eps {
        episode(a, cx, c, t, k, e, false);
    }
    a.episodes = eps;
}

fn find_page(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, k: &mut Col) {
    let q = a.find.text().trim().to_lowercase();
    let nf = ui(t, 15.0, false);
    let sf = ui(t, 13.0, false);
    if let Some(u) = model::address(a.find.text()) {
        label(c, t, k, "Address");
        let on = row(a, k, ROW, Hit::Address);
        if on || a.hover == Some(Hit::Address) {
            c.rrect(k.x, k.y, k.w, ROW, 12.0, if on { t.surface_hi } else { t.surface_2 });
        }
        c.text(k.x + 24.0, k.y + ROW / 2.0, "\u{f0994}", icon(22.0), t.accent);
        let wait = a.busy.is_some();
        c.text(k.x + 74.0, k.y + 25.0, if wait { "Opening …" } else { "Open this podcast" }, nf, t.text);
        let s = fit(c, &u, sf, k.w - 90.0);
        c.text(k.x + 74.0, k.y + 47.0, &s, sf, t.muted);
        a.hits.push([k.x, k.y, k.w, ROW], Hit::Address);
        k.y += ROW;
        return;
    }
    let mine: Vec<usize> = (0..a.lists.feeds.len()).filter(|i| a.lists.feeds[*i].title.to_lowercase().contains(&q)).take(8).collect();
    if !mine.is_empty() {
        label(c, t, k, "Your podcasts");
        for i in mine {
            let on = row(a, k, 56.0, Hit::Go(Page::Feed(a.lists.feeds[i].id)));
            side::podcast(a, cx, c, t, i, [k.x, k.y, k.w], on);
            k.y += 56.0;
        }
    }
    let known: Vec<String> = a.lists.feeds.iter().map(|f| f.title.to_lowercase()).collect();
    label(c, t, k, if a.searching { "Directory · searching …" } else { "Directory" });
    let found = a.found.clone();
    for (i, f) in found.iter().enumerate() {
        let hit = Hit::Found(i);
        let on = row(a, k, ROW, hit.clone());
        if k.sees(ROW) {
            if on || a.hover.as_ref() == Some(&hit) {
                c.rrect(k.x, k.y, k.w, ROW, 12.0, if on { t.surface_hi } else { t.surface_2 });
            }
            a.cover(cx, c, t, [k.x + 10.0, k.y + 12.0, 48.0], "", &f.title);
            let state = if a.busy.as_ref() == Some(&f.url) { "Opening …" } else if known.contains(&f.title.to_lowercase()) { "Subscribed" } else { "" };
            let sw = c.measure(state, sf);
            c.text(k.x + k.w - 16.0 - sw, k.y + ROW / 2.0, state, sf, t.muted);
            let w = k.w - 100.0 - sw;
            let s = fit(c, &f.title, nf, w);
            c.text(k.x + 74.0, k.y + 25.0, &s, nf, t.text);
            let n = f.count.map(|n| episodes(n as usize)).unwrap_or_default();
            let d: Vec<&str> = [f.author.as_str(), f.genre.as_str(), n.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
            let s = fit(c, &d.join(" · "), sf, w);
            c.text(k.x + 74.0, k.y + 47.0, &s, sf, t.muted);
            a.hits.push([k.x, k.y, k.w, ROW], hit);
        }
        k.y += ROW;
    }
    if found.is_empty() && !a.searching {
        c.text(k.x + 10.0, k.y + 12.0, "Nothing found", ui(t, t.fs_body, false), t.muted);
        k.y += 30.0;
    }
    let eps = a.found_eps.clone();
    if !eps.is_empty() {
        label(c, t, k, "Episodes of your podcasts");
        for e in &eps {
            episode(a, cx, c, t, k, e, true);
        }
    }
}

/// Text with links; returns its height.
fn notes(a: &mut Podcasts, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, text: &str, links: &[(usize, usize, String)]) -> f32 {
    let plain = SpanStyle { bold: false, italic: false, underline: false, color: t.text };
    let mut spans: Vec<(&str, SpanStyle)> = Vec::new();
    let mut to: Vec<Option<&String>> = Vec::new();
    let mut at = 0;
    for (from, end, url) in links {
        let (Some(before), Some(s)) = (text.get(at..*from), text.get(*from..*end)) else { continue };
        if !before.is_empty() {
            spans.push((before, plain));
            to.push(None);
        }
        let over = matches!(&a.hover, Some(Hit::Link(u)) if u == url);
        spans.push((s, SpanStyle { underline: over, color: t.accent, ..plain }));
        to.push(Some(url));
        at = *end;
    }
    if let Some(s) = text.get(at..).filter(|s| !s.is_empty()) {
        spans.push((s, plain));
        to.push(None);
    }
    let (_, h, boxes) = c.rich_at(x, y, &spans, ui(t, t.fs_body, false), Some(w), 1.55);
    for (i, b) in boxes {
        if let Some(Some(u)) = to.get(i) {
            a.hits.push(b, Hit::Link(u.to_string()));
        }
    }
    h
}

fn episode_page(a: &mut Podcasts, cx: &Cx<Podcasts>, c: &mut Canvas, t: &Theme, k: &mut Col, id: i64) {
    let Some(d) = a.details.clone().filter(|d| d.ep.id == id) else { return };
    let e = &d.ep;
    let mine = a.playing.id == Some(id);
    let two = k.w > 640.0;
    let top = k.y;
    // Left: cover, title, controls.
    let lw = if two { (k.w * 0.36).min(340.0) } else { k.w };
    let size = if two { lw } else { lw.min(220.0) };
    a.cover(cx, c, t, [k.x + (lw - size) / 2.0, top, size], &e.cover, &e.podcast);
    let mut y = top + size + 18.0;
    let (_, h) = c.text_at(k.x, y, &e.title, ui(t, 20.0, true), t.text, Some(lw), 1.3);
    y += h + 6.0;
    let sf = ui(t, 13.0, false);
    let hit = Hit::Go(Page::Feed(e.feed));
    let name = fit(c, &e.podcast, sf, lw - 110.0);
    let nw = c.text(k.x, y + 9.0, &name, sf, if a.hover.as_ref() == Some(&hit) { t.text } else { t.accent });
    a.hits.push([k.x, y - 4.0, nw, 26.0], hit);
    let mut s = String::new();
    for p in [model::day(e.ts, model::now()), if e.secs > 0 { model::length(e.secs) } else { String::new() }] {
        if !p.is_empty() {
            s.push_str(&format!(" · {p}"));
        }
    }
    c.text(k.x + nw, y + 9.0, &s, sf, t.muted);
    y += 34.0;
    if mine {
        bar::progress(a, c, t, k.x, y + 6.0, lw);
        let (at, left) = bar::times(a);
        let wait = a.playing.buffering && !a.playing.paused;
        c.text(k.x, y + 26.0, if wait { "loading …" } else { &at }, sf, t.muted);
        let w = c.measure(&left, sf);
        c.text(k.x + lw - w, y + 26.0, &left, sf, t.muted);
        y += 50.0;
        let mid = k.x + lw / 2.0;
        bar::glyph(a, c, t, mid - 66.0, y + 32.0, "\u{f1946}", 26.0, false, Hit::Skip(BACK));
        bar::button(a, c, t, mid - 32.0, y, 64.0, true, !a.playing.paused, Hit::Toggle);
        bar::glyph(a, c, t, mid + 66.0, y + 32.0, "\u{f0d06}", 26.0, false, Hit::Skip(ON));
        if a.playing.next {
            bar::glyph(a, c, t, mid + 112.0, y + 32.0, "\u{f04ad}", 24.0, false, Hit::Next);
        }
        y += 82.0;
    } else {
        let s = if e.pos > 1.0 { format!("Continue at {}", model::clock(e.pos)) } else { "Play".into() };
        pill(a, c, t, k.x, y, &format!("▶  {s}"), true, Hit::Play(id));
        y += 46.0;
    }
    // Pills in rows as wide as the column.
    let queued = a.lists.queue.iter().any(|q| q.id == id);
    let part = a.lists.loading.iter().find(|l| l.0 == id).map(|l| l.1);
    let file = a.known(id).map_or(e.file, |x| x.file) || e.file;
    let mut p: Vec<(String, bool, Hit)> = Vec::new();
    if mine {
        p.push(("Shorten silence".into(), a.playing.silence, Hit::Silence));
    } else {
        p.push(if queued { ("In the queue ✓".into(), false, Hit::Dequeue(id)) } else { ("Queue".into(), false, Hit::Enqueue(id)) });
    }
    p.push(match (part, file) {
        (Some(x), _) => (format!("Downloading {} %", (x * 100.0) as i32), false, Hit::Undownload(id)),
        (_, true) => ("Downloaded ✓".into(), false, Hit::Undownload(id)),
        _ => ("Download".into(), false, Hit::Download(id)),
    });
    p.push((if e.heard { "Heard ✓" } else { "Mark as heard" }.into(), false, Hit::Heard(id, !e.heard)));
    let mut x = k.x;
    for (s, on, h) in p {
        let w = c.measure(&s, ui(t, 13.0, false)) + 28.0;
        if x > k.x && x + w > k.x + lw {
            (x, y) = (k.x, y + 38.0);
        }
        x += pill(a, c, t, x, y, &s, on, h) + 8.0;
    }
    y += 46.0;
    let left_end = y;

    // Right (below when narrow): chapters, notes or transcript, what comes next.
    let mut r = if two { Col { x: k.x + lw + 44.0, w: k.w - lw - 44.0, y: top - 16.0, ..*k } } else { Col { x: k.x, y: y - 8.0, ..*k } };
    if !d.chapters.is_empty() {
        label(c, t, &mut r, "Chapters");
        let now = mine.then(|| d.chapter(a.dragging.unwrap_or(a.playing.pos))).flatten();
        for (i, (at, name)) in d.chapters.iter().enumerate() {
            let hit = Hit::At(*at);
            let on = row(a, &r, 38.0, hit.clone());
            if r.sees(38.0) {
                let over = a.hover.as_ref() == Some(&hit);
                if on || over || now == Some(i) {
                    c.rrect(r.x, r.y, r.w, 38.0, 10.0, if now == Some(i) || on { t.surface_hi } else { t.surface_2 });
                }
                let f = ui(t, t.fs_body, false);
                c.text(r.x + 12.0, r.y + 19.0, &model::clock(*at), sf, if now == Some(i) { t.accent } else { t.faint });
                let s = fit(c, name, f, r.w - 88.0);
                c.text(r.x + 76.0, r.y + 19.0, &s, f, t.text);
                a.hits.push([r.x, r.y, r.w, 38.0], hit);
            }
            r.y += 38.0;
        }
    }
    if d.transcript {
        r.y += 14.0;
        let w = pill(a, c, t, r.x + 10.0, r.y, "About", !a.reading, if a.reading { Hit::Transcript } else { Hit::ClearNote });
        pill(a, c, t, r.x + 18.0 + w, r.y, "Transcript", a.reading, if a.reading { Hit::ClearNote } else { Hit::Transcript });
        r.y += 42.0;
    } else {
        label(c, t, &mut r, "About this episode");
    }
    if a.reading {
        match a.transcript.take() {
            None => {
                c.text(r.x + 12.0, r.y + 14.0, "Loading …", ui(t, t.fs_body, false), t.muted);
                r.y += 30.0;
            }
            Some(l) => {
                let pos = a.playing.pos + 0.3;
                let now = mine.then(|| l.iter().rposition(|p| p.0 >= 0.0 && p.0 <= pos)).flatten();
                for (i, (at, s)) in l.iter().enumerate() {
                    let timed = *at >= 0.0;
                    let ind = if timed { 76.0 } else { 12.0 };
                    let over = timed && a.hover.as_ref() == Some(&Hit::At(*at));
                    let col = if now == Some(i) || over || now.is_none() { t.text } else { t.muted };
                    let (_, h) = c.text_at(r.x + ind, r.y, s, ui(t, t.fs_body, false), col, Some(r.w - ind - 10.0), 1.55);
                    if timed {
                        c.text(r.x + 12.0, r.y + 11.0, &model::clock(*at), sf, if now == Some(i) { t.accent } else { t.faint });
                        a.hits.push([r.x, r.y, r.w, h], Hit::At(*at));
                    }
                    r.y += h + 12.0;
                }
                a.transcript = Some(l);
            }
        }
    } else if d.notes.is_empty() {
        c.text(r.x + 12.0, r.y + 10.0, "No description", ui(t, t.fs_body, false), t.faint);
        r.y += 26.0;
    } else {
        let (x, y, w) = (r.x + 12.0, r.y, r.w - 22.0);
        r.y += notes(a, c, t, x, y, w, &d.notes, &d.links) + 8.0;
    }
    if mine && !a.lists.queue.is_empty() {
        label(c, t, &mut r, "Up next");
        for e in a.lists.queue.clone() {
            episode(a, cx, c, t, &mut r, &e, true);
        }
    }
    k.y = left_end.max(r.y);
}

/// The keys (F1).
pub fn help(c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    const K: [(&str, &str); 13] = [
        ("Space", "play, pause"),
        ("← →", "15 s back, 30 s on"),
        ("↑ ↓", "pick a row"),
        ("Enter", "play it"),
        ("→", "open it"),
        ("Q", "into the queue, out of it"),
        ("D", "download, remove the download"),
        ("H", "heard, not heard"),
        ("N", "next in the queue"),
        ("P", "what plays now"),
        ("S", "shorten silence"),
        ("Ctrl+F  /", "search"),
        ("Esc", "back"),
    ];
    c.rect(0.0, 0.0, w, h, luneo_render::Rgba(0, 0, 0, 150));
    let (pw, ph) = ((w - 24.0).min(420.0), K.len() as f32 * 30.0 + 70.0);
    let (x, y) = ((w - pw) / 2.0, ((h - ph) / 2.0).max(0.0));
    c.rrect(x, y, pw, ph, 16.0, t.surface_2);
    c.border(x, y, pw, ph, 16.0, 1.0, t.line_strong);
    c.text(x + 24.0, y + 32.0, "Keys", ui(t, 16.0, true), t.text);
    let f = ui(t, t.fs_body, false);
    for (i, (key, what)) in K.iter().enumerate() {
        let y = y + 70.0 + i as f32 * 30.0;
        c.text(x + 24.0, y, key, f, t.accent);
        c.text(x + 130.0, y, what, f, t.text);
    }
}
