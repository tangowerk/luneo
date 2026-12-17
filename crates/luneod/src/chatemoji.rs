//! The chats' emoji picker (KC 2026-12-16): the ☺ button left of the input (or Ctrl+E) opens a grid above
//! it. Recently used emoji come first (the palette's frecency, `emoji:<e>`, shared with its emoji mode),
//! typing searches the English and German names and keywords, arrows move, Enter puts the emoji into the
//! draft and closes, a click puts it in and stays open, Esc closes.

use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::emoji::Emoji;
use crate::panel::{Hit, Hits, fit, ui};
use crate::theme::Theme;
use luneo_render::Canvas;

/// Recently used emoji shown before the rest (empty search).
const RECENT: usize = 18;
pub const CELL: f32 = 38.0;
const COLS: usize = 12;
const ROWS: usize = 5;
const HEAD: f32 = 36.0;

#[derive(Default)]
pub struct Picker {
    all: Vec<Emoji>,
    /// Lowercased search text of each emoji (English and German names and keywords), and its names alone
    /// (a match there ranks first: "daumen" brings thumbs up before crossed fingers).
    hay: Vec<String>,
    names: Vec<String>,
    pub q: String,
    /// Indices into `all` as shown.
    pub shown: Vec<usize>,
    /// How many of `shown` are the recent ones (empty search only).
    pub recent: usize,
    pub sel: usize,
    /// First visible grid row.
    top: usize,
    /// C1: the picked emoji is a reaction to this message (chat, id) instead of text for the draft.
    pub react: Option<(String, String)>,
}

impl std::fmt::Debug for Picker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picker({:?}, {} shown)", self.q, self.shown.len())
    }
}

pub fn is_open(app: &App) -> bool {
    app.ui.chats.emoji.is_some()
}

pub fn toggle(app: &mut App) {
    if app.ui.chats.emoji.take().is_some() {
        return;
    }
    open_picker(app, None);
}

/// C1: the picker for a reaction to message `id` of `chat` (the message menu's React… / "+").
pub fn open_react(app: &mut App, chat: &str, id: &str) {
    open_picker(app, Some((chat.to_string(), id.to_string())));
}

fn open_picker(app: &mut App, react: Option<(String, String)>) {
    let all = crate::emoji::load();
    let hay = all
        .iter()
        .map(|e| format!("{} {} {} {} {}", e.name, e.keywords, e.name_de, e.words_de, e.words_en).to_lowercase())
        .collect();
    let names = all.iter().map(|e| format!("{} {}", e.name, e.name_de).to_lowercase()).collect();
    app.ui.chats.emoji = Some(Picker { all, hay, names, react, ..Default::default() });
    search(app);
}

fn frecency(app: &mut App) -> &mut crate::frecency::Frecency {
    app.ui.pal.frecency.get_or_insert_with(|| crate::frecency::Frecency::open(crate::frecency::default_path()))
}

/// Every word of the query starts a word of the emoji's names or keywords.
fn matches(hay: &str, q: &str) -> bool {
    q.split_whitespace().all(|w| hay.split(|c: char| !c.is_alphanumeric()).any(|h| h.starts_with(w)))
}

fn search(app: &mut App) {
    let used = frecency(app).uses("emoji:");
    let Some(p) = app.ui.chats.emoji.as_mut() else { return };
    let q = p.q.trim().to_lowercase();
    let mut recent: Vec<(usize, f32)> = Vec::new();
    if q.is_empty() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for (e, n, last) in used {
            if let Some(i) = p.all.iter().position(|x| x.emoji == e) {
                // Uses, newer ones worth more (a week halves them).
                let age = now.saturating_sub(last) as f32 / 604_800.0;
                recent.push((i, n.min(50) as f32 / (1.0 + age)));
            }
        }
        recent.sort_by(|a, b| b.1.total_cmp(&a.1));
        recent.truncate(RECENT);
    }
    p.recent = recent.len();
    p.shown = recent.into_iter().map(|(i, _)| i).collect();
    let mut found: Vec<usize> = (0..p.all.len()).filter(|&i| matches(&p.hay[i], &q)).collect();
    if !q.is_empty() {
        // A name that starts with the query first, then one that has its words, then keywords.
        let (all, names) = (&p.all, &p.names);
        found.sort_by_key(|&i| {
            let e = &all[i];
            if e.name.to_lowercase().starts_with(&q) || e.name_de.to_lowercase().starts_with(&q) {
                0
            } else if matches(&names[i], &q) {
                1
            } else {
                2
            }
        });
    }
    p.shown.extend(found);
    p.sel = 0;
    p.top = 0;
}

/// Puts the selected (or `i`-th shown) emoji into the draft.
fn put(app: &mut App, i: usize) {
    let Some(e) = app.ui.chats.emoji.as_ref().and_then(|p| p.shown.get(i).map(|&k| p.all[k].emoji.clone())) else { return };
    frecency(app).bump(&format!("emoji:{e}"));
    if let Some((chat, id)) = app.ui.chats.emoji.as_mut().and_then(|p| p.react.take()) {
        app.ui.chats.emoji = None;
        crate::chatmenu::react(app, &chat, &id, &e);
        return;
    }
    crate::chats::insert_text(app, &e);
}

fn step(p: &mut Picker, d: i64) {
    if p.shown.is_empty() {
        return;
    }
    p.sel = (p.sel as i64 + d).clamp(0, p.shown.len() as i64 - 1) as usize;
    let row = p.sel / COLS;
    if row < p.top {
        p.top = row;
    } else if row >= p.top + ROWS {
        p.top = row + 1 - ROWS;
    }
}

/// Keys while the picker is open (all of them are its own).
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let Some(p) = app.ui.chats.emoji.as_mut() else { return false };
    match k.sym {
        Keysym::Escape => app.ui.chats.emoji = None,
        Keysym::e | Keysym::E if k.ctrl => app.ui.chats.emoji = None,
        Keysym::Left => step(p, -1),
        Keysym::Right => step(p, 1),
        Keysym::Up => step(p, -(COLS as i64)),
        Keysym::Down => step(p, COLS as i64),
        Keysym::Page_Up => step(p, -((COLS * ROWS) as i64)),
        Keysym::Page_Down => step(p, (COLS * ROWS) as i64),
        Keysym::Return | Keysym::KP_Enter | Keysym::Tab => {
            let i = p.sel;
            put(app, i);
            app.ui.chats.emoji = None;
        }
        Keysym::BackSpace => {
            if p.q.pop().is_some() {
                search(app);
            }
        }
        _ => {
            let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if !typed.is_empty() && !k.ctrl && !k.alt {
                p.q.push_str(&typed);
                search(app);
            }
        }
    }
    true
}

pub fn click(app: &mut App, i: usize) {
    if let Some(p) = app.ui.chats.emoji.as_mut() {
        p.sel = i;
    }
    put(app, i);
}

/// Scrolls the grid by rows (the wheel over it).
pub fn scroll(app: &mut App, down: bool) {
    let Some(p) = app.ui.chats.emoji.as_mut() else { return };
    let rows = p.shown.len().div_ceil(COLS);
    p.top = if down { (p.top + 1).min(rows.saturating_sub(ROWS)) } else { p.top.saturating_sub(1) };
}

/// The picker's size.
pub fn size() -> (f32, f32) {
    (COLS as f32 * CELL + 16.0, HEAD + ROWS as f32 * CELL + 30.0)
}

/// Paints the picker with its bottom-left corner at (x, bottom).
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, x: f32, bottom: f32, hits: &mut Hits) {
    let Some(p) = app.ui.chats.emoji.as_ref() else { return };
    let (w, h) = size();
    let y = bottom - h;
    let r = (t.radius * 0.7).min(8.0);
    c.rrect(x, y, w, h, r, t.surface_2);
    c.border(x, y, w, h, r, t.border, t.accent);
    hits.push(x, y, w, h, Hit::ChatEmojiPanel);
    let sf = ui(t, t.fs_small, false);
    let df = ui(t, t.fs_body, false);
    // Search line.
    let cy = y + HEAD / 2.0;
    if p.q.is_empty() {
        c.text(x + 12.0, cy, "Search emoji", df, t.faint);
    } else {
        let tw = c.text(x + 12.0, cy, &p.q, df, t.text);
        c.rect(x + 13.0 + tw, cy - 8.0, 1.5, 16.0, t.accent);
    }
    if let Some(e) = p.shown.get(p.sel).map(|&i| &p.all[i]) {
        let name = if crate::emoji::german_query(&p.q, &e.words_de, &e.words_en) { &e.name_de } else { &e.name };
        let name = fit(c, name, sf, w * 0.6);
        let nw = c.measure(&name, sf);
        c.text(x + w - 12.0 - nw, cy, &name, sf, t.muted);
    }
    c.rect(x + 8.0, y + HEAD, w - 16.0, t.border, t.line);
    let gy = y + HEAD + 4.0;
    if p.shown.is_empty() {
        c.text(x + 12.0, gy + CELL / 2.0, "no emoji found", sf, t.muted);
    }
    let ef = ui(t, 22.0, false);
    for (n, &i) in p.shown.iter().enumerate().skip(p.top * COLS).take(COLS * ROWS) {
        let (row, col) = (n / COLS - p.top, n % COLS);
        let cx = x + 8.0 + col as f32 * CELL;
        let ry = gy + row as f32 * CELL;
        if n == p.sel {
            c.rrect(cx, ry, CELL, CELL, 6.0, t.surface_hi);
            c.border(cx, ry, CELL, CELL, 6.0, t.border, t.accent);
        }
        let e = &p.all[i].emoji;
        let ew = c.measure(e, ef);
        c.text(cx + (CELL - ew) / 2.0, ry + CELL / 2.0, e, ef, t.text);
        hits.push(cx, ry, CELL, CELL, Hit::ChatEmojiCell(n));
    }
    // Foot: what is shown and the keys.
    let foot = if p.recent > 0 && p.sel < p.recent { "recently used" } else if p.q.is_empty() { "all emoji" } else { "matches" };
    let fy = y + h - 13.0;
    c.text(x + 12.0, fy, foot, sf, t.faint);
    let keys = if p.react.is_some() { "enter or click reacts · esc closes" } else { "enter inserts · click keeps it open · esc closes" };
    let kw = c.measure(keys, sf);
    c.text(x + w - 12.0 - kw, fy, keys, sf, t.faint);
}

pub fn state(app: &App) -> serde_json::Value {
    match app.ui.chats.emoji.as_ref() {
        None => serde_json::Value::Null,
        Some(p) => serde_json::json!({
            "query": p.q,
            "shown": p.shown.len(),
            "recent": p.recent,
            "react": p.react.is_some(),
            "selected": p.shown.get(p.sel).map(|&i| p.all[i].name.clone()),
        }),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_match_at_their_start() {
        let hay = "thumbs up hand ok daumen hoch";
        assert!(super::matches(hay, "thu"));
        assert!(super::matches(hay, "daum ho"));
        assert!(!super::matches(hay, "umbs"));
        assert!(super::matches(hay, ""));
    }
}
