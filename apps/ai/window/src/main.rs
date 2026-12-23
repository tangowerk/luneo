//! luneo-ai: the conversation with luneo's AI. The questions, what was done and the answers, the stored conversations, the
//! model that answers, what of the desktop goes along with a question. Everything comes from luneod (link.rs), which runs the
//! AI's service and asks the user before what can't be undone; without this window nothing of it stops.
//!
//! `luneo-ai [--theme T] [--override K=V]… [--scale120 N]`

mod link;
mod talk;

use std::collections::HashSet;

use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs, desk};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Font};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::talk::{Kind, Line, Turn};

const PAD: f32 = 24.0;
const HEAD_H: f32 = 52.0;
const FOOT_H: f32 = 34.0;
const CHIP_H: f32 = 28.0;
const ROW_H: f32 = 50.0;
/// Text is no wider than this: longer lines are hard to read.
const TEXT_MAX: f32 = 900.0;
/// Between two turns.
const TURN_GAP: f32 = 26.0;
const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Copy, Debug, PartialEq)]
enum View {
    Talk,
    History,
    Models,
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Show(View),
    New,
    Setup,
    Chip(usize),
    /// The picture that waits for a question goes.
    Drop,
    Line(usize),
    Input,
    Send,
    Stop,
    Row(usize),
    Delete(usize),
}

/// What luneod says besides the turns.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Told {
    ready: bool,
    by: String,
    busy: bool,
    undo: bool,
    note: Option<String>,
    chips: Vec<(usize, String, bool)>,
    picture: Option<[u32; 2]>,
    chat: Option<String>,
    /// What waits for the user's OK (asked in luneo's own popup).
    waits: Option<String>,
    count: usize,
    from: usize,
    turns: Vec<Turn>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Chat {
    id: String,
    title: String,
    updated: u64,
    by: String,
    turns: usize,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Model {
    provider: String,
    model: String,
    on: bool,
}

pub struct Ai {
    told: Told,
    turns: Vec<Turn>,
    /// Turns laid out for a width; None: changed since.
    /// The turn whose changes were undone here (its number and question).
    undone: Option<(usize, String)>,
    laid: Vec<Option<Vec<Line>>>,
    laid_w: f32,
    /// luneod answers.
    there: bool,
    view: View,
    ask: Input,
    find: Input,
    filter: Input,
    finding: bool,
    /// Which of the lines found.
    hit: usize,
    open: HashSet<(usize, usize)>,
    /// All lines of the last frame: the turn they belong to, and where they start (from the conversation's top).
    lines: Vec<(usize, f32, Line)>,
    /// Picked lines (first, last pressed).
    pick: Option<(usize, usize)>,
    dragging: bool,
    /// How far up from the end; 0 follows new text.
    up: f32,
    tall: f32,
    room: f32,
    chats: Option<Vec<Chat>>,
    models: Vec<Model>,
    sel: usize,
    scroll: f32,
    follow: bool,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    /// Text, and whether it is an error.
    pub note: Option<(String, bool)>,
}

type C = Cx<Ai>;

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Ai {
    fn new() -> Ai {
        Ai {
            told: Told::default(), turns: Vec::new(), laid: Vec::new(), laid_w: 0.0, there: false, view: View::Talk, ask: Input::new(6), find: Input::new(1),
            filter: Input::new(1), finding: false, hit: 0, open: HashSet::new(), lines: Vec::new(), pick: None, dragging: false, up: 0.0, tall: 0.0, room: 0.0,
            chats: None, models: Vec::new(), sel: 0, scroll: 0.0, follow: false, hits: Hits::default(), hover: None, undone: None, note: None,
        }
    }

    // ---- what luneod says ----

    /// Asks for the whole conversation.
    pub fn load(&mut self, cx: &mut C) {
        link::chat(cx, json!({ "do": "state" }), |a, cx, r| {
            match r {
                Ok(v) => a.told(cx, v),
                Err(_) => a.lost(cx),
            }
            if cx.focused {
                a.look(cx);
            }
        });
    }

    /// luneod is gone, or the AI is off.
    pub fn lost(&mut self, cx: &mut C) {
        self.there = false;
        self.told.busy = false;
        cx.redraw();
    }

    pub fn told(&mut self, cx: &mut C, v: Value) {
        cx.redraw();
        if v["models"] == true {
            if self.view == View::Models {
                self.list_models(cx);
            }
            return;
        }
        let Ok(mut t) = serde_json::from_value::<Told>(v).map_err(|e| eprintln!("luneo-ai: {e}")) else { return };
        self.there = true;
        let same = t.chat == self.told.chat;
        if !same {
            self.clear();
        }
        // It speaks of turns this window hasn't got.
        if t.from > self.turns.len() {
            self.told = Told { chat: None, ..t };
            return self.load(cx);
        }
        // Who answered shows where it changes, Undo at the last one: those are laid out again, too.
        let keep = t.from.min(self.turns.len().saturating_sub(1)).min(self.laid.len());
        self.turns.truncate(t.from);
        self.turns.append(&mut t.turns);
        self.turns.truncate(t.count.max(t.from));
        self.laid.truncate(keep);
        if self.pick.is_some_and(|(a, b)| self.lines.get(a.max(b)).is_none_or(|l| l.0 >= keep)) {
            self.pick = None;
        }
        if let Some(n) = t.note.clone().filter(|n| self.told.note.as_ref() != Some(n)) {
            self.note = Some((n, true));
        }
        self.told = t;
    }

    fn clear(&mut self) {
        self.turns.clear();
        self.laid.clear();
        self.lines.clear();
        self.open.clear();
        (self.pick, self.up, self.tall, self.hit) = (None, 0.0, 0.0, 0);
    }

    /// The window has the keyboard: what may go along with a question now, and what was typed in the search.
    fn look(&mut self, cx: &mut C) {
        link::chat(cx, json!({ "do": "focus" }), |a, cx, r| {
            let Ok(mut v) = r else { return };
            if let Some(d) = v["draft"].take().as_str() {
                a.ask.set(d);
                a.view = View::Talk;
            }
            v["draft"] = json!(false);
            a.told(cx, v);
        });
    }

    // ---- what the user does ----

    fn send(&mut self, cx: &mut C) {
        let text = self.ask.text().trim().to_string();
        if text.is_empty() || !self.there {
            return;
        }
        self.ask.set("");
        (self.up, self.note, self.pick, self.finding) = (0.0, None, None, false);
        link::chat(cx, json!({ "do": "send", "text": text.clone() }), move |a, _, r| {
            if let Err(e) = r {
                a.note = Some((e, true));
                // Not asked: it is still there to try again.
                if a.ask.text().is_empty() {
                    a.ask.set(&text);
                }
            }
        });
    }

    fn show(&mut self, cx: &mut C, v: View) {
        self.view = if self.view == v { View::Talk } else { v };
        (self.sel, self.scroll, self.note, self.finding) = (0, 0.0, None, false);
        self.filter.set("");
        match self.view {
            View::Talk => {}
            View::History => self.list_chats(cx),
            View::Models => {
                self.list_models(cx);
                self.sel = self.models.iter().position(|m| m.on).unwrap_or(0);
                self.follow = true;
            }
        }
    }

    fn list_chats(&mut self, cx: &mut C) {
        link::chat(cx, json!({ "do": "history" }), |a, _, r| match r {
            Ok(v) => {
                a.chats = serde_json::from_value(v).ok();
                a.sel = a.sel.min(a.rows().len().saturating_sub(1));
            }
            Err(e) => a.note = Some((e, true)),
        });
    }

    fn list_models(&mut self, cx: &mut C) {
        link::chat(cx, json!({ "do": "models" }), |a, _, r| match r {
            Ok(mut v) => {
                let on = a.rows().get(a.sel).map(|i| (a.models[*i].provider.clone(), a.models[*i].model.clone()));
                a.models = serde_json::from_value(v["models"].take()).unwrap_or_default();
                let at = |a: &Ai| a.rows().iter().position(|i| match &on {
                    Some((p, m)) => a.models[*i].provider == *p && a.models[*i].model == *m,
                    None => a.models[*i].on,
                });
                a.sel = at(a).unwrap_or(0);
                a.follow = true;
            }
            Err(e) => a.note = Some((e, true)),
        });
    }

    /// The rows of the list shown, by their place in `chats` or `models`.
    fn rows(&self) -> Vec<usize> {
        let q = self.filter.text().to_lowercase();
        let fits = |s: String| q.split_whitespace().all(|w| s.contains(w));
        match self.view {
            View::Talk => Vec::new(),
            View::History => {
                let l = self.chats.as_deref().unwrap_or_default();
                (0..l.len()).filter(|i| fits(format!("{} {}", l[*i].title, l[*i].by).to_lowercase())).collect()
            }
            View::Models => (0..self.models.len()).filter(|i| fits(format!("{} {}", self.models[*i].provider, self.models[*i].model).to_lowercase())).collect(),
        }
    }

    fn select(&mut self, i: i64) {
        self.sel = i.clamp(0, self.rows().len().saturating_sub(1) as i64) as usize;
        (self.follow, self.note) = (true, None);
    }

    fn press(&mut self, cx: &mut C, i: usize) {
        let Some(k) = self.rows().get(i).copied() else { return };
        let p = match self.view {
            View::Talk => return,
            View::History => json!({ "do": "open", "id": self.chats.as_ref().map(|c| c[k].id.clone()) }),
            View::Models => json!({ "do": "model", "provider": self.models[k].provider, "model": self.models[k].model }),
        };
        link::chat(cx, p, |a, _, r| match r {
            Ok(_) => a.view = View::Talk,
            Err(e) => a.note = Some((e, true)),
        });
    }

    fn delete(&mut self, cx: &mut C, i: usize) {
        let Some(k) = self.rows().get(i).copied().filter(|_| self.view == View::History) else { return };
        let Some(l) = self.chats.as_mut() else { return };
        let c = l.remove(k);
        link::tell(cx, json!({ "do": "delete", "id": c.id }));
        self.note = Some(("conversation deleted".into(), false));
        self.sel = self.sel.min(self.rows().len().saturating_sub(1));
    }

    fn new_chat(&mut self, cx: &mut C) {
        self.view = View::Talk;
        self.note = Some(("a new conversation · the last one is in the history".into(), false));
        link::tell(cx, json!({ "do": "new" }));
    }

    fn undo(&mut self, cx: &mut C) {
        link::chat(cx, json!({ "do": "undo" }), |a, _, r| {
            a.note = Some(match r {
                Ok(v) => {
                    if let Some(i) = a.turns.len().checked_sub(1) {
                        a.undone = Some((i, a.turns[i].ask.clone()));
                        if let Some(l) = a.laid.get_mut(i) {
                            *l = None;
                        }
                    }
                    (v["note"].as_str().unwrap_or("undone").to_string(), false)
                }
                Err(e) => (e, true),
            });
        });
    }

    fn copy(&mut self, cx: &mut C) {
        let (text, what) = match (self.pick, self.turns.last()) {
            (Some((a, b)), _) => {
                let l: Vec<Line> = self.lines.iter().map(|l| l.2.clone()).collect();
                (talk::plain(&l, a.min(b), a.max(b).min(l.len().saturating_sub(1))), "copied")
            }
            (None, Some(t)) if !t.answer.trim().is_empty() => (t.answer.trim().to_string(), "the answer is copied"),
            _ => return,
        };
        cx.copy_text(text);
        self.note = Some((what.into(), false));
    }

    /// The lines with what is looked for.
    fn found(&self) -> Vec<usize> {
        let q = self.find.text().to_lowercase();
        if !self.finding || q.is_empty() {
            return Vec::new();
        }
        self.lines.iter().enumerate().filter(|(_, l)| l.2.text.to_lowercase().contains(&q)).map(|(i, _)| i).collect()
    }

    fn step_hit(&mut self, back: bool) {
        let found = self.found();
        if found.is_empty() {
            return;
        }
        let n = found.len();
        self.hit = if back { (self.hit % n + n - 1) % n } else { (self.hit + 1) % n };
        self.reveal(found[self.hit]);
    }

    /// Scrolls to line `i`.
    fn reveal(&mut self, i: usize) {
        let Some((_, y, _)) = self.lines.get(i) else { return };
        let top = self.tall - self.room - self.up;
        if *y < top || *y + 30.0 > top + self.room {
            self.up = (self.tall - y - self.room / 2.0).clamp(0.0, (self.tall - self.room).max(0.0));
        }
    }

    // ---- drawing ----

    /// Text button; returns its width.
    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, c: &mut Canvas, t: &Theme, x: f32, cy: f32, label: &str, key: &str, on: bool, hit: Hit) -> f32 {
        let (f, kf) = (ui(t, t.fs_small, false), Font { family: t.font_num, size: t.fs_small - 1.0, weight: 400 });
        let kw = if key.is_empty() { 0.0 } else { c.measure(key, kf) + 8.0 };
        let w = c.measure(label, f) + kw + 24.0;
        let r = [x, cy - CHIP_H / 2.0, w, CHIP_H];
        if on {
            c.rrect(r[0], r[1], w, CHIP_H, CHIP_H / 2.0, t.accent);
        } else {
            if self.hover.as_ref() == Some(&hit) {
                c.rrect(r[0], r[1], w, CHIP_H, CHIP_H / 2.0, t.surface_hi);
            }
            c.border(r[0], r[1], w, CHIP_H, CHIP_H / 2.0, 1.0, t.line_strong);
        }
        let lw = c.text(x + 12.0, cy, label, f, if on { t.on_accent } else { t.text });
        if !key.is_empty() {
            c.text(x + 12.0 + lw + 8.0, cy, key, kf, if on { t.on_accent } else { t.faint });
        }
        self.hits.push(r, hit);
        w
    }

    fn head(&mut self, c: &mut Canvas, t: &Theme, w: f32) {
        let cy = HEAD_H / 2.0;
        let wide = w >= 640.0;
        let mut x = w - PAD;
        let kf = Font { family: t.font_num, size: t.fs_small - 1.0, weight: 400 };
        let f = ui(t, t.fs_small, false);
        for (label, key, on, hit) in [
            ("New chat", "ctrl+n", false, Hit::New),
            ("History", "ctrl+h", self.view == View::History, Hit::Show(View::History)),
        ] {
            let key = if wide { key } else { "" };
            let bw = c.measure(label, f) + 24.0 + if wide { c.measure(key, kf) + 8.0 } else { 0.0 };
            x -= bw;
            self.button(c, t, x, cy, label, key, on, hit);
            x -= 8.0;
        }
        // Who answers the next question.
        let (text, col, hit) = match (self.there, self.told.ready) {
            (false, _) => ("luneo isn't running, or the AI is switched off".to_string(), t.warn, None),
            (true, false) => (self.told.by.clone(), t.warn, Some(Hit::Setup)),
            (true, true) => (self.told.by.clone(), t.text, Some(Hit::Show(View::Models))),
        };
        c.rrect(PAD, cy - 4.0, 8.0, 8.0, 4.0, if self.told.ready && self.there { t.accent } else { t.warn });
        let text = fit(c, &text, f, x - PAD - 50.0);
        let tw = c.text(PAD + 18.0, cy, &text, f, col);
        if let Some(h) = hit {
            c.text(PAD + 24.0 + tw, cy, "\u{f0140}", icon(16.0), t.muted);
            self.hits.push([PAD - 8.0, cy - 16.0, tw + 56.0, 32.0], h);
        }
        c.rect(PAD, HEAD_H - 1.0, w - 2.0 * PAD, t.border.max(1.0), t.line);
    }

    /// Lays out what changed, and places all lines.
    fn lay(&mut self, c: &mut Canvas, t: &Theme, w: f32) {
        if self.laid_w != w {
            self.laid.clear();
            self.laid_w = w;
        }
        self.laid.resize(self.turns.len(), None);
        let (n, was) = (self.turns.len(), self.tall);
        self.lines.clear();
        let mut y = 8.0;
        for i in 0..n {
            let by = i == 0 || self.turns[i - 1].by != self.turns[i].by;
            let undo = i + 1 == n && self.told.undo && !self.told.busy;
            let turn = &self.turns[i];
            let undone = self.undone.as_ref().is_some_and(|(n, ask)| *n == i && *ask == turn.ask);
            let l = self.laid[i].get_or_insert_with(|| talk::lines(c, t, i, turn, by, undo, undone, &self.open, w));
            y += if i > 0 { TURN_GAP } else { 0.0 };
            let mut card = false;
            for l in l.iter() {
                // Room above and below the card.
                y += if l.card != card { 10.0 } else { 0.0 };
                card = l.card;
                self.lines.push((i, y, l.clone()));
                y += (l.font.size * 1.5).round() + if l.kind == Kind::Undo { 8.0 } else { 0.0 };
            }
        }
        self.tall = y + 12.0;
        // Read further up, the text stays where it is while more comes.
        if self.up > 0.0 && was > 0.0 {
            self.up += self.tall - was;
        }
    }

    fn talk(&mut self, c: &mut Canvas, t: &Theme, y: f32, h: f32, w: f32) {
        let tw = (w - 2.0 * PAD).min(TEXT_MAX);
        let x = ((w - tw) / 2.0).round();
        self.room = h;
        self.lay(c, t, tw);
        self.up = self.up.clamp(0.0, (self.tall - h).max(0.0));
        if self.turns.is_empty() {
            let s = match (self.there, self.told.ready, self.told.busy) {
                (false, ..) => "",
                (_, false, _) => "Setup → AI connects a provider: one on this computer or in your network, an API, or Claude Code",
                (.., true) => "…",
                _ => "Ask about the app below, or anything: luneo knows your desktop and can change it.",
            };
            let f = ui(t, t.fs_large, false);
            let lines = luneo_kit::textedit::wrap_by(s, tw, |s| c.measure(s, f));
            for (i, (a, b)) in lines.into_iter().enumerate() {
                c.text(x, y + 40.0 + i as f32 * f.size * 1.5, &s[a..b], f, t.muted);
            }
            return;
        }
        // Short: from the top. Long: the end is what counts.
        let top = if self.tall <= h { y } else { y + h - self.tall + self.up };
        let found = self.found();
        let current = found.get(self.hit % found.len().max(1)).copied();
        c.clip(0.0, y, w, h);
        let from = self.hits.len();
        let lh = |l: &Line| (l.font.size * 1.5).round();
        // The cards behind their lines.
        let mut i = 0;
        while i < self.lines.len() {
            if !self.lines[i].2.card {
                i += 1;
                continue;
            }
            let (a, turn) = (i, self.lines[i].0);
            while i < self.lines.len() && self.lines[i].2.card && self.lines[i].0 == turn {
                i += 1;
            }
            let last = &self.lines[i - 1];
            let extra = if last.2.kind == Kind::Undo { 8.0 } else { 0.0 };
            let (y0, y1) = (top + self.lines[a].1 - 6.0, top + last.1 + lh(&last.2) + extra + 4.0);
            if y1 > y && y0 < y + h {
                c.rrect(x, y0, tw, y1 - y0, t.radius.min(10.0), t.surface_2);
                c.rect(x, y0 + 8.0, 2.0, y1 - y0 - 16.0, t.accent.with_alpha(0.7));
            }
        }
        let pick = self.pick.map(|(a, b)| (a.min(b), a.max(b)));
        for (i, (_, ly, l)) in self.lines.iter().enumerate() {
            let (ly, lh) = (top + ly, lh(l));
            if ly + lh < y || ly > y + h {
                continue;
            }
            if pick.is_some_and(|(a, b)| (a..=b).contains(&i)) {
                c.rect(x + l.indent - 4.0, ly, tw - l.indent + 8.0, lh, t.accent.with_alpha(0.18));
            }
            if found.binary_search(&i).is_ok() {
                c.rrect(x + l.indent - 4.0, ly, tw - l.indent + 8.0, lh, 4.0, t.accent.with_alpha(if Some(i) == current { 0.30 } else { 0.12 }));
            }
            let cy = ly + lh / 2.0;
            if l.kind == Kind::Undo {
                let bw = c.measure(&l.text, l.font) + 24.0;
                let (bx, by) = (x + 16.0, ly + 1.0);
                if self.hover == Some(Hit::Line(i)) {
                    c.rrect(bx, by, bw, 26.0, 13.0, t.surface_hi);
                }
                c.border(bx, by, bw, 26.0, 13.0, 1.0, t.line_strong);
                c.text(bx + 12.0, by + 13.0, &l.text, l.font, l.color);
                c.text(bx + bw + 12.0, by + 13.0, "ctrl+z", Font { family: t.font_num, size: t.fs_small - 1.0, weight: 400 }, t.faint);
                self.hits.push([bx, by, bw, 26.0], Hit::Line(i));
                continue;
            }
            let color = if matches!(l.kind, Kind::Fold(_)) && self.hover == Some(Hit::Line(i)) { t.text } else { l.color };
            c.text(x + l.indent, cy, &l.text, l.font, color);
            self.hits.push([x - PAD, ly, tw + 2.0 * PAD, lh], Hit::Line(i));
        }
        self.hits.clip_since(from, [0.0, y, w, h]);
        c.unclip();
        if self.tall > h {
            let bar = (h * h / self.tall).max(30.0);
            let by = y + (h - bar) * (1.0 - self.up / (self.tall - h));
            c.rrect(w - 8.0, by, 4.0, bar, 2.0, t.line_strong);
        }
    }

    fn list(&mut self, c: &mut Canvas, t: &Theme, y: f32, h: f32, w: f32) {
        let rows = self.rows();
        let max = (rows.len() as f32 * ROW_H - h).max(0.0);
        if std::mem::take(&mut self.follow) {
            let top = self.sel as f32 * ROW_H;
            self.scroll = self.scroll.min(top).max(top + ROW_H - h);
        }
        self.scroll = self.scroll.clamp(0.0, max);
        c.clip(0.0, y, w, h);
        let from = self.hits.len();
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        for (i, k) in rows.iter().enumerate() {
            let ry = y + i as f32 * ROW_H - self.scroll;
            if ry + ROW_H < y || ry > y + h {
                continue;
            }
            let on = i == self.sel;
            let over = matches!(&self.hover, Some(Hit::Row(j) | Hit::Delete(j)) if *j == i);
            if on || over {
                c.rrect(PAD - 10.0, ry, w - 2.0 * PAD + 20.0, ROW_H - 4.0, t.radius.min(12.0), t.surface_hi);
            }
            self.hits.push([PAD - 10.0, ry, w - 2.0 * PAD + 20.0, ROW_H - 4.0], Hit::Row(i));
            let mid = ry + (ROW_H - 4.0) / 2.0;
            let (title, detail, here) = match self.view {
                View::Models => {
                    let m = &self.models[*k];
                    (m.model.clone(), m.provider.clone(), m.on)
                }
                _ => {
                    let Some(ch) = self.chats.as_ref().map(|c| &c[*k]) else { continue };
                    let n = format!("{} question{}", ch.turns, if ch.turns == 1 { "" } else { "s" });
                    (ch.title.clone(), format!("{}  ·  {}  ·  {n}", talk::ago(ch.updated, now()), ch.by), self.told.chat.as_ref() == Some(&ch.id))
                }
            };
            let room = w - 2.0 * PAD - 44.0;
            let title = fit(c, &title, bf, room - 60.0);
            let tw = c.text(PAD, mid - 9.0, &title, bf, t.text);
            if here {
                c.text(PAD + tw + 12.0, mid - 9.0, "now", sf, t.accent);
            }
            let detail = fit(c, &detail, sf, room);
            c.text(PAD, mid + 11.0, &detail, sf, t.muted);
            if self.view == View::History && (on || over) {
                let col = if self.hover == Some(Hit::Delete(i)) { t.warn } else { t.muted };
                centred(c, w - PAD - 8.0, mid, "\u{f0a7a}", icon(18.0), col);
                self.hits.push([w - PAD - 26.0, ry, 36.0, ROW_H - 4.0], Hit::Delete(i));
            }
        }
        self.hits.clip_since(from, [0.0, y, w, h]);
        c.unclip();
        if rows.is_empty() {
            let s = match self.view {
                _ if !self.filter.text().is_empty() => "Nothing fits",
                View::History if self.chats.is_none() => "…",
                View::History => "No conversation is stored",
                _ => "No model yet: Setup → AI adds a provider",
            };
            centred(c, w / 2.0, y + h * 0.4, s, bf, t.muted);
        }
    }

    /// A text field in its box.
    #[allow(clippy::too_many_arguments)]
    fn field(i: &mut Input, c: &mut Canvas, t: &Theme, r: [f32; 4], room: f32, focused: bool, hint: &str) {
        let [x, y, w, h] = r;
        c.rrect(x, y, w, h, t.radius.min(12.0), t.surface_2);
        c.border(x, y, w, h, t.radius.min(12.0), 1.0, if focused { t.line_strong } else { t.line });
        i.paint(c, t, ui(t, t.fs_body, false), x + 14.0, y + 12.0, w - 28.0 - room, focused, hint, t.text);
    }

    /// The chips over the field; returns whether there are any.
    fn chips(&mut self, c: &mut Canvas, t: &Theme, x: f32, cy: f32, w: f32) {
        let right = x + w;
        let mut x = x;
        if let Some([pw, ph]) = self.told.picture {
            x += self.button(c, t, x, cy, &format!("Picture {pw}×{ph}"), "×", true, Hit::Drop) + 8.0;
        }
        for (i, label, on) in self.told.chips.clone() {
            let f = ui(t, t.fs_small, false);
            let label = fit(c, &label, f, 180.0);
            if x + c.measure(&label, f) + 70.0 > right {
                break;
            }
            x += self.button(c, t, x, cy, &label, &format!("alt+{}", i + 1), on, Hit::Chip(i)) + 8.0;
        }
    }
}

impl luneo_kit::App for Ai {
    fn paint(&mut self, cx: &mut C, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        let on = cx.focused;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        self.head(c, &t, w);
        let foot = h - FOOT_H;
        let iw = (w - 2.0 * PAD).min(TEXT_MAX);
        let ix = ((w - iw) / 2.0).round();
        if self.view == View::Talk {
            let f = ui(&t, t.fs_body, false);
            let ih = self.ask.height(c, f, iw - 28.0 - 44.0).max(f.size * 1.4) + 24.0;
            let iy = foot - ih;
            let busy = self.told.busy;
            Self::field(&mut self.ask, c, &t, [ix, iy, iw, ih], 44.0, on && !self.finding, if busy { "Ask something else instead …" } else { "Ask luneo …" });
            self.hits.push([ix, iy, iw, ih], Hit::Input);
            let stop = busy && self.ask.text().trim().is_empty();
            let (glyph, hit) = if stop { ("\u{f04db}", Hit::Stop) } else { ("\u{f005d}", Hit::Send) };
            let (bx, by) = (ix + iw - 38.0, iy + ih - 38.0);
            let live = stop || !self.ask.text().trim().is_empty();
            c.rrect(bx, by, 30.0, 30.0, 15.0, if live { t.accent } else { t.surface_hi });
            centred(c, bx + 15.0, by + 15.0, glyph, icon(17.0), if live { t.on_accent } else { t.muted });
            self.hits.push([bx, by, 30.0, 30.0], hit);
            let mut bottom = iy - 10.0;
            if !self.told.chips.is_empty() || self.told.picture.is_some() {
                self.chips(c, &t, ix, bottom - CHIP_H / 2.0, iw);
                bottom -= CHIP_H + 10.0;
            }
            if let Some(what) = self.told.waits.clone() {
                let f = ui(&t, t.fs_body, true);
                c.rrect(ix, bottom - 36.0, iw, 36.0, t.radius.min(10.0), t.accent);
                let s = fit(c, &format!("Waits for your OK: {what}"), f, iw - 28.0);
                c.text(ix + 14.0, bottom - 18.0, &s, f, t.on_accent);
                bottom -= 46.0;
            }
            let mut top = HEAD_H;
            if self.finding {
                let n = self.found().len();
                Self::field(&mut self.find, c, &t, [ix, top + 8.0, iw, 42.0], 90.0, on, "Find in this conversation");
                let s = if self.find.text().is_empty() { String::new() } else if n == 0 { "nothing".into() } else { format!("{} of {n}", self.hit % n + 1) };
                let f = ui(&t, t.fs_small, false);
                let sw = c.measure(&s, f);
                c.text(ix + iw - 14.0 - sw, top + 29.0, &s, f, t.muted);
                top += 56.0;
            }
            self.talk(c, &t, top, bottom - top, w);
        } else {
            Self::field(&mut self.filter, c, &t, [PAD - 8.0, HEAD_H + 10.0, w - 2.0 * PAD + 16.0, 42.0], 0.0, on, if self.view == View::History { "Search your conversations" } else { "Which model answers" });
            self.list(c, &t, HEAD_H + 62.0, foot - HEAD_H - 66.0, w);
        }
        let sf = ui(&t, t.fs_small, false);
        let hint = match self.view {
            View::History => "enter goes on with it · del deletes it · esc back",
            View::Models => "enter uses it from now on · esc back",
            View::Talk if self.finding => "enter next · shift+enter previous · esc ends",
            View::Talk if self.pick.is_some() => "ctrl+c copies the marked lines · esc",
            View::Talk if self.told.busy => "working … · esc stops it",
            View::Talk => "enter asks · shift+enter new line · ctrl+c copies the answer · ctrl+f find",
        };
        let (s, col) = match &self.note {
            Some((n, true)) => (n.as_str(), t.warn),
            Some((n, false)) => (n.as_str(), t.accent),
            None => (hint, t.faint),
        };
        let s = fit(c, s, sf, if self.view == View::Talk { iw } else { w - 2.0 * PAD });
        c.text(if self.view == View::Talk { ix } else { PAD }, h - FOOT_H / 2.0, &s, sf, col);
    }

    fn key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        cx.redraw();
        let m = cx.mods;
        if m.ctrl && !m.alt {
            match e.keysym {
                Keysym::n | Keysym::N if !repeat => return self.new_chat(cx),
                Keysym::h | Keysym::H if !repeat => return self.show(cx, View::History),
                Keysym::m | Keysym::M if !repeat => return self.show(cx, View::Models),
                Keysym::f | Keysym::F if self.view == View::Talk => {
                    (self.finding, self.hit) = (true, 0);
                    return;
                }
                _ => {}
            }
        }
        if self.view != View::Talk {
            return self.list_key(cx, e, repeat);
        }
        if m.alt && !m.ctrl {
            let i = match e.keysym {
                Keysym::_1 | Keysym::KP_1 => 0,
                Keysym::_2 | Keysym::KP_2 => 1,
                Keysym::_3 | Keysym::KP_3 => 2,
                _ => return,
            };
            return link::tell(cx, json!({ "do": "chip", "i": i }));
        }
        let page = (self.room - 40.0).max(40.0);
        let empty = self.ask.text().is_empty();
        match e.keysym {
            Keysym::Page_Up => return self.up += page,
            Keysym::Page_Down => return self.up = (self.up - page).max(0.0),
            Keysym::Home if empty && !self.finding => return self.up = f32::MAX,
            Keysym::End if empty && !self.finding => return self.up = 0.0,
            Keysym::Escape => {
                if self.finding {
                    self.finding = false;
                } else if self.pick.is_some() || self.note.is_some() {
                    (self.pick, self.note) = (None, None);
                } else if self.told.busy && !repeat {
                    link::tell(cx, json!({ "do": "cancel" }));
                }
                return;
            }
            Keysym::Return | Keysym::KP_Enter if self.finding => return self.step_hit(m.shift),
            Keysym::Return | Keysym::KP_Enter if !m.shift => {
                if !repeat {
                    self.send(cx);
                }
                return;
            }
            Keysym::c | Keysym::C if m.ctrl && (self.pick.is_some() || self.ask.field.sel().is_none()) => return self.copy(cx),
            Keysym::z | Keysym::Z if m.ctrl && !m.shift && empty && self.told.undo && !self.told.busy => {
                if !repeat {
                    self.undo(cx);
                }
                return;
            }
            _ => {}
        }
        let i = if self.finding { &mut self.find } else { &mut self.ask };
        match i.key(e, m) {
            Edit::Changed if self.finding => {
                self.hit = 0;
                if let Some(l) = self.found().last().copied() {
                    self.hit = self.found().len() - 1;
                    self.reveal(l);
                }
            }
            Edit::Changed => (self.note, self.pick) = (None, None),
            Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
            Edit::Paste => cx.paste(),
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut C, p: Paste) {
        if let Paste::Text(s) = p {
            let line = s.lines().next().unwrap_or("").trim().to_string();
            match self.view {
                View::Talk if self.finding => self.find.insert(&line),
                View::Talk => self.ask.insert(&s),
                _ => {
                    self.filter.insert(&line);
                    self.select(0);
                }
            }
            cx.redraw();
        }
    }

    fn pointer(&mut self, cx: &mut C, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1.clone());
        match p {
            Pointer::Press { button: BTN_LEFT, clicks } => {
                match hit {
                    Some(Hit::Show(v)) => self.show(cx, v),
                    Some(Hit::New) => self.new_chat(cx),
                    Some(Hit::Setup) => link::tell(cx, json!({ "do": "setup" })),
                    Some(Hit::Chip(i)) => link::tell(cx, json!({ "do": "chip", "i": i })),
                    Some(Hit::Drop) => link::tell(cx, json!({ "do": "drop" })),
                    Some(Hit::Send) => self.send(cx),
                    Some(Hit::Stop) => link::tell(cx, json!({ "do": "cancel" })),
                    Some(Hit::Input) => {
                        self.finding = false;
                        self.ask.press(x, y, clicks, cx.mods.shift);
                    }
                    Some(Hit::Row(i)) => {
                        self.select(i as i64);
                        self.press(cx, i);
                    }
                    Some(Hit::Delete(i)) => self.delete(cx, i),
                    Some(Hit::Line(i)) => self.line(cx, i, clicks),
                    None => self.pick = None,
                }
            }
            Pointer::Release { button: BTN_LEFT } => {
                // A click alone marks nothing.
                if std::mem::take(&mut self.dragging) && self.pick.is_some_and(|(a, b)| a == b) {
                    self.pick = None;
                }
            }
            Pointer::Scroll { dy, .. } if dy != 0.0 => match self.view {
                View::Talk => self.up = (self.up - dy).clamp(0.0, (self.tall - self.room).max(0.0)),
                _ => self.scroll += dy,
            },
            Pointer::Leave => self.hover = None,
            Pointer::Move => {
                if self.dragging
                    && let (Some((a, _)), Some(Hit::Line(i))) = (self.pick, &hit)
                {
                    self.pick = Some((a, *i));
                    return cx.redraw();
                }
                let line = |i: usize| self.lines.get(i).is_some_and(|l| l.2.kind != Kind::Plain);
                cx.cursor(match &hit {
                    Some(Hit::Input) => Shape::Text,
                    Some(Hit::Line(i)) if !line(*i) => Shape::Text,
                    Some(_) => Shape::Pointer,
                    None => Shape::Default,
                });
                if self.hover == hit {
                    return;
                }
                self.hover = hit;
            }
            _ => return,
        }
        cx.redraw();
    }

    fn focus(&mut self, cx: &mut C, on: bool) {
        if on {
            theme(cx);
            self.look(cx);
        }
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1000, 760)
    }
}

impl Ai {
    /// A press on line `i` of the conversation.
    fn line(&mut self, cx: &mut C, i: usize, clicks: u32) {
        let Some((turn, _, l)) = self.lines.get(i) else { return };
        match l.kind {
            Kind::Undo => self.undo(cx),
            Kind::Fold(step) => {
                let key = (*turn, step);
                if !self.open.remove(&key) {
                    self.open.insert(key);
                }
                self.laid[key.0] = None;
                self.pick = None;
            }
            Kind::Plain => {
                self.pick = match self.pick {
                    Some((a, _)) if cx.mods.shift => Some((a, i)),
                    _ => Some((i, i)),
                };
                // A double click keeps the one line.
                self.dragging = clicks < 2 && !cx.mods.shift;
            }
        }
    }

    fn list_key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        let sel = self.sel as i64;
        let empty = self.filter.text().is_empty();
        match e.keysym {
            Keysym::Escape if !empty => {
                self.filter.set("");
                self.select(0);
            }
            Keysym::Escape => self.view = View::Talk,
            Keysym::Down => self.select(sel + 1),
            Keysym::Up => self.select(sel - 1),
            Keysym::Page_Down => self.select(sel + 8),
            Keysym::Page_Up => self.select(sel - 8),
            Keysym::Home if empty => self.select(0),
            Keysym::End if empty => self.select(i64::MAX),
            Keysym::Delete if empty => {
                if !repeat {
                    self.delete(cx, self.sel);
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                if !repeat {
                    self.press(cx, self.sel);
                }
            }
            _ => match self.filter.key(e, cx.mods) {
                Edit::Changed => self.select(0),
                Edit::Copy(s) | Edit::Cut(s) => {
                    cx.copy_text(s);
                    self.select(0);
                }
                Edit::Paste => cx.paste(),
                _ => {}
            },
        }
    }
}

/// luneod's theme; it may have changed.
fn theme(cx: &C) {
    cx.spawn(desk::theme, |a: &mut Ai, cx, t| {
        if let Some(t) = t {
            cx.theme = t.theme();
            a.laid.clear();
            cx.redraw();
        }
    });
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120) = (false, 120);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "-h" | "--help" => {
                println!("usage: luneo-ai [--theme T] [--override K=V]… [--scale120 N]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if !given {
        theme = desk::theme().unwrap_or_default();
    }
    let o = Options { app_id: "luneo-ai", title: "AI".into(), min_size: Some((420, 320)), theme: theme.theme(), scale120, image_budget: 4 << 20 };
    luneo_kit::run(o, |cx| {
        link::start(cx);
        Ok(Ai::new())
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-ai: {e}");
        std::process::exit(1);
    }
}
