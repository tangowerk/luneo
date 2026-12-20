//! The start page (B-208 step 1, mockups/startpage-chat): a masthead, a filmstrip of the apps
//! (small pictures with their place numbers), then one centred column: the lead (what needs you,
//! else the greeting with one sentence), the notifications, the input at the bottom. What the
//! frame already shows is gone (agents: its dots and the Agents app; music; the status chips;
//! power and the switches: its Power chip). While typing, the results take the column.
//!
//! The lead is the agent session that has waited longest for the user (B-189: luneo accompanies,
//! it doesn't answer): what it wants, its last words, its terminal's picture and "Jump in". It
//! stays the lead while it waits, a newer one shows as "+1 waiting" under it (the headline never
//! jumps while it is read).

use luneo_render::{Canvas, Font, Rgba};

use super::{Geo, View, block, card_box, hits_extend, hover_overlay};
use crate::app::App;
use crate::overview::Target;
use crate::palette::{self, Area, Palette};
use crate::panel::{self, Hit, Hits};

/// The centre column's widest (narrow screens: less).
const COL_W: f32 = 980.0;
const COL_W_SMALL: f32 = 900.0;
/// A filmstrip picture's width (narrow screens: less) and its caption.
const STRIP_W: f32 = 220.0;
const STRIP_W_SMALL: f32 = 170.0;
const STRIP_CAP: f32 = 30.0;
/// The input line at the bottom and the hint line under it.
const INPUT_H: f32 = 56.0;
const HINT_H: f32 = 26.0;
const TILE_GAP: f32 = 18.0;
/// Under a picture: the place number and the name.
const CAPTION_H: f32 = 46.0;

/// A session that waits: its pid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeadKey {
    Agent(i64),
}

struct Lead {
    key: LeadKey,
    who: String,
    /// The rest of the headline ("wants to run cargo test").
    what: String,
    /// What exactly (the command, the file, the last text), mono under the headline.
    exact: String,
    since: u64,
    buttons: Vec<(String, Hit)>,
    /// The agent's name ("Claude Code").
    agent: &'static str,
}

fn now_ms() -> u64 {
    crate::journal::now_ms()
}

fn ago(ms: u64) -> String {
    let s = now_ms().saturating_sub(ms) / 1000;
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        _ => format!("{} h", s / 3600),
    }
}

/// "wants to run cargo test" from a permission question's tool and target.
fn wants(tool: &str, target: &str, exact: &str) -> String {
    // The first words, up to a shell operator (`>`, `|`, `&&` …).
    let short = |s: &str, n: usize| {
        s.split_whitespace().take_while(|w| !w.starts_with(['>', '<', '|', '&', ';']) && !w.starts_with("2>")).take(n).collect::<Vec<_>>().join(" ")
    };
    let file = |s: &str| {
        let p: Vec<&str> = s.rsplit('/').take(2).collect();
        p.into_iter().rev().collect::<Vec<_>>().join("/")
    };
    match tool {
        // Claude Code's tools, agy's (B-189 step 3) and opencode's (step 2).
        "Bash" | "run_command" | "shell" | "bash" => format!("wants to run {}", short(if exact.is_empty() { target } else { exact }, 3)),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" | "write_to_file" | "replace_file_content" | "multi_replace_file_content" | "edit" | "write"
        | "patch" => {
            format!("wants to edit {}", file(target))
        }
        "Read" | "view_file" | "read" => format!("wants to read {}", file(target)),
        "read_url_content" | "search_web" | "webfetch" | "websearch" => format!("wants to look up {}", short(target, 3)),
        "WebFetch" | "WebSearch" => format!("wants to look up {}", short(target, 3)),
        t if t.starts_with("mcp__") => format!("wants to use {}", t.rsplit("__").next().unwrap_or(t)),
        t if target.is_empty() => format!("wants to use {t}"),
        t => format!("wants to use {t} on {}", short(target, 3)),
    }
}

/// The sessions that wait for the user, oldest first.
fn waiting(app: &App) -> Vec<Lead> {
    let mut out = Vec::new();
    for s in &app.core.agents.list {
        if s.phase != crate::agents::Phase::NeedsYou {
            continue;
        }
        // What it waits for: the tool call it holds (Claude Code asks before running it).
        let what = match &s.detail.activity {
            Some((tool, target)) => wants(tool, target, ""),
            None => "is waiting for you".into(),
        };
        let buttons = crate::agents::buttons(app, s).into_iter().map(|b| (b.label().to_string(), Hit::AgentBtn(s.pid, b))).collect();
        let exact = match &s.detail.activity {
            Some((_, target)) if !target.is_empty() => format!("{target}\n\n{}", s.detail.last),
            _ => s.detail.last.clone(),
        };
        out.push(Lead { key: LeadKey::Agent(s.pid), who: crate::agents::project_of(s).to_string(), what, exact, since: s.since, buttons, agent: s.agent.label() });
    }
    out.sort_by_key(|l| l.since);
    out
}

/// The lead: the one shown last time while it still waits, else the oldest.
fn pick(app: &App, list: &mut Vec<Lead>) -> Option<Lead> {
    let keep = app.ui.front_lead.get();
    let i = keep.and_then(|k| list.iter().position(|l| l.key == k)).unwrap_or(0);
    if list.is_empty() {
        app.ui.front_lead.set(None);
        return None;
    }
    let l = list.remove(i);
    app.ui.front_lead.set(Some(l.key));
    Some(l)
}

fn light(t: &crate::theme::Theme, size: f32) -> Font {
    Font { weight: 300, ..panel::ui(t, size, false) }
}

fn thin(t: &crate::theme::Theme, size: f32) -> Font {
    Font { weight: 200, ..panel::ui(t, size, false) }
}

fn greeting() -> &'static str {
    let h: u32 = crate::saver::clock_text().0.split(':').next().and_then(|h| h.parse().ok()).unwrap_or(12);
    match h {
        5..12 => "Good morning",
        12..18 => "Good afternoon",
        18..23 => "Good evening",
        _ => "Good night",
    }
}

/// The calm lead's sentence: what has no picture on the page.
fn sentence(app: &App, v: &View) -> String {
    let mut s = vec!["Nothing needs you.".to_string()];
    let working: Vec<&crate::agents::Session> = app.core.agents.list.iter().filter(|a| a.phase == crate::agents::Phase::Working).collect();
    match working[..] {
        [] => {}
        [one] => s.push(format!("{} in {} has been at work for {}.", one.agent.label(), crate::agents::project_of(one), ago(one.since))),
        _ => s.push(format!("{} agents are at work.", working.len())),
    }
    let done = app.core.agents.list.iter().filter(|a| a.phase == crate::agents::Phase::Done).count();
    if done > 0 {
        s.push(if done == 1 { "One session is done.".into() } else { format!("{done} sessions are done.") });
    }
    if let Some(m) = v.ru.media.as_ref().filter(|m| m.playing && !m.title.is_empty()) {
        if m.artist.is_empty() {
            s.push(format!("Playing {}.", m.title));
        } else {
            s.push(format!("Playing {} by {}.", m.title, m.artist));
        }
    }
    match crate::ui::feed_len(app) {
        0 => {}
        1 => s.push("One notification came in.".into()),
        n => s.push(format!("{n} notifications came in.")),
    }
    s.join(" ")
}

/// The front page. `start` is the canvas mark of the card (for its box).
#[allow(clippy::too_many_arguments)]
pub(super) fn paint(c: &mut Canvas, t: &crate::theme::Theme, g: &Geo, p: &Palette, v: &View, app: &App, start: usize, ai: Option<&palette::AiView>) -> Hits {
    let mut hits = Hits::default();
    let small = g.w < 1500.0;
    let pad = if small { 24.0 } else { (g.w * 0.035).clamp(32.0, 110.0) };
    let (x0, x1) = (g.x + pad, g.x + g.w - pad);
    let cw = (x1 - x0).min(if small { COL_W_SMALL } else { COL_W });
    let cx = g.x + ((g.w - cw) / 2.0).max(pad);
    let area = p.area;
    let mut waits = waiting(app);
    let dash = palette::dashboard(app, p);
    let lead = if dash { pick(app, &mut waits) } else { None };
    let running = app.core.agents.list.iter().filter(|a| a.phase == crate::agents::Phase::Working).count();

    // Masthead: date, the counts; a hairline to the right edge.
    let mf = panel::num(t, t.fs_small, false);
    let my = g.y + pad * 0.7 + 8.0;
    let date = crate::saver::clock_text().1.to_uppercase();
    let mut mx = x0 + c.text(x0, my, &date, mf, t.muted);
    let need_n = lead.iter().count() + waits.len();
    let mut part = |c: &mut Canvas, s: &str, col: Rgba| {
        mx += c.text(mx, my, "  ·  ", mf, t.faint);
        mx += c.text(mx, my, s, mf, col);
    };
    if need_n > 0 && dash {
        part(c, &format!("{need_n} NEED{} YOU", if need_n == 1 { "S" } else { "" }), t.accent);
    }
    if running > 0 {
        part(c, &format!("{running} UNDER WAY"), t.muted);
    }
    part(c, &format!("{} OPEN", app.ui.ov.ov.run.len()), t.muted);
    if mx + 24.0 < x1 {
        c.rect(mx + 20.0, my, x1 - mx - 20.0, 1.0, t.line);
    }

    // The conversation (B-208 step 3): with an empty field it fills the column under the strip,
    // the field at the bottom; while a follow-up is typed with "Ask" chosen it stays, a slim row
    // of hits above the field (↓ chooses a hit and the full list takes the column).
    let chat = crate::ai::has_chat(app);
    let chat_view = chat && palette::chat_page(app, p);
    let hits_row = if chat && !dash && !chat_view { palette::slim_hits(p) } else { None };
    let slim = hits_row.is_some();
    let top = my + 30.0;
    let foot = g.y + g.h - pad * 0.5;
    if dash {
        // Idle: the strip, the lead or the greeting, the field right under it (the page's middle),
        // the notifications below.
        let wsel = if area == Area::Ws { app.ui.ov.sel.as_ref() } else { None };
        let mut y = strip(c, t, app, wsel, x0, top, x1 - x0, small, &mut hits) + 36.0;
        let room = foot - y - INPUT_H - HINT_H;
        match &lead {
            Some(l) => {
                let lh = (room * 0.55).min(460.0).round();
                paint_lead(c, t, app, l, waits.first(), cx, y, cw, lh, small, &mut hits);
                y += lh + 20.0;
            }
            None => y = calm(c, t, app, v, cx, y, cw, small) + 28.0,
        }
        input(c, t, app, p, ai, cx, y, cw, &mut hits);
        y += INPUT_H + HINT_H + 18.0;
        notifications(c, t, app, v, p, cx, y, cw, foot - y, &mut hits);
    } else if chat_view || slim {
        let iy = foot - HINT_H - INPUT_H;
        input(c, t, app, p, ai, cx, iy, cw, &mut hits);
        app.ui.feed_rect.set([0.0; 4]);
        let wsel = if area == Area::Ws { app.ui.ov.sel.as_ref() } else { None };
        let mut y = strip(c, t, app, wsel, x0, top, x1 - x0, small, &mut hits) + 24.0;
        y = chat_head(c, t, app, cx, y, cw, &mut hits) + 6.0;
        let mut bottom = iy - 16.0;
        if slim {
            bottom = slim_row(c, t, hits_row.as_deref().unwrap_or(&[]), cx, bottom, cw, &mut hits) - 10.0;
        }
        if chat_view && let Some(since) = p.brief {
            bottom = brief(c, t, app, v, since, cx, bottom, cw) - 14.0;
        }
        let model = if slim { palette::chat_model(app) } else { None };
        if let Some(v) = ai.or(model.as_ref()) {
            palette::paint_main(c, t, p, Some(v), cx, y, cw, bottom - y, &mut hits);
        }
    } else {
        // Typing: the results take the column, the field at the bottom.
        let iy = foot - HINT_H - INPUT_H;
        input(c, t, app, p, ai, cx, iy, cw, &mut hits);
        let bottom = iy - 24.0;
        block(c, t, cx, top, cw, bottom - top);
        palette::paint_main(c, t, p, ai, cx, top, cw, bottom - top, &mut hits);
    }
    hover_overlay(c, t, app, &hits);
    card_box(c, t, g, start, &mut hits);
    panel::leave(c);
    hits
}

/// The greeting and the sentence; returns the y under them.
#[allow(clippy::too_many_arguments)]
fn calm(c: &mut Canvas, t: &crate::theme::Theme, app: &App, v: &View, x: f32, y: f32, w: f32, small: bool) -> f32 {
    let size = if small { 48.0 } else { (w * 0.06).clamp(52.0, 72.0) };
    let hf = thin(t, size);
    let hello = greeting();
    let gw = c.text(x, y + size * 0.62, hello, hf, t.text);
    let dot = Font { weight: 300, ..hf };
    c.text(x + gw, y + size * 0.62, ".", dot, t.accent);
    let pf = light(t, if small { 18.0 } else { 21.0 });
    let line_h = pf.size * 1.5;
    let text = sentence(app, v);
    // Wide: the sentence beside the greeting; else under it.
    let side_x = x + gw + c.measure(".", dot) + 48.0;
    let side_w = x + w - side_x;
    if !small && side_w > 520.0 {
        let lines = palette::wrap(c, &text, pf, side_w.min(1100.0));
        let n = lines.len().min(3);
        let ty = y + size * 0.62 - (n as f32 * line_h) / 2.0 + line_h / 2.0;
        for (i, l) in lines.iter().take(3).enumerate() {
            c.text(side_x, ty + i as f32 * line_h, l, pf, t.muted);
        }
        y + size * 1.15
    } else {
        let lines = palette::wrap(c, &text, pf, w.min(1100.0));
        let mut ly = y + size * 1.2 + line_h / 2.0;
        for l in lines.iter().take(3) {
            c.text(x, ly, l, pf, t.muted);
            ly += line_h;
        }
        ly
    }
}

/// The lead: kicker, headline, what exactly, buttons, "+1 waiting"; its picture on the right.
#[allow(clippy::too_many_arguments)]
fn paint_lead(c: &mut Canvas, t: &crate::theme::Theme, app: &App, l: &Lead, next: Option<&Lead>, x: f32, y: f32, w: f32, h: f32, small: bool, hits: &mut Hits) {
    // Its picture: the session's terminal (a click jumps in).
    let pic = match l.key {
        LeadKey::Agent(pid) => app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| {
            let w = s.window.as_deref()?;
            let r = app.ui.ov.ov.run.iter().find(|r| r.address == w)?;
            Some((r.snap, None::<(u32, u32)>, Hit::Agent(pid), format!("{} · {}", r.name, s.dir), "click to jump in"))
        }),
    };
    // Without a picture (or no room for one) the text takes the width.
    let pic = pic.filter(|_| h - CAPTION_H >= 120.0 && w * 0.45 >= 200.0);
    let tw = if pic.is_none() { w.min(1300.0) } else if small { w * 0.55 } else { w * 0.48 };
    let (px, pw) = (x + tw + 36.0, w - tw - 36.0);
    // Kicker.
    let kf = panel::num(t, t.fs_small, false);
    let kc = t.warn;
    c.rrect(x, y + 5.0, 8.0, 8.0, 4.0, kc);
    c.text(x + 16.0, y + 9.0, &format!("{}  ·  WAITING FOR YOU  ·  {}", l.agent.to_uppercase(), ago(l.since)), kf, kc);
    // Headline: the name in the accent, the rest in the text colour (wrapped, at most 3 lines).
    let size = if small { 34.0 } else { (w * 0.03).clamp(36.0, 76.0) };
    let hf = light(t, size);
    let line_h = size * 1.12;
    let end = if l.what.ends_with(['?', '.', '!']) { "" } else { "." };
    let full = format!("{} {}{end}", l.who, l.what);
    let lines = palette::wrap(c, &full, hf, tw);
    let mut ly = y + 30.0 + line_h / 2.0;
    let mut left = l.who.chars().count();
    for line in lines.iter().take(3) {
        // The name's part of this line in the accent.
        let n = line.chars().count().min(left);
        let (a, b): (String, String) = (line.chars().take(n).collect(), line.chars().skip(n).collect());
        let aw = if a.is_empty() { 0.0 } else { c.text(x, ly, &a, hf, t.accent) };
        c.text(x + aw, ly, &b, hf, t.text);
        left = left.saturating_sub(n + 1);
        ly += line_h;
    }
    // What exactly: mono, in a dark box, at most 4 lines.
    let mut by = ly - line_h / 2.0 + 14.0;
    let ex = l.exact.trim();
    if !ex.is_empty() {
        let ef = panel::num(t, t.fs_body, false);
        // As many lines as fit above the buttons.
        let room = ((y + h - by - 32.0 - 16.0 - 30.0 - 18.0) / 21.0).floor().clamp(2.0, 14.0) as usize;
        let elines: Vec<String> = ex.lines().flat_map(|s| palette::wrap(c, s, ef, tw - 28.0)).take(room).collect();
        let eh = elines.len() as f32 * 21.0 + 18.0;
        c.rrect(x, by, tw, eh, 6.0, Rgba(7, 7, 7, 255));
        c.border(x, by, tw, eh, 6.0, 1.0, t.line);
        for (i, s) in elines.iter().enumerate() {
            c.text(x + 14.0, by + 9.0 + 10.5 + i as f32 * 21.0, s, ef, t.text);
        }
        by += eh + 14.0;
    }
    // Buttons: Jump in first (the primary one).
    let bf = panel::ui(t, t.fs_body, false);
    let bh = 32.0;
    let mut bx = x;
    for (i, (label, hit)) in l.buttons.iter().enumerate() {
        let bw = c.measure(label, bf) + 28.0;
        let pri = i == 0;
        let r = (t.radius * 0.6).min(8.0);
        if pri {
            c.rrect(bx, by, bw, bh, r, t.accent);
        } else {
            c.border(bx, by, bw, bh, r, 1.0, t.line_strong);
        }
        c.text(bx + 14.0, by + bh / 2.0, label, bf, if pri { t.on_accent } else { t.text });
        hits.push(bx, by, bw, bh, hit.clone());
        bx += bw + 8.0;
    }
    by += bh + 16.0;
    // The next one in line: one quiet row.
    if let Some(n) = next {
        c.rect(x, by, tw, 1.0, t.line);
        let nf = light(t, t.fs_body + 3.0);
        let cy = by + 22.0;
        c.rrect(x, cy - 4.0, 8.0, 8.0, 4.0, t.warn);
        let mut nx = x + 18.0;
        nx += c.text(nx, cy, "+1 waiting", nf, t.accent);
        let s = panel::fit(c, &format!("  ·  {} {}", n.who, n.what), nf, x + tw - nx);
        c.text(nx, cy, &s, nf, t.muted);
    }
    let Some((key, size, hit, cap, act)) = pic else { return };
    let (cap_h, ph) = (CAPTION_H, h - CAPTION_H);
    // Fitted (the picture's aspect kept), at the top of the room.
    let (iw, ih) = match size {
        Some((a, b)) => {
            let s = (pw / a as f32).min(ph / b as f32);
            (a as f32 * s, b as f32 * s)
        }
        None => (pw.min(ph * 1.6), pw.min(ph * 1.6) / 1.6),
    };
    let ix = px + pw - iw;
    c.rrect(ix, y, iw, ih, 6.0, Rgba(11, 11, 11, 255));
    if let Some(k) = key {
        c.image(ix, y, iw, ih, 6.0, k);
    }
    c.border(ix, y, iw, ih, 6.0, 1.5, t.warn);
    hits.push(ix, y, iw, ih, hit);
    let cy = y + ih + cap_h / 2.0;
    let sf = panel::ui(t, t.fs_small, false);
    let aw = c.measure(act, sf);
    c.text(ix + iw - aw, cy, act, sf, t.accent);
    let s = panel::fit(c, &cap, sf, iw - aw - 16.0);
    c.text(ix, cy, &s, sf, t.muted);
}

/// The filmstrip: every app as a small picture with its place number and name, in one row; what
/// doesn't fit is "+ n more". Returns the y under it.
#[allow(clippy::too_many_arguments)]
fn strip(c: &mut Canvas, t: &crate::theme::Theme, app: &App, sel: Option<&Target>, x: f32, y: f32, w: f32, small: bool, hits: &mut Hits) -> f32 {
    let run = &app.ui.ov.ov.run;
    if run.is_empty() {
        let f = light(t, t.fs_body + 3.0);
        c.text(x, y + 14.0, "Nothing runs. Type below to start something.", f, t.faint);
        return y + 28.0;
    }
    let tw = if small { STRIP_W_SMALL } else { STRIP_W };
    let ph = (tw * 0.56).round();
    let fit = ((w + TILE_GAP) / (tw + TILE_GAP)).floor().max(1.0) as usize;
    let shown = if run.len() > fit { fit - 1 } else { run.len() };
    let nf = panel::ui(t, t.fs_body, false);
    let pf = thin(t, 20.0);
    let sf = panel::ui(t, t.fs_small, false);
    for (i, r) in run.iter().take(shown).enumerate() {
        let cx = x + i as f32 * (tw + TILE_GAP);
        let target = if r.monitor.is_empty() { Target::Min(r.address.clone()) } else { Target::Win(r.address.clone()) };
        let is_sel = sel == Some(&target);
        let rad = 6.0;
        c.rrect(cx, y, tw, ph, rad, t.surface_hi);
        if !r.snap.is_some_and(|k| c.image(cx, y, tw, ph, rad, k)) {
            let gs = (ph * 0.36).clamp(20.0, 48.0);
            crate::frame::tile(app, c, t, cx + (tw - gs) / 2.0, y + (ph - gs) / 2.0, gs, r.glyph.as_deref(), &r.name);
        }
        let needs = app.core.agents.list.iter().any(|s| s.phase == crate::agents::Phase::NeedsYou && s.window.as_deref() == Some(r.address.as_str()));
        let edge = if is_sel { t.accent } else if needs { t.warn } else if r.focused { t.line_strong } else { t.line };
        c.border(cx, y, tw, ph, rad, if is_sel { 2.0 } else { 1.0 }, edge);
        let my = y + ph + STRIP_CAP / 2.0 + 2.0;
        let mut tx = cx + 2.0;
        if r.place <= 9 {
            tx += c.text(tx, my - 1.0, &r.place.to_string(), pf, if is_sel { t.accent } else { t.muted }) + 8.0;
        }
        let name = panel::fit(c, &r.name, nf, cx + tw - tx);
        c.text(tx, my, &name, nf, t.text);
        hits.push(cx, y, tw, ph + STRIP_CAP, if r.monitor.is_empty() { Hit::OvMin(r.address.clone()) } else { Hit::OvWin(r.address.clone()) });
    }
    if shown < run.len() {
        let cx = x + shown as f32 * (tw + TILE_GAP);
        c.border(cx, y, tw, ph, 6.0, 1.0, t.line);
        let s = format!("+ {} more · type to find", run.len() - shown);
        let s = panel::fit(c, &s, sf, tw - 12.0);
        let w2 = c.measure(&s, sf);
        c.text(cx + (tw - w2) / 2.0, y + ph / 2.0, &s, sf, t.muted);
    }
    y + ph + STRIP_CAP
}

/// The input (an accent underline) at `iy`, the hint or note under it.
#[allow(clippy::too_many_arguments)]
fn input(c: &mut Canvas, t: &crate::theme::Theme, app: &App, p: &Palette, ai: Option<&palette::AiView>, cx: f32, iy: f32, cw: f32, hits: &mut Hits) {
    let area = p.area;
    palette::paint_input_caret(c, t, p, cx - 8.0, iy, cw + 8.0, INPUT_H, crate::dictate::mic(app), !p.still);
    c.rect(cx, iy + INPUT_H - 2.0, cw, 1.5, if area == Area::Main && !p.still { t.accent } else { t.line_strong });
    hits.push(cx, iy, cw, INPUT_H, Hit::Search);
    if crate::dictate::mic(app).is_some() {
        hits.push(cx + cw - palette::MIC_W, iy + 4.0, palette::MIC_W, INPUT_H - 8.0, Hit::Mic);
    }
    let (mut hint, note, _) = palette::footer(p, ai, area);
    if area == Area::Ws && app.ui.ov.armed.is_some() {
        hint = "del again closes the app · any other key keeps it".into();
    }
    let ff = panel::ui(t, t.fs_small, false);
    let (s, col) = match note {
        Some((s, err)) => (s, if err { t.warn } else { t.accent }),
        None => (hint, t.faint),
    };
    let s = panel::fit(c, &s, ff, cw);
    let hy = iy + INPUT_H;
    c.text(cx, hy + HINT_H / 2.0 + 2.0, &s, ff, col);
}

/// Above the conversation: who answers, and "New chat". Returns the y under it.
fn chat_head(c: &mut Canvas, t: &crate::theme::Theme, app: &App, x: f32, y: f32, w: f32, hits: &mut Hits) -> f32 {
    const H: f32 = 30.0;
    let f = panel::num(t, t.fs_small, false);
    let who = app.core.ai.session.as_ref().map(|s| format!("{} · {}", s.provider, s.model)).unwrap_or_default();
    let my = y + H / 2.0;
    c.rrect(x, my - 4.0, 8.0, 8.0, 4.0, t.accent);
    let ww = c.text(x + 16.0, my, &who.to_uppercase(), f, t.muted);
    let label = "NEW CHAT  ·  CTRL+N";
    let lw = c.measure(label, f);
    let bx = x + w - lw;
    c.text(bx, my, label, f, t.faint);
    hits.push(bx - 10.0, y, lw + 20.0, H, Hit::NewChat);
    if bx - (x + 16.0 + ww) > 60.0 {
        c.rect(x + 16.0 + ww + 20.0, my, bx - (x + 16.0 + ww) - 40.0, 1.0, t.line);
    }
    y + H
}

/// The slim row of hits while a follow-up is typed (the first hits, "↓ more"); its bottom at
/// `bottom`. Returns its top.
fn slim_row(c: &mut Canvas, t: &crate::theme::Theme, row: &[(usize, String)], x: f32, bottom: f32, w: f32, hits: &mut Hits) -> f32 {
    const H: f32 = 34.0;
    let y = bottom - H;
    let f = panel::ui(t, t.fs_small + 1.0, false);
    let kf = panel::num(t, t.fs_small, false);
    let my = y + H / 2.0;
    let more = "↓ MORE";
    let mw = c.measure(more, kf);
    let mut cx = x;
    let end = x + w - mw - 24.0;
    let mut shown = 0;
    for (i, name) in row {
        let i = *i;
        let title = panel::fit(c, name, f, 260.0);
        let tw = c.measure(&title, f) + 24.0;
        if cx + tw > end {
            break;
        }
        c.rrect(cx, y + 2.0, tw, H - 4.0, (H - 4.0) / 2.0, t.surface_hi);
        c.text(cx + 12.0, my, &title, f, t.text);
        hits.push(cx, y, tw, H, Hit::Row(i));
        cx += tw + 8.0;
        shown += 1;
    }
    if shown == 0 {
        return bottom;
    }
    c.text(x + w - mw, my, more, kf, t.faint);
    y
}

/// "Since you left": what happened while the conversation was closed (local, not sent to the
/// model). Its bottom at `bottom`; returns its top.
#[allow(clippy::too_many_arguments)]
fn brief(c: &mut Canvas, t: &crate::theme::Theme, app: &App, v: &View, since: std::time::Instant, x: f32, bottom: f32, w: f32) -> f32 {
    let kf = panel::num(t, t.fs_small, false);
    let bf = light(t, t.fs_body + 2.0);
    let line_h = bf.size * 1.5;
    let mut text = sentence(app, v);
    let waits = waiting(app);
    if !waits.is_empty() {
        let who: Vec<String> = waits.iter().map(|l| format!("{} {}", l.who, l.what)).collect();
        text = format!("{}. {text}", who.join("; "));
        text = text.replacen("Nothing needs you. ", "", 1);
    }
    let lines = palette::wrap(c, &text, bf, w - 40.0);
    let n = lines.len().min(4);
    let h = 20.0 + 18.0 + n as f32 * line_h + 16.0;
    let y = bottom - h;
    block(c, t, x, y, w, h);
    let mins = since.elapsed().as_secs() / 60;
    let away = if mins < 60 { format!("{mins} MIN") } else { format!("{} H", mins / 60) };
    c.text(x + 20.0, y + 22.0, &format!("SINCE YOU LEFT  ·  {away}"), kf, t.accent);
    let mut ly = y + 38.0 + line_h / 2.0;
    for l in lines.iter().take(4) {
        c.text(x + 20.0, ly, l, bf, t.text);
        ly += line_h;
    }
    y
}

/// The notifications under the lead: as high as they need, at most the room left.
#[allow(clippy::too_many_arguments)]
fn notifications(c: &mut Canvas, t: &crate::theme::Theme, app: &App, v: &View, p: &Palette, x: f32, y: f32, w: f32, room: f32, hits: &mut Hits) {
    let items = crate::ui::feed(app);
    if items.is_empty() || room < 90.0 {
        app.ui.feed_rect.set([0.0; 4]);
        return;
    }
    let want = 52.0 + items.len() as f32 * 60.0;
    let h = want.min(room);
    block(c, t, x, y, w, h);
    let sel = if p.area == Area::Right { v.sel } else { None };
    let mut fhits = Hits::default();
    panel::paint_feed(c, t, &items, sel, x, y, w, h, &v.ru, &app.ui.feed, &mut fhits);
    hits_extend(hits, fhits);
    app.ui.feed_rect.set([x, y, w, h]);
}

#[cfg(test)]
mod tests {
    use super::wants;

    #[test]
    fn headlines() {
        assert_eq!(wants("Bash", "", "echo agent-test > /dev/null"), "wants to run echo agent-test");
        assert_eq!(wants("Bash", "", "cargo test --release -p luneod 2>&1 | tail"), "wants to run cargo test --release");
        assert_eq!(wants("Edit", "/home/user/p/crates/luneod/src/agents.rs", ""), "wants to edit src/agents.rs");
        assert_eq!(wants("mcp__luneo__screen", "", ""), "wants to use screen");
        assert_eq!(wants("Glob", "", ""), "wants to use Glob");
    }
}
