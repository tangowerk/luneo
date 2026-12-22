//! The left column: search field, chats, and while searching the hits in chats and messages.

use luneo_kit::Cx;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};

use crate::model::{self, Chat};
use crate::{Chats, Focus, Hit, avatar, centred, fit, icon, mix, ui};

const FIND_H: f32 = 60.0;
const ROW: f32 = 60.0;
const LABEL: f32 = 28.0;

#[derive(Default)]
pub struct List {
    y: f32,
    max: f32,
    /// The picked row while searching.
    pub sel: usize,
    /// Keep the picked row in view on the next frame.
    follow: bool,
}

impl List {
    pub fn scroll(&mut self, dy: f32) {
        self.y = (self.y + dy).clamp(0.0, self.max);
    }

    pub fn top(&mut self) {
        self.y = 0.0;
        self.sel = 0;
    }

    pub fn step(&mut self, down: bool) {
        self.sel = if down { self.sel + 1 } else { self.sel.saturating_sub(1) };
        self.follow = true;
    }

    pub fn clamp(&mut self, n: usize) {
        self.sel = self.sel.min(n.saturating_sub(1));
    }
}

/// The chats for what is typed in the search field (archived ones only when searched for).
fn chats(a: &Chats) -> Vec<&Chat> {
    let q = a.find.text().trim().to_lowercase();
    let mut v: Vec<&Chat> =
        a.chats.iter().filter(|c| if q.is_empty() { !c.archived } else { c.title().to_lowercase().contains(&q) }).collect();
    if !q.is_empty() {
        // Names that start with it first.
        v.sort_by_key(|c| !c.title().to_lowercase().split_whitespace().any(|w| w.starts_with(&q)));
    }
    v
}

/// The rows in order: what Enter and the arrow keys work on.
pub fn rows(a: &Chats) -> Vec<Hit> {
    let hits = 0..if a.find.text().trim().is_empty() { 0 } else { a.found.len() };
    chats(a).into_iter().map(|c| Hit::Chat(c.id.clone())).chain(hits.map(Hit::Found)).collect()
}

pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    let bg = mix(t.surface, t.surface_2, 0.6);
    c.rect(0.0, 0.0, w, h, bg);
    let searching = !a.find.text().trim().is_empty();
    let now = model::now();

    // Rows first: the search field covers what scrolls under it.
    let mut y = FIND_H - a.list.y;
    let n0 = a.hits.len();
    let list: Vec<Chat> = chats(a).into_iter().cloned().collect();
    let found = if searching { a.found.clone() } else { Vec::new() };
    let small = ui(t, t.fs_small, false);
    let mut k = 0;
    let mut picked: Option<(f32, f32)> = None;
    let label = |c: &mut Canvas, y: &mut f32, s: &str| {
        c.text(20.0, *y + LABEL / 2.0 + 2.0, s, small, t.faint);
        *y += LABEL;
    };
    if searching && !list.is_empty() {
        label(c, &mut y, "Chats");
    }
    for ch in &list {
        let hit = Hit::Chat(ch.id.clone());
        let on = if searching { a.focus == Focus::Find && k == a.list.sel } else { ch.id == a.open };
        if k == a.list.sel {
            picked = Some((y, y + ROW));
        }
        if y + ROW > 0.0 && y < h {
            let bold = ch.unread > 0 && !ch.muted;
            row(c, t, y, w, on, a.hover.as_ref() == Some(&hit));
            avatar(c, t, 18.0, y + (ROW - 38.0) / 2.0, 38.0, ch);
            let draft = a.drafts.get(&ch.id).filter(|d| !d.text.trim().is_empty() && ch.id != a.open);
            let tx = 68.0;
            let right = w - 18.0;
            let time = model::when(ch.last_ts, now);
            let tw = c.measure(&time, small);
            c.text(right - tw, y + 20.0, &time, small, if bold { t.accent } else { t.faint });
            let nf = ui(t, t.fs_body, bold);
            let mut nx = right - tw - 10.0;
            for (on, g) in [(ch.muted, "\u{f009b}"), (ch.pinned, "\u{f0403}")] {
                if on {
                    nx -= 16.0;
                    c.text(nx, y + 20.0, g, icon(13.0), t.faint);
                }
            }
            let name = fit(c, ch.title(), nf, nx - tx - 6.0);
            c.text(tx, y + 20.0, &name, nf, t.text);
            let mut pw = right - tx;
            if ch.unread > 0 {
                let s = if ch.unread > 99 { "99+".to_string() } else { ch.unread.to_string() };
                let bw = (c.measure(&s, small) + 12.0).max(18.0);
                let (fill, ink) = if ch.muted { (t.line_strong, t.text) } else { (t.accent, t.on_accent) };
                c.rrect(right - bw, y + 31.0, bw, 18.0, 9.0, fill);
                centred(c, right - bw / 2.0, y + 40.0, &s, small, ink);
                pw -= bw + 8.0;
            }
            let pf = ui(t, 13.0, false);
            match draft {
                Some(d) => {
                    let lw = c.text(tx, y + 40.0, if d.ai { "✦ Suggestion: " } else { "Draft: " }, pf, t.accent);
                    let s = fit(c, &d.text.replace('\n', " "), pf, pw - lw);
                    c.text(tx + lw, y + 40.0, &s, pf, t.muted);
                }
                None => {
                    let s = if ch.preview_mine { format!("you: {}", ch.preview) } else { ch.preview.clone() };
                    let s = fit(c, &s, pf, pw);
                    c.text(tx, y + 40.0, &s, pf, if bold { t.text } else { t.muted });
                }
            }
            a.hits.push([8.0, y, w - 16.0, ROW], hit);
        }
        y += ROW;
        k += 1;
    }
    if !found.is_empty() {
        label(c, &mut y, "Messages");
    }
    for (i, f) in found.iter().enumerate() {
        let hit = Hit::Found(i);
        if k == a.list.sel {
            picked = Some((y, y + ROW));
        }
        if y + ROW > 0.0 && y < h {
            row(c, t, y, w, a.focus == Focus::Find && k == a.list.sel, a.hover.as_ref() == Some(&hit));
            let ch = a.chats.iter().find(|x| x.id == f.chat).cloned().unwrap_or_default();
            avatar(c, t, 18.0, y + (ROW - 38.0) / 2.0, 38.0, &ch);
            let time = model::when(f.ts, now);
            let tw = c.measure(&time, small);
            c.text(w - 18.0 - tw, y + 20.0, &time, small, t.faint);
            let nf = ui(t, t.fs_body, false);
            let name = fit(c, ch.title(), nf, w - 18.0 - tw - 78.0);
            c.text(68.0, y + 20.0, &name, nf, t.text);
            let pf = ui(t, 13.0, false);
            let who = if f.mine { "you: ".to_string() } else if f.sender.is_empty() { String::new() } else { format!("{}: ", first(&f.sender)) };
            // The hit itself in the accent colour.
            let mut x = 68.0;
            let (lo, hi) = f.at;
            for (s, col) in [(who.as_str(), t.muted), (&f.text[..lo], t.muted), (&f.text[lo..hi], t.accent), (&f.text[hi..], t.muted)] {
                if x < w - 24.0 && !s.is_empty() {
                    let s = fit(c, s, pf, w - 18.0 - x);
                    x += c.text(x, y + 40.0, &s, pf, col);
                }
            }
            a.hits.push([8.0, y, w - 16.0, ROW], hit);
        }
        y += ROW;
        k += 1;
    }
    let end = y + a.list.y;
    a.list.max = (end + 8.0 - h).max(0.0);
    a.hits.clip_since(n0, [0.0, FIND_H, w, h - FIND_H]);
    if std::mem::take(&mut a.list.follow)
        && let Some((y0, y1)) = picked
    {
        let d = if y0 < FIND_H { y0 - FIND_H } else if y1 > h { y1 - h } else { 0.0 };
        a.list.scroll(d);
        if d != 0.0 {
            cx.redraw();
        }
    }
    if a.list.y > a.list.max {
        a.list.y = a.list.max;
        cx.redraw();
    }
    if k == 0 {
        let s = match (searching, a.state.as_str()) {
            (true, _) => "Nothing found",
            (_, "unlinked") => "WhatsApp isn't linked",
            (_, "") if !a.wa.up() => "WhatsApp isn't running",
            _ => "No chats yet",
        };
        centred(c, w / 2.0, FIND_H + 40.0, s, ui(t, t.fs_body, false), t.muted);
    }

    // Search field.
    c.rect(0.0, 0.0, w, FIND_H, bg);
    let on = a.focus == Focus::Find;
    c.rrect(12.0, 12.0, w - 24.0, 36.0, 10.0, mix(t.surface_2, t.surface_hi, 0.35));
    if on && cx.focused {
        c.border(12.0, 12.0, w - 24.0, 36.0, 10.0, 1.0, t.accent);
    }
    c.text(24.0, 30.0, "\u{f002}", icon(14.0), t.muted);
    let f = ui(t, t.fs_body, false);
    a.hits.push([12.0, 12.0, w - 24.0, 36.0], Hit::Find);
    let clear = !a.find.text().is_empty();
    let fh = f.size * 1.4;
    a.find.paint(c, t, f, 48.0, 30.0 - fh / 2.0, w - 70.0 - if clear { 22.0 } else { 0.0 }, on && cx.focused, "Search", t.text);
    if clear {
        c.text(w - 38.0, 30.0, "\u{f0156}", icon(15.0), t.muted);
        a.hits.push([w - 46.0, 14.0, 32.0, 32.0], Hit::ClearFind);
    }
    if a.list.y > 0.0 {
        c.rect(0.0, FIND_H - 1.0, w, 1.0, t.line);
    }
    c.rect(w - 1.0, 0.0, 1.0, h, t.line);
}

fn row(c: &mut Canvas, t: &Theme, y: f32, w: f32, on: bool, hover: bool) {
    let col = if on { t.surface_hi } else if hover { t.surface_2 } else { return };
    c.rrect(8.0, y, w - 16.0, ROW, 10.0, Rgba(col.0, col.1, col.2, col.3));
}

/// A first name; neutral labels ("Member Y6") stay whole.
pub fn first(name: &str) -> &str {
    if name.starts_with("Member ") { name } else { name.split_whitespace().next().unwrap_or(name) }
}
