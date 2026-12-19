//! The start page as a front page (mockups/startpage-v2 variant 9, KC 2026-12-19): a masthead,
//! the lead (what needs you, else the greeting with one sentence), the stage (every app as a
//! picture with its place number), the register on the right (agents, notifications, music,
//! System), the input at the bottom. While typing, the results take the lead's and the stage's
//! room.
//!
//! The lead is the oldest question that waits (a lane's or a Claude Code session's); it stays
//! the lead while it waits, a newer one shows as "+1 waiting" under it (the headline never jumps
//! while it is read). Enter never answers it: its buttons are clicks, or the card in the register.

use luneo_render::{Canvas, Font, Rgba};

use super::{Geo, POWER, POWER_H, QUICK_W, View, block, card_box, chip_width, hits_extend, hover_overlay, paint_chip, quick_button, quick_chip, section};
use crate::app::App;
use crate::overview::Target;
use crate::palette::{self, Area, Palette};
use crate::panel::{self, Hit, Hits};

/// The register's width (narrow screens: less).
const REG_W: f32 = 380.0;
const REG_W_SMALL: f32 = 300.0;
/// The input line at the bottom and the hint line under it.
const INPUT_H: f32 = 56.0;
const HINT_H: f32 = 26.0;
const TILE_GAP: f32 = 18.0;
/// Under a picture: the place number and the name.
const CAPTION_H: f32 = 46.0;

/// A question that waits: a lane's or a session's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeadKey {
    Lane(u64),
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
    kind: Kind,
}

/// What the lead is: a question (permission or AskUserQuestion), a result to review, a failure.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Asks,
    Review,
    Failed,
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
        "Bash" => format!("wants to run {}", short(if exact.is_empty() { target } else { exact }, 3)),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => format!("wants to edit {}", file(target)),
        "Read" => format!("wants to read {}", file(target)),
        "WebFetch" | "WebSearch" => format!("wants to look up {}", short(target, 3)),
        t if t.starts_with("mcp__") => format!("wants to use {}", t.rsplit("__").next().unwrap_or(t)),
        t if target.is_empty() => format!("wants to use {t}"),
        t => format!("wants to use {t} on {}", short(target, 3)),
    }
}

/// Everything that waits for the user, oldest first.
fn waiting(app: &App) -> Vec<Lead> {
    use crate::lanes::Phase;
    let mut out = Vec::new();
    for l in &app.core.lanes.list {
        let buttons = crate::lanes::buttons(l).into_iter().map(|b| (crate::lanes::btn_label(l, b), Hit::LaneBtn(l.id, b))).collect();
        let (kind, what, exact) = match (l.phase, &l.ask) {
            (Phase::NeedsYou, Some(a)) => match crate::lanes::question::current(a) {
                // A question: the headline asks it; the options' descriptions under it.
                Some((i, q)) => {
                    let n = a.questions.len();
                    let what = if n > 1 { format!("asks ({}/{n}): {}", i + 1, q.question) } else { format!("asks: {}", q.question) };
                    let opts: Vec<String> = q.options.iter().filter(|o| !o.1.is_empty()).map(|o| format!("{} – {}", o.0, o.1)).collect();
                    let tail = if q.multi { "\n(several: pick, then Send · or type @name your own answer)" } else { "\n(or type @name your own answer)" };
                    let tail = tail.replace("name", &crate::lanes::short_name(l));
                    (Kind::Asks, what, format!("{}{tail}", opts.join("\n")))
                }
                None => (Kind::Asks, wants(&a.tool, &a.target, &a.exact), if a.exact.is_empty() { a.target.clone() } else { a.exact.clone() }),
            },
            (Phase::NeedsYou, None) => (Kind::Asks, "is waiting for you".into(), l.last.clone()),
            (Phase::Done, _) => {
                // The review: what it changed, then its own summary.
                let mut ex = Vec::new();
                if let Some(r) = &l.review {
                    ex.push(r.summary());
                    ex.extend(r.commits.iter().cloned());
                    if r.commits_n > r.commits.len() {
                        ex.push(format!("… {} more commits", r.commits_n - r.commits.len()));
                    }
                    if r.commits.is_empty() || !r.git {
                        ex.extend(r.files.iter().cloned());
                        if r.files_n > r.files.len() {
                            ex.push(format!("… {} more files", r.files_n - r.files.len()));
                        }
                    }
                }
                ex.push(String::new());
                ex.push(l.last.clone());
                (Kind::Review, "is done".into(), ex.join("\n"))
            }
            (Phase::Failed, _) => (Kind::Failed, "failed".into(), l.error.clone()),
            _ => continue,
        };
        out.push(Lead { key: LeadKey::Lane(l.id), who: l.name(), what, exact, since: l.since, buttons, kind });
    }
    for s in &app.core.agents.list {
        let ask = crate::agents::ask_of(app, s);
        if ask.is_none() && s.phase != crate::agents::Phase::NeedsYou {
            continue;
        }
        let (what, exact, since) = match ask {
            Some(a) => (wants(&a.tool, &a.target, &a.exact), if a.exact.is_empty() { a.target.clone() } else { a.exact.clone() }, a.since),
            None => ("is waiting for your answer".into(), s.detail.last.clone(), s.since),
        };
        let buttons = crate::agents::buttons(app, s).into_iter().map(|b| (b.label().to_string(), Hit::AgentBtn(s.pid, b))).collect();
        out.push(Lead { key: LeadKey::Agent(s.pid), who: s.name.clone(), what, exact, since, buttons, kind: Kind::Asks });
    }
    // Questions first (oldest first), then results and failures.
    out.sort_by_key(|l| (l.kind != Kind::Asks, l.since));
    out
}

/// The lead: the one shown last time while it still waits, else the oldest.
fn pick(app: &App, list: &mut Vec<Lead>) -> Option<Lead> {
    let keep = app.ui.front_lead.get();
    // A question that comes in replaces a result on display (an agent waits); questions stay put.
    let i = keep
        .and_then(|k| list.iter().position(|l| l.key == k))
        .filter(|&i| list[i].kind == Kind::Asks || list[0].kind != Kind::Asks)
        .unwrap_or(0);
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

/// A section head: small capitals, a note on the right, a hairline under it. Returns the y under it.
#[allow(clippy::too_many_arguments)]
fn head(c: &mut Canvas, t: &crate::theme::Theme, x: f32, y: f32, w: f32, title: &str, note: &str, hot: bool) -> f32 {
    let f = panel::num(t, t.fs_small, false);
    let cy = y + 9.0;
    c.text(x, cy, &title.to_uppercase(), f, if hot { t.accent } else { t.muted });
    if !note.is_empty() {
        let nw = c.measure(note, f);
        c.text(x + w - nw, cy, note, f, t.faint);
    }
    c.rect(x, y + 22.0, w, 1.0, if hot { t.accent.with_alpha(0.6) } else { t.line });
    y + 34.0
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
    let working: Vec<String> = app.core.lanes.list.iter().filter(|l| l.phase == crate::lanes::Phase::Working).map(|l| l.name()).collect();
    let sessions = app.core.agents.list.iter().filter(|a| a.phase == crate::agents::Phase::Working).count();
    match (working.len(), sessions) {
        (0, 0) => {}
        (1, 0) => {
            let l = app.core.lanes.list.iter().find(|l| l.phase == crate::lanes::Phase::Working).expect("one");
            s.push(format!("{} has been working for {}.", working[0], ago(l.created)));
        }
        (0, 1) => s.push("One Claude Code session is at work.".into()),
        (a, b) => s.push(format!("{} agents are at work.", a + b)),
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
    let colgap = if small { 28.0 } else { (g.w * 0.03).clamp(32.0, 80.0) };
    let rw = if small { REG_W_SMALL } else { REG_W };
    let (x0, x1) = (g.x + pad, g.x + g.w - pad);
    let rx = x1 - rw;
    let mw = rx - colgap - x0;
    let area = p.area;
    let mut waits = waiting(app);
    let dash = palette::dashboard(app, p);
    let lead = if dash { pick(app, &mut waits) } else { None };
    let running = app.core.lanes.list.iter().filter(|l| l.phase == crate::lanes::Phase::Working).count()
        + app.core.agents.list.iter().filter(|a| a.phase == crate::agents::Phase::Working).count();

    // Masthead: date, time, the counts; a hairline to the right edge.
    let mf = panel::num(t, t.fs_small, false);
    let my = g.y + pad * 0.7 + 8.0;
    let date = crate::saver::clock_text().1.to_uppercase();
    let mut mx = x0 + c.text(x0, my, &date, mf, t.muted);
    let count = |k: Kind| lead.iter().chain(waits.iter()).filter(|l| l.kind == k).count();
    let (need_n, review_n) = (count(Kind::Asks) + count(Kind::Failed), count(Kind::Review));
    let mut part = |c: &mut Canvas, s: &str, col: Rgba| {
        mx += c.text(mx, my, "  ·  ", mf, t.faint);
        mx += c.text(mx, my, s, mf, col);
    };
    if need_n > 0 && dash {
        part(c, &format!("{need_n} NEED{} YOU", if need_n == 1 { "S" } else { "" }), t.accent);
    }
    if review_n > 0 && dash {
        part(c, &format!("{review_n} TO REVIEW"), t.accent);
    }
    if running > 0 {
        part(c, &format!("{running} UNDER WAY"), t.muted);
    }
    part(c, &format!("{} OPEN", app.ui.ov.ov.run.len()), t.muted);
    if mx + 24.0 < x1 {
        c.rect(mx + 20.0, my, x1 - mx - 20.0, 1.0, t.line);
    }

    // Bottom: the input (an accent underline), the hint or note under it.
    let hy = g.y + g.h - pad * 0.5 - HINT_H;
    let iy = hy - INPUT_H;
    let iw = mw;
    palette::paint_input_caret(c, t, p, x0 - 8.0, iy, iw + 8.0, INPUT_H, crate::dictate::mic(app), !p.still);
    c.rect(x0, iy + INPUT_H - 2.0, iw, 1.5, if area == Area::Main && !p.still { t.accent } else { t.line_strong });
    hits.push(x0, iy, iw, INPUT_H, Hit::Search);
    if crate::dictate::mic(app).is_some() {
        hits.push(x0 + iw - palette::MIC_W, iy + 4.0, palette::MIC_W, INPUT_H - 8.0, Hit::Mic);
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
    let s = panel::fit(c, &s, ff, iw);
    c.text(x0, hy + HINT_H / 2.0 + 2.0, &s, ff, col);

    let top = my + 30.0;

    // The main column: the lead and the stage, or the results while typing.
    let bottom = iy - 24.0;
    if !dash {
        block(c, t, x0, top, mw, bottom - top);
        palette::paint_main(c, t, p, ai, x0, top, mw, bottom - top, &mut hits);
    } else {
        let wsel = if area == Area::Ws { app.ui.ov.sel.as_ref() } else { None };
        match &lead {
            Some(l) => {
                let lh = ((bottom - top) * 0.52).round();
                paint_lead(c, t, app, l, waits.first(), x0, top, mw, lh, small, &mut hits);
                let sy = top + lh + 26.0;
                let note = if small { "Super 1–9" } else { "Super 1–9 · Tab dual" };
                let ty = head(c, t, x0, sy, mw, "Under way & open", note, false);
                stage(c, t, app, wsel, x0, ty, mw, bottom - ty, false, small, &mut hits);
            }
            None => {
                let ty = calm(c, t, app, v, x0, top, mw, small);
                let note = format!("{} apps · Super 1–9", app.ui.ov.ov.run.len());
                let ty = head(c, t, x0, ty + 18.0, mw, "On stage", &note, false);
                stage(c, t, app, wsel, x0, ty, mw, bottom - ty, true, small, &mut hits);
            }
        }
    }
    // The register: agents, notifications, music, System (at the bottom). After the lead: a
    // lane's buttons show in both, and the lead's come first for refs (panel:lane:<id>:deny).
    register(c, t, app, v, p, rx, top, rw, iy + INPUT_H - top, &mut hits);
    hover_overlay(c, t, app, &hits);
    card_box(c, t, g, start, &mut hits);
    panel::leave(c);
    hits
}

/// The greeting and the sentence; returns the y under them.
#[allow(clippy::too_many_arguments)]
fn calm(c: &mut Canvas, t: &crate::theme::Theme, app: &App, v: &View, x: f32, y: f32, w: f32, small: bool) -> f32 {
    let size = if small { 52.0 } else { (w * 0.045).clamp(56.0, 116.0) };
    let hf = thin(t, size);
    let hello = greeting();
    let gw = c.text(x, y + size * 0.62, hello, hf, t.text);
    let dot = Font { weight: 300, ..hf };
    c.text(x + gw, y + size * 0.62, ".", dot, t.accent);
    let pf = light(t, if small { 18.0 } else { (w * 0.0115).clamp(19.0, 28.0) });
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
    // Its picture: a lane's test monitor live, a session's terminal; else nothing.
    let pic = match l.key {
        LeadKey::Lane(id) => app.core.lanes.list.iter().find(|x| x.id == id).and_then(|ln| {
            // The room is kept from the moment the lane has a test monitor (its first picture
            // comes a moment later: the headline must not re-wrap then).
            let mon = crate::lanes::monitor(app, ln)?;
            let img = crate::lanes::thumb::image(app, &mon);
            Some((img.map(|i| i.0), img.map(|i| (i.1, i.2)), Hit::LaneMirror(id), format!("test monitor of {}", ln.name()), "click to take over"))
        }),
        LeadKey::Agent(pid) => app.core.agents.list.iter().find(|s| s.pid == pid).and_then(|s| {
            let w = s.window.as_deref()?;
            let r = app.ui.ov.ov.run.iter().find(|r| r.address == w)?;
            let hit = if r.monitor.is_empty() { Hit::OvMin(r.address.clone()) } else { Hit::OvWin(r.address.clone()) };
            Some((r.snap, None, hit, format!("{} · {}", r.name, s.dir), "click to open"))
        }),
    };
    // Without a picture (or no room for one) the text takes the width.
    let pic = pic.filter(|_| h - CAPTION_H >= 120.0 && w * 0.45 >= 200.0);
    let tw = if pic.is_none() { w.min(1300.0) } else if small { w * 0.55 } else { w * 0.48 };
    let (px, pw) = (x + tw + 36.0, w - tw - 36.0);
    // Kicker.
    let kf = panel::num(t, t.fs_small, false);
    let (kick, kc) = match l.kind {
        Kind::Asks => ("NEEDS YOU", t.warn),
        Kind::Review => ("READY FOR REVIEW", t.accent),
        Kind::Failed => ("FAILED", t.warn),
    };
    c.rrect(x, y + 5.0, 8.0, 8.0, 4.0, kc);
    c.text(x + 16.0, y + 9.0, &format!("{kick}  ·  {}", ago(l.since)), kf, kc);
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
        // As many lines as fit above the buttons (a review lists commits, a question its options).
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
    // Buttons (clicks; Enter never answers the lead).
    let bf = panel::ui(t, t.fs_body, false);
    let bh = 32.0;
    let mut bx = x;
    for (i, (label, hit)) in l.buttons.iter().enumerate() {
        let bw = c.measure(label, bf) + 28.0;
        let pri = i == 0 && matches!(label.as_str(), "Allow" | "Done");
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

/// The stage: every app as a picture with its place number under it. Calm: the first (the app
/// used last) large over two rows; else one row. Returns nothing (fills its room).
#[allow(clippy::too_many_arguments)]
fn stage(c: &mut Canvas, t: &crate::theme::Theme, app: &App, sel: Option<&Target>, x: f32, y: f32, w: f32, h: f32, calm: bool, small: bool, hits: &mut Hits) {
    let run = &app.ui.ov.ov.run;
    if run.is_empty() {
        let f = light(t, t.fs_body + 4.0);
        c.text(x, y + 24.0, "Nothing runs. Type below to start something.", f, t.faint);
        return;
    }
    let max_cols = if small { 3 } else { ((w + TILE_GAP) / (300.0 + TILE_GAP)).floor().clamp(3.0, 6.0) as usize };
    // Few apps on a calm page: fewer, larger pictures.
    let cols = if calm { run.len().clamp(2, max_cols) } else { run.len().clamp(3, max_cols) };
    // Cells: (x, y, w, h) per shown app.
    let mut cells: Vec<(f32, f32, f32, f32)> = Vec::new();
    let rows_fit = if calm { if h > 2.0 * (CAPTION_H + 110.0) { 2 } else { 1 } } else { 1 };
    if calm && rows_fit == 2 && run.len() > 2 {
        // The big one: two small columns wide... one and a half; the rest in a grid of two rows.
        let rest_cols = (run.len() - 1).div_ceil(2).clamp(1, max_cols - 1);
        let unit = (w - rest_cols as f32 * TILE_GAP) / (rest_cols as f32 + 1.6);
        let bw = (unit * 1.6).floor();
        let ch = ((h - TILE_GAP) / 2.0).floor();
        cells.push((x, y, bw, h));
        for i in 0..rest_cols * 2 {
            let (col, row) = (i % rest_cols, i / rest_cols);
            cells.push((x + bw + TILE_GAP + col as f32 * (unit + TILE_GAP), y + row as f32 * (ch + TILE_GAP), unit.floor(), ch));
        }
    } else {
        let cw = ((w - (cols - 1) as f32 * TILE_GAP) / cols as f32).floor();
        let ch = (cw * 0.62 + CAPTION_H).min(h);
        let rows = if calm { rows_fit } else { 1 };
        for i in 0..cols * rows {
            let (col, row) = (i % cols, i / cols);
            cells.push((x + col as f32 * (cw + TILE_GAP), y + row as f32 * (ch + TILE_GAP), cw, ch));
        }
    }
    let more = run.len().saturating_sub(cells.len());
    let shown = if more > 0 { cells.len() - 1 } else { run.len() };
    let numf = |s: f32| thin(t, s);
    let nf = panel::ui(t, t.fs_body + 1.0, false);
    let sf = panel::ui(t, t.fs_small, false);
    for (i, r) in run.iter().take(shown).enumerate() {
        let (cx, cy, cw, ch) = cells[i];
        let ph = ch - CAPTION_H;
        if ph < 40.0 {
            continue;
        }
        let target = if r.monitor.is_empty() { Target::Min(r.address.clone()) } else { Target::Win(r.address.clone()) };
        let is_sel = sel == Some(&target);
        let rad = 6.0;
        c.rrect(cx, cy, cw, ph, rad, t.surface_hi);
        if !r.snap.is_some_and(|k| c.image(cx, cy, cw, ph, rad, k)) {
            let gs = (ph * 0.3).clamp(24.0, 72.0);
            crate::frame::tile(app, c, t, cx + (cw - gs) / 2.0, cy + (ph - gs) / 2.0, gs, r.glyph.as_deref(), &r.name);
        }
        let edge = if is_sel { t.accent } else if r.focused { t.line_strong } else { t.line };
        c.border(cx, cy, cw, ph, rad, if is_sel { 2.0 } else { 1.0 }, edge);
        // Caption: the place large and thin, the name, what it shows; where on the right.
        let my = cy + ph + CAPTION_H / 2.0 + 4.0;
        let big = cw > 600.0;
        let place = if r.place <= 9 { format!("{:02}", r.place) } else { String::new() };
        let pf = numf(if big { 46.0 } else { 34.0 });
        let mut tx = cx + 4.0;
        if !place.is_empty() {
            tx += c.text(tx, my - 2.0, &place, pf, if is_sel { t.accent } else { t.text }) + 12.0;
        }
        let (wh, wc) = if r.monitor.is_empty() { ("hidden".to_string(), t.faint) } else { (r.monitor.clone(), t.accent) };
        let ww = c.measure(&wh, sf);
        c.text(cx + cw - ww - 4.0, my + 3.0, &wh, sf, wc);
        let room = cx + cw - ww - 16.0 - tx;
        let name = panel::fit(c, &r.name, nf, room);
        let nw = c.text(tx, my + 3.0, &name, nf, t.text);
        if room - nw > 40.0 && !r.sub.is_empty() {
            let sub = panel::fit(c, &r.sub, sf, room - nw - 8.0);
            c.text(tx + nw + 8.0, my + 4.0, &sub, sf, t.muted);
        }
        hits.push(cx, cy, cw, ch, if r.monitor.is_empty() { Hit::OvMin(r.address.clone()) } else { Hit::OvWin(r.address.clone()) });
    }
    if more > 0 {
        let (cx, cy, cw, ch) = cells[shown];
        let ph = ch - CAPTION_H;
        c.border(cx, cy, cw, ph, 6.0, 1.0, t.line);
        let s = format!("+ {} more · type to find", run.len() - shown);
        let w2 = c.measure(&s, sf);
        c.text(cx + (cw - w2) / 2.0, cy + ph / 2.0, &s, sf, t.muted);
    }
}

/// The register: agents (lanes and sessions), notifications, music; System at the bottom.
#[allow(clippy::too_many_arguments)]
fn register(c: &mut Canvas, t: &crate::theme::Theme, app: &App, v: &View, p: &Palette, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let area = p.area;
    let gap = 18.0;
    let bottom = y + h;
    // System at the bottom: lay the chips out first to know its height.
    let inner = w - 2.0 * t.pad;
    let mut place: Vec<(f32, f32, f32, usize, Option<super::Chip>)> = Vec::new();
    let (mut qx, mut qy) = (0.0f32, 0.0f32);
    for (i, e) in v.quick.iter().enumerate() {
        let chip = palette::quick_opens(e).then(|| quick_chip(app, e)).flatten();
        let cw = match &chip {
            Some(ch) => chip_width(c, t, ch).min(inner),
            None => QUICK_W,
        };
        if qx + cw > inner && qx > 0.0 {
            qx = 0.0;
            qy += QUICK_W + 6.0;
        }
        place.push((qx, qy, cw, i, chip));
        qx += cw + 6.0;
    }
    // The battery as a chip after the switches (not a button).
    let battery = v.sys.as_ref().and_then(|s| s.battery.as_ref()).map(|b| super::Chip {
        glyph: panel::battery_icon(b.percent, b.charging),
        text: format!("{} %", b.percent),
        off: false,
        bad: !b.plugged && b.percent <= 15,
        badge: false,
    });
    let bat_at = battery.as_ref().map(|ch| {
        let cw = chip_width(c, t, ch);
        if qx + cw > inner && qx > 0.0 {
            qx = 0.0;
            qy += QUICK_W + 6.0;
        }
        (qx, qy, cw)
    });
    let sys_h = t.pad + 26.0 + qy + QUICK_W + 10.0 + POWER_H + t.pad;
    let sy = bottom - sys_h;
    {
        let mark = c.mark();
        let ty = section(c, t, x, sy, "System", None);
        let x0 = x + t.pad;
        for (qx, qy, cw, i, chip) in &place {
            let sel = area == Area::Left && p.left_sel == *i;
            match chip {
                Some(ch) => paint_chip(c, t, ch, x0 + qx, ty + 2.0 + qy, *cw, sel),
                None => quick_button(c, t, &v.quick[*i], x0 + qx, ty + 2.0 + qy, sel),
            }
            hits.push(x0 + qx, ty + 2.0 + qy, *cw, QUICK_W, Hit::Quick(*i));
        }
        if let (Some(ch), Some((qx, qy, cw))) = (&battery, bat_at) {
            paint_chip(c, t, ch, x0 + qx, ty + 2.0 + qy, cw, false);
        }
        let py = ty + 2.0 + qy + QUICK_W + 10.0;
        let pw = ((inner - 3.0 * 6.0) / 4.0).floor();
        let ifn = panel::icon(16.0);
        let lf = panel::ui(t, t.fs_small, false);
        for (k, (icon, label, call)) in POWER.iter().enumerate() {
            let bx = x0 + k as f32 * (pw + 6.0);
            let r = (t.radius * 0.6).min(10.0);
            c.rrect(bx, py, pw, POWER_H, r, t.surface_2);
            c.border(bx, py, pw, POWER_H, r, t.border.max(1.0), t.line);
            let iw = c.measure(icon, ifn);
            c.text(bx + (pw - iw) / 2.0, py + 17.0, icon, ifn, t.text);
            let l = panel::fit(c, label, lf, pw - 6.0);
            let lw = c.measure(&l, lf);
            c.text(bx + (pw - lw) / 2.0, py + POWER_H - 14.0, &l, lf, t.muted);
            hits.push(bx, py, pw, POWER_H, Hit::Power(call));
        }
        c.under(mark, |c| block(c, t, x, sy, w, sys_h));
    }
    let mut cy = y;
    let room_end = sy - gap;
    // Agents: the lanes' cards and the sessions, at most 45 % of the register.
    let lanes_n = app.core.lanes.list.len();
    let agents = &app.core.agents.list;
    if lanes_n > 0 || !agents.is_empty() {
        // The lanes' cards always fit (they hold the questions); the sessions scroll in the rest.
        let lanes_need = t.pad + 18.0 + crate::lanes::height(app) + t.pad * 0.5;
        let max_h = ((room_end - cy) * 0.45).max(120.0).max(lanes_need).min(room_end - cy);
        let sel_a = if area == Area::Right { app.ui.agent_sel } else { None };
        let ty0 = cy + t.pad + 18.0;
        let lanes_h = crate::lanes::height(app);
        let ah = (cy + max_h - ty0 - t.pad * 0.5 - lanes_h).max(0.0);
        let (first, rows) = crate::agents::visible(app, agents, sel_a, ah);
        let rows_h: f32 = if agents.is_empty() { 0.0 } else { ah.min(rows.len() as f32 * 64.0 + 8.0) };
        let total = (ty0 - cy) + lanes_h + rows_h + t.pad * 0.5;
        let total = total.min(max_h);
        block(c, t, x, cy, w, total);
        let (above, below) = (first, agents.len() - first - rows.len());
        let mut cnt = String::new();
        if lanes_n > 0 {
            cnt = format!("{lanes_n} {}", if lanes_n == 1 { "lane" } else { "lanes" });
        }
        if !agents.is_empty() {
            let s = format!("{} session{}", agents.len(), if agents.len() == 1 { "" } else { "s" });
            cnt = if cnt.is_empty() { s } else { format!("{cnt} · {s}") };
        }
        if above + below > 0 {
            cnt.push_str(" · scroll");
        }
        let ty = section(c, t, x, cy, "Agents", Some(&cnt));
        let lh = crate::lanes::paint(app, c, t, x, ty, w, hits);
        if !agents.is_empty() {
            app.ui.agent_rect.set([x, cy + lh, w, total - lh]);
            crate::agents::paint(app, c, t, agents, sel_a, &rows, x, ty + lh, w, hits);
        }
        cy += total + gap;
    }
    // Music.
    if let Some(m) = &v.ru.media {
        // media_row's height: the 40 px cover and the padding.
        if cy + 40.0 + 2.0 * t.pad + 60.0 <= room_end {
            let mark = c.mark();
            let mut mh = Hits::default();
            let mh_h = panel::media_row(c, t, m, x, cy, w, &mut mh);
            c.under(mark, |c| block(c, t, x, cy, w, mh_h));
            hits_extend(hits, mh);
            cy += mh_h + gap;
        }
    }
    // Notifications: the rest.
    let feed_h = (room_end - cy).max(0.0);
    if feed_h > 60.0 {
        block(c, t, x, cy, w, feed_h);
        let items = crate::ui::feed(app);
        let sel = if area == Area::Right && app.ui.agent_sel.is_none() { v.sel } else { None };
        let mut fhits = Hits::default();
        panel::paint_feed(c, t, &items, sel, x, cy, w, feed_h, &v.ru, &app.ui.feed, &mut fhits);
        hits_extend(hits, fhits);
        app.ui.feed_rect.set([x, cy, w, feed_h]);
    }
}

#[cfg(test)]
mod tests {
    use super::wants;

    #[test]
    fn headlines() {
        assert_eq!(wants("Bash", "", "echo lane-test > /dev/null"), "wants to run echo lane-test");
        assert_eq!(wants("Bash", "", "cargo test --release -p luneod 2>&1 | tail"), "wants to run cargo test --release");
        assert_eq!(wants("Edit", "/home/user/p/crates/luneod/src/lanes.rs", ""), "wants to edit src/lanes.rs");
        assert_eq!(wants("mcp__luneo__screen", "", ""), "wants to use screen");
        assert_eq!(wants("Glob", "", ""), "wants to use Glob");
    }
}
