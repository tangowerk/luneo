//! luneo-agents: the coding agents' sessions (who waits first), those that ended today, and a new session. Enter jumps into a
//! session's terminal; answers are given there. Everything shown comes from luneod (link.rs), which knows the terminals and
//! the test monitors; without this window nothing of it runs.
//!
//! `luneo-agents [--theme T] [--override K=V]… [--scale120 N]` · `--view N [--room WxH]` is the window of what an agent shows
//! (view.rs) · `--snapshot FILE WxH VIEW.json` writes one of its frames for checks

mod link;
mod model;
mod view;

use std::time::{Duration, Instant};

use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Paste, Pointer, ThemeArgs, desk};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use serde_json::Value;

use crate::model::{Act, Row, Session, State, clock, now_ms};

const PAD: f32 = 24.0;
const HEAD_H: f32 = 68.0;
const FOOT_H: f32 = 40.0;
const ROW_H: f32 = 52.0;
const GROUP_H: f32 = 34.0;
/// An agent's limits; the line of those without; from this share on a limit is red; older news are grey (seconds).
const LIMIT_H: f32 = 62.0;
const NONE_H: f32 = 24.0;
const HIGH: u8 = 85;
const STALE: i64 = 30 * 60;
/// Lower windows have no room for the limits.
const LIMITS_FROM: f32 = 400.0;
/// Below this width the list has the window for itself.
const WIDE: f32 = 760.0;
/// Key of the test monitor's picture; its largest size in pixels.
const PICTURE: u64 = 1;
const PICTURE_MAX: (u32, u32) = (1600, 1000);
/// Between two pictures, and between two looks at the clock ("for 3 min").
const EVERY: Duration = Duration::from_secs(1);
const CLOCK: Duration = Duration::from_secs(20);
const BTN_LEFT: u32 = 0x110;

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Row(usize),
    Find,
    Clear,
    /// Something to do with the selected session.
    Act(usize),
}

/// The picture of a test monitor.
#[derive(Default)]
struct Picture {
    of: String,
    size: Option<(u32, u32)>,
    /// Asked for since; a lost answer counts as one after a while.
    asked: Option<Instant>,
    /// Pixels it has room for.
    room: (u32, u32),
}

pub struct Agents {
    state: State,
    /// luneod answers.
    there: bool,
    find: Input,
    sel: usize,
    /// The row the selection is on: rows re-sort.
    on: String,
    /// The buttons have the keyboard: which one.
    act: Option<usize>,
    follow: bool,
    scroll: f32,
    max: f32,
    hits: Hits<Hit>,
    hover: Option<Hit>,
    note: Option<String>,
    picture: Picture,
}

type C = Cx<Agents>;

impl Agents {
    fn new() -> Agents {
        Agents {
            state: State::default(), there: false, find: Input::new(1), sel: 0, on: String::new(), act: None, follow: false, scroll: 0.0, max: 0.0,
            hits: Hits::default(), hover: None, note: None, picture: Picture::default(),
        }
    }

    fn rows(&self) -> Vec<Row> {
        self.state.rows(self.find.text())
    }

    /// What luneod says (None: it is gone).
    pub fn told(&mut self, cx: &mut C, v: Option<Value>) {
        self.there = v.is_some();
        self.state = v.and_then(|v| serde_json::from_value(v).map_err(|e| eprintln!("luneo-agents: {e}")).ok()).unwrap_or_default();
        let rows = self.rows();
        match rows.iter().position(|r| self.state.key(r) == self.on) {
            Some(i) => self.sel = i,
            None => {
                self.sel = self.sel.min(rows.len().saturating_sub(1));
                self.act = None;
            }
        }
        self.settle();
        cx.redraw();
    }

    /// Remembers the row the selection is on.
    fn settle(&mut self) {
        self.on = self.rows().get(self.sel).map(|r| self.state.key(r)).unwrap_or_default();
    }

    fn select(&mut self, i: i64) {
        let n = self.rows().len();
        self.sel = i.clamp(0, n.saturating_sub(1) as i64) as usize;
        (self.act, self.follow, self.note) = (None, true, None);
        self.settle();
    }

    fn edited(&mut self) {
        self.scroll = 0.0;
        self.select(0);
    }

    fn session(&self) -> Option<&Session> {
        match self.rows().get(self.sel)? {
            Row::Session(i) => self.state.sessions.get(*i),
            _ => None,
        }
    }

    fn run(&mut self, cx: &mut C, a: Act) {
        self.note = None;
        let (name, params) = a.call();
        link::act(cx, name, params);
    }

    fn press(&mut self, cx: &mut C, i: usize) {
        let rows = self.rows();
        let act = match rows.get(i) {
            Some(Row::Session(s)) => self.state.sessions.get(*s).and_then(|s| s.acts(&[]).into_iter().next()).map(|a| a.1),
            Some(Row::New { agent, folder }) => Some(Act::New(self.state.agents[*agent].agent.clone(), self.state.folders[*folder].clone())),
            _ => None,
        };
        if let Some(a) = act {
            self.run(cx, a);
        }
    }

    /// Asks for the next picture of the selected session's test monitor, once the last one is there and old enough.
    fn look(&mut self, cx: &mut C) {
        let want = self.session().and_then(|s| s.monitor.clone()).unwrap_or_default();
        if want != self.picture.of {
            if let Some((w, h)) = self.picture.size.take() {
                cx.drop_image((PICTURE, w, h));
            }
            self.picture = Picture { of: want.clone(), room: self.picture.room, ..Default::default() };
        }
        let (w, h) = self.picture.room;
        if want.is_empty() || w == 0 || self.picture.asked.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            return;
        }
        self.picture.asked = Some(Instant::now());
        let of = want.clone();
        cx.spawn(move || link::picture(&want, w, h), move |a: &mut Agents, cx, r| a.pictured(cx, &of, r));
    }

    fn pictured(&mut self, cx: &mut C, of: &str, r: Result<(u32, u32, Vec<u8>), String>) {
        if self.picture.of != of {
            return;
        }
        if let Ok((w, h, px)) = r {
            if let Some(old) = self.picture.size.filter(|o| *o != (w, h)) {
                cx.drop_image((PICTURE, old.0, old.1));
            }
            self.picture.size = cx.put_image((PICTURE, w, h), px).then_some((w, h));
            cx.redraw();
        }
        let of = of.to_string();
        cx.after(EVERY, move |a: &mut Agents, cx| {
            if a.picture.of == of {
                a.picture.asked = None;
                a.look(cx);
            }
        });
    }

    fn colour(t: &Theme, phase: &str) -> Rgba {
        match phase {
            "waiting" => t.warn,
            "working" => t.accent,
            "done" | "background" => Rgba(120, 190, 120, 255),
            _ => t.muted,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row(&mut self, c: &mut Canvas, t: &Theme, i: usize, r: &Row, y: f32, w: f32) {
        let on = i == self.sel;
        if on || self.hover == Some(Hit::Row(i)) {
            c.rrect(12.0, y, w - 24.0, ROW_H - 4.0, t.radius.min(12.0), t.surface_hi);
        }
        self.hits.push([12.0, y, w - 24.0, ROW_H - 4.0], Hit::Row(i));
        let (glyph, col, title, detail) = match r {
            Row::Session(i) => {
                let s = &self.state.sessions[*i];
                let glyph = match s.phase.as_str() {
                    "waiting" => "\u{f0026}",
                    "working" => "\u{f0954}",
                    "done" | "background" => "\u{f012c}",
                    _ => "\u{f0130}",
                };
                (glyph, Self::colour(t, &s.phase), s.title(), s.line(now_ms()))
            }
            Row::Ended(i) => {
                let e = &self.state.ended[*i];
                ("\u{f0e1e}", t.faint, format!("{}  ·  {}", e.project, e.label), format!("ended {}{}", clock(e.at), e.ran()))
            }
            Row::New { agent, folder } => {
                let (a, d) = (&self.state.agents[*agent], &self.state.folders[*folder]);
                ("\u{f0415}", t.muted, format!("New {} session in {}", a.label, model::project(d)), format!("opens your terminal there  ·  or type {} and a project", a.agent))
            }
        };
        let mid = y + (ROW_H - 4.0) / 2.0;
        centred(c, PAD + 12.0, mid, glyph, icon(18.0), col);
        let (bf, sf) = (ui(t, t.fs_body, on), ui(t, t.fs_small, false));
        let (x, right) = (PAD + 36.0, w - PAD);
        let title = fit(c, &title, bf, right - x);
        let detail = fit(c, &detail, sf, right - x);
        c.text(x, mid - 9.0, &title, bf, t.text);
        c.text(x, mid + 11.0, &detail, sf, if col == t.warn { t.warn } else { t.muted });
    }

    /// The subscription limits, one row per agent that tells them; returns where the rest begins.
    fn limits(&self, c: &mut Canvas, t: &Theme, mut y: f32, w: f32, h: f32) -> f32 {
        if h < LIMITS_FROM || !self.there || self.state.agents.is_empty() {
            return y;
        }
        let now = (now_ms() / 1000) as i64;
        let (bf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let (x, room) = (PAD, w - 2.0 * PAD);
        for l in &self.state.limits {
            c.rrect(x - 8.0, y, room + 16.0, LIMIT_H - 6.0, t.radius.min(10.0), t.surface_2);
            let mid = y + (LIMIT_H - 6.0) / 2.0;
            let name_w = (room * 0.24).clamp(90.0, 220.0);
            let models = self.state.models(&l.agent);
            let label = fit(c, &self.state.label(&l.agent), bf, name_w - 12.0);
            c.text(x + 4.0, if models.is_empty() { mid } else { mid - 9.0 }, &label, bf, t.text);
            let models = fit(c, &models, sf, name_w - 12.0);
            c.text(x + 4.0, mid + 10.0, &models, sf, t.muted);
            let cell = (room - name_w) / l.windows.len().max(1) as f32;
            let old = now - l.updated > STALE;
            for (i, win) in l.windows.iter().enumerate() {
                let (cx, cw) = (x + name_w + i as f32 * cell, cell - 20.0);
                let used = win.now(now);
                let s = used.map_or("–".to_string(), |p| format!("{p} %"));
                let sw = c.measure(&s, sf);
                c.text(cx, mid - 14.0, &win.name, sf, t.muted);
                c.text(cx + cw - sw, mid - 14.0, &s, sf, if used.is_none() || old { t.muted } else { t.text });
                c.rrect(cx, mid - 2.5, cw, 5.0, 2.5, t.surface_hi);
                if let Some(p) = used.filter(|p| *p > 0) {
                    let col = if old { t.faint } else if p >= HIGH { t.warn } else { t.accent };
                    c.rrect(cx, mid - 2.5, (cw * p as f32 / 100.0).max(5.0), 5.0, 2.5, col);
                }
                let mut s = win.resets(now);
                if old && used.is_some() {
                    s += &format!("  ·  as of {}", clock(l.updated.max(0) as u64 * 1000));
                }
                let s = fit(c, &s, sf, cw);
                c.text(cx, mid + 15.0, &s, sf, t.faint);
            }
            y += LIMIT_H;
        }
        let none = self.state.unlimited();
        if !none.is_empty() {
            let s = fit(c, &format!("{}: no limits reported", none.join(", ")), sf, room);
            c.text(x, y + NONE_H / 2.0 - 2.0, &s, sf, t.faint);
            y += NONE_H;
        }
        y
    }

    fn list(&mut self, c: &mut Canvas, t: &Theme, y: f32, bottom: f32, w: f32) {
        let rows = self.rows();
        let mut at = Vec::with_capacity(rows.len());
        let (mut end, mut last) = (0.0, String::new());
        for r in &rows {
            let g = self.state.group(r);
            let head = (g != last).then(|| g.clone());
            last = g;
            end += if head.is_some() { GROUP_H } else { 0.0 };
            at.push((end, head));
            end += ROW_H;
        }
        let h = bottom - y;
        self.max = (end - h).max(0.0);
        if std::mem::take(&mut self.follow)
            && let Some((top, head)) = at.get(self.sel)
        {
            let from = if head.is_some() { top - GROUP_H } else { *top };
            self.scroll = self.scroll.min(from).max(top + ROW_H - h);
        }
        self.scroll = self.scroll.clamp(0.0, self.max);
        c.clip(0.0, y, w, h);
        let from = self.hits.len();
        for (i, r) in rows.iter().enumerate() {
            let ry = y + at[i].0 - self.scroll;
            if ry + ROW_H < y || ry - GROUP_H > bottom {
                continue;
            }
            if let Some(g) = &at[i].1 {
                c.text(PAD, ry - GROUP_H / 2.0 + 2.0, g, ui(t, t.fs_small, false), t.muted);
            }
            self.row(c, t, i, r, ry, w);
        }
        self.hits.clip_since(from, [0.0, y, w, h]);
        c.unclip();
        if rows.is_empty() {
            let s = match (self.there, self.find.text().trim().is_empty()) {
                (false, _) => "luneo isn't running, or Agent sessions is switched off",
                (true, true) => "No agent session runs, and no coding agent is installed",
                (true, false) => "Nothing fits",
            };
            let f = ui(t, t.fs_body, false);
            let s = fit(c, s, f, w - 2.0 * PAD);
            centred(c, w / 2.0, y + h * 0.4, &s, f, t.muted);
        }
    }

    /// What there is to do with the selected session, as buttons; returns their height.
    fn buttons(&mut self, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32) -> f32 {
        let Some(s) = self.session() else { return 0.0 };
        let acts = s.acts(&self.state.agents);
        let f = ui(t, t.fs_small, false);
        let (mut bx, mut by) = (x, y);
        for (i, (label, _)) in acts.iter().enumerate() {
            let bw = c.measure(label, f) + 28.0;
            if bx > x && bx + bw > x + w {
                (bx, by) = (x, by + 38.0);
            }
            let (on, hit) = (self.act == Some(i), Hit::Act(i));
            if on || self.hover == Some(hit.clone()) {
                c.rrect(bx, by, bw, 30.0, 15.0, if on { t.accent } else { t.surface_hi });
            }
            if !on {
                c.border(bx, by, bw, 30.0, 15.0, 1.0, t.line_strong);
            }
            c.text(bx + 14.0, by + 15.0, label, f, if on { t.on_accent } else { t.text });
            self.hits.push([bx, by, bw, 30.0], hit);
            bx += bw + 8.0;
        }
        by - y + 30.0
    }

    /// The selected row told in full, right of the list.
    fn pane(&mut self, cx: &mut C, c: &mut Canvas, t: &Theme, r: [f32; 4]) {
        let [x, y, w, h] = r;
        let Some(row) = self.rows().get(self.sel).cloned() else { return };
        let bottom = y + h;
        let (tf, bf, sf) = (ui(t, t.fs_large, true), ui(t, t.fs_body, false), ui(t, t.fs_small, false));
        let (title, facts, step, last) = match &row {
            Row::Session(i) => {
                let s = &self.state.sessions[*i];
                (s.title(), s.facts(now_ms()), s.step(), s.last.clone())
            }
            Row::Ended(i) => {
                let e = &self.state.ended[*i];
                (format!("{}  ·  {}", e.project, e.label), vec![("Ended".to_string(), format!("{}{}", clock(e.at), e.ran())), ("Folder".into(), e.dir.clone())], None, e.last.clone())
            }
            Row::New { agent, folder } => {
                let l = &self.state.agents[*agent].label;
                (format!("New {l} session"), vec![("Folder".to_string(), self.state.folders[*folder].clone())], None, String::new())
            }
        };
        c.clip(x, y, w, h);
        let from = self.hits.len();
        let mut cy = y + 18.0;
        let s = fit(c, &title, tf, w);
        c.text(x, cy, &s, tf, t.text);
        cy += 26.0;
        // The test monitor: a click opens the live mirror.
        self.picture.room = (0, 0);
        if let Row::Session(i) = &row
            && self.state.sessions[*i].monitor.is_some()
        {
            let k = cx.scale();
            let (rw, rh) = (w, (h * 0.42).max(80.0));
            self.picture.room = (((rw * k) as u32).min(PICTURE_MAX.0), ((rh * k) as u32).min(PICTURE_MAX.1));
            let (pw, ph) = self.picture.size.map_or((rw.min(rh * 1.6), rh.min(rw / 1.6)), |(pw, ph)| (pw as f32 / k, ph as f32 / k));
            c.rrect(x, cy, pw, ph, 6.0, t.surface_2);
            if let Some(px) = self.picture.size {
                c.image_scaled(x, cy, pw, ph, 6.0, PICTURE, px);
            }
            c.border(x, cy, pw, ph, 6.0, 1.0, t.line_strong);
            let at = self.state.sessions[*i].acts(&self.state.agents).iter().position(|a| matches!(a.1, Act::Mirror(_)));
            if let Some(at) = at {
                self.hits.push([x, cy, pw, ph], Hit::Act(at));
            }
            cy += ph + 14.0;
        }
        // What it shows the user.
        if let Row::Session(i) = &row
            && let Some(v) = self.state.sessions[*i].view.clone()
        {
            let ch = 76.0;
            c.rrect(x, cy, w, ch, t.radius.min(10.0), t.surface_2);
            c.border(x, cy, w, ch, t.radius.min(10.0), 1.0, t.warn);
            let mut tx = x + 14.0;
            if let Some(p) = v.image.as_deref().map(std::path::Path::new).filter(|p| p.is_file()) {
                c.image(x + 8.0, cy + 8.0, 96.0, ch - 16.0, 6.0, cx.images.file_fit(p, luneo_kit::images::Fit::Cover));
                tx = x + 116.0;
            }
            let title = fit(c, &v.title, bf, x + w - 14.0 - tx);
            c.text(tx, cy + ch / 2.0 - 10.0, &title, bf, t.text);
            c.text(tx, cy + ch / 2.0 + 11.0, &format!("{} · not answered yet", v.questions), sf, t.muted);
            // A click opens it.
            self.hits.push([x, cy, w, ch], Hit::Act(0));
            cy += ch + 14.0;
        }
        let bh = self.buttons(c, t, x, cy, w);
        cy += if bh > 0.0 { bh + 24.0 } else { 6.0 };
        let name_w = facts.iter().map(|f| c.measure(&f.0, sf)).fold(0.0, f32::max) + 18.0;
        for (k, v) in &facts {
            c.text(x, cy, k, sf, t.faint);
            let v = fit(c, v, sf, w - name_w);
            c.text(x + name_w, cy, &v, sf, t.text);
            cy += 21.0;
        }
        if let Some((what, does)) = step {
            cy += 12.0;
            c.text(x, cy, what, sf, if what == "Asks" { t.warn } else { t.faint });
            cy += 22.0;
            cy = self.text(c, &does, bf, t.text, [x, cy, w, bottom]);
        }
        if !last.is_empty() {
            cy += 12.0;
            c.text(x, cy, "Last said", sf, t.faint);
            cy += 22.0;
            self.text(c, &last, bf, t.muted, [x, cy, w, bottom]);
        }
        self.hits.clip_since(from, r);
        c.unclip();
    }

    /// Wrapped text from `y` on, ending with "…" where the room (`r` = x, y, width, bottom) does; returns where it ended.
    fn text(&self, c: &mut Canvas, s: &str, f: luneo_render::Font, col: Rgba, r: [f32; 4]) -> f32 {
        let [x, mut y, w, bottom] = r;
        let lh = (f.size * 1.5).round();
        let lines = model::wrap(s, w, |s| c.measure(s, f));
        for (i, l) in lines.iter().enumerate() {
            let more = i + 1 < lines.len();
            if more && y + 2.0 * lh > bottom {
                let l = fit(c, &format!("{l} …"), f, w);
                c.text(x, y, &l, f, col);
                return y + lh;
            }
            c.text(x, y, l, f, col);
            y += lh;
        }
        y
    }
}

impl luneo_kit::App for Agents {
    fn prepare(&mut self, cx: &mut C) {
        self.look(cx);
    }

    fn paint(&mut self, cx: &mut C, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        let on = cx.focused;
        c.rrect(PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0, t.radius.min(12.0), t.surface_2);
        c.border(PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0, t.radius.min(12.0), 1.0, if on { t.line_strong } else { t.line });
        c.text(PAD + 4.0, 33.0, "\u{f0349}", icon(17.0), t.muted);
        self.hits.push([PAD - 8.0, 12.0, w - 2.0 * PAD + 16.0, 42.0], Hit::Find);
        let f = ui(&t, t.fs_body, false);
        self.find.paint(c, &t, f, PAD + 34.0, 33.0 - f.size * 0.7, w - 2.0 * PAD - 70.0, on && self.act.is_none(), "Filter, or an agent and a project for a new session", t.text);
        if !self.find.text().is_empty() {
            centred(c, w - PAD - 10.0, 33.0, "\u{f0156}", icon(15.0), t.muted);
            self.hits.push([w - PAD - 28.0, 14.0, 36.0, 38.0], Hit::Clear);
        }
        let bottom = h - FOOT_H;
        let had = self.picture.room;
        let top = self.limits(c, &t, HEAD_H, w, h);
        if w >= WIDE {
            let lw = (w * 0.44).round();
            self.list(c, &t, top, bottom, lw);
            c.rect(lw, top, t.border.max(1.0), bottom - top - 8.0, t.line);
            self.pane(cx, c, &t, [lw + PAD, top, w - lw - 2.0 * PAD, bottom - top - 8.0]);
        } else {
            self.picture.room = (0, 0);
            self.list(c, &t, top, bottom, w);
        }
        // Room for a picture that wasn't there when this frame was prepared.
        if had.0 == 0 && self.picture.room.0 > 0 {
            cx.after(Duration::from_millis(1), |a: &mut Agents, cx| a.look(cx));
        }
        c.rect(PAD, bottom, w - 2.0 * PAD, t.border.max(1.0), t.line);
        let sf = ui(&t, t.fs_small, false);
        let (s, col) = match &self.note {
            Some(n) => (n.as_str(), t.warn),
            None if self.act.is_some() => ("enter do it · ←→ choose · esc back to the list", t.faint),
            None if self.session().is_some_and(|s| s.view.is_some()) => ("enter opens what it shows you · tab: dismiss it, jump in and more · type to filter", t.faint),
            None if self.session().is_some() && w >= WIDE => ("enter jumps in · tab: test monitor, folder, a new session there · type to filter", t.faint),
            None => ("enter jumps in or opens · type to filter", t.faint),
        };
        let s = fit(c, s, sf, w - 2.0 * PAD);
        c.text(PAD, h - FOOT_H / 2.0, &s, sf, col);
    }

    fn key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        cx.redraw();
        let wide = cx.size().0 >= WIDE;
        let acts = self.session().filter(|_| wide).map(|s| s.acts(&self.state.agents)).unwrap_or_default();
        if let Some(i) = self.act.filter(|i| *i < acts.len()) {
            let n = acts.len();
            match e.keysym {
                Keysym::Left | Keysym::ISO_Left_Tab => return self.act = Some((i + n - 1) % n),
                Keysym::Right | Keysym::Tab => return self.act = Some((i + 1) % n),
                Keysym::Escape => return self.act = None,
                Keysym::Return | Keysym::KP_Enter if !repeat => return self.run(cx, acts[i].1.clone()),
                Keysym::Return | Keysym::KP_Enter => return,
                _ => self.act = None,
            }
        }
        let sel = self.sel as i64;
        let empty = self.find.text().is_empty();
        match e.keysym {
            Keysym::Down => self.select(sel + 1),
            Keysym::Up => self.select(sel - 1),
            Keysym::Page_Down => self.select(sel + 8),
            Keysym::Page_Up => self.select(sel - 8),
            Keysym::Home if empty => self.select(0),
            Keysym::End if empty => self.select(i64::MAX),
            // The first one is what Enter does anyway.
            Keysym::Tab if acts.len() > 1 => self.act = Some(1),
            Keysym::Tab | Keysym::ISO_Left_Tab => {}
            Keysym::Escape => {
                self.find.set("");
                self.edited();
            }
            Keysym::Return | Keysym::KP_Enter => {
                if !repeat {
                    self.press(cx, self.sel);
                }
            }
            _ => match self.find.key(e, cx.mods) {
                Edit::Changed => self.edited(),
                Edit::Copy(s) => cx.copy_text(s),
                Edit::Cut(s) => {
                    cx.copy_text(s);
                    self.edited();
                }
                Edit::Paste => cx.paste(),
                _ => {}
            },
        }
    }

    fn pasted(&mut self, cx: &mut C, p: Paste) {
        if let Paste::Text(s) = p {
            self.find.insert(s.lines().next().unwrap_or("").trim());
            self.edited();
            cx.redraw();
        }
    }

    fn pointer(&mut self, cx: &mut C, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1.clone());
        match p {
            Pointer::Press { button: BTN_LEFT, clicks } => match hit {
                // The first click selects, the next one opens.
                Some(Hit::Row(i)) if i == self.sel => self.press(cx, i),
                Some(Hit::Row(i)) => self.select(i as i64),
                Some(Hit::Act(i)) => {
                    let act = self.session().and_then(|s| s.acts(&self.state.agents).get(i).cloned());
                    if let Some((_, a)) = act {
                        self.run(cx, a);
                    }
                }
                Some(Hit::Find) => {
                    self.act = None;
                    self.find.press(x, y, clicks, cx.mods.shift);
                }
                Some(Hit::Clear) => {
                    self.find.set("");
                    self.edited();
                }
                None => {}
            },
            Pointer::Scroll { dy, .. } if dy != 0.0 => self.scroll = (self.scroll + dy).clamp(0.0, self.max),
            Pointer::Leave => self.hover = None,
            Pointer::Move => {
                cx.cursor(match hit {
                    Some(Hit::Find) => Shape::Text,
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

    fn focus(&mut self, cx: &mut C, _: bool) {
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (1100, 720)
    }
}

/// "for 3 min" goes on without news.
fn tick(cx: &C) {
    cx.after(CLOCK, |_: &mut Agents, cx| {
        cx.redraw();
        tick(cx);
    });
}

/// "1280x800"
fn size(s: &str) -> Option<(u32, u32)> {
    let (w, h) = s.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120) = (false, 120);
    let (mut view, mut room, mut unasked, mut shot) = (None, (1280, 800), false, None);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "--view" => view = Some(args.next().and_then(|s| s.parse().ok()).ok_or("--view needs a number")?),
            "--unasked" => unasked = true,
            "--room" => room = args.next().and_then(|s| size(&s)).ok_or("--room needs WxH")?,
            "--snapshot" => {
                let mut next = || args.next().ok_or("--snapshot needs FILE WxH VIEW.json");
                let (out, wh, file) = (next()?, next()?, next()?);
                shot = Some((out, size(&wh).ok_or("--snapshot needs FILE WxH VIEW.json")?, file));
            }
            "-h" | "--help" => {
                println!("usage: luneo-agents [--theme T] [--override K=V]… [--scale120 N] [--view N [--room WxH] [--unasked]]");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if !given {
        theme = desk::theme().unwrap_or_default();
    }
    if let Some((out, size, file)) = shot {
        return view::snapshot(&file, size, theme, &out);
    }
    if let Some(id) = view {
        return view::run(id, room, unasked, theme, scale120);
    }
    let o = Options { app_id: "luneo-agents", title: "Agents".into(), min_size: Some((420, 320)), theme: theme.theme(), scale120, image_budget: 16 << 20 };
    luneo_kit::run(o, |cx| {
        link::start(cx);
        tick(cx);
        Ok(Agents::new())
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-agents: {e}");
        std::process::exit(1);
    }
}
