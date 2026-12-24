//! The panel (2026-12-22, mockups/big-popup C; it replaced the start page): it hangs from the top
//! edge of the app area over the apps. One field on top, "Search" and "AI" beside it (Tab). Empty:
//! the often used apps, the files used last, what needs the user and the notifications. Typing:
//! the hits, the selected one's actions beside them. AI: the conversation.

use luneo_render::Canvas;

use super::{Geo, View, card_box, hits_extend, hover_overlay};
use crate::app::App;
use crate::palette::{self, Area, Mode, Palette};
use crate::panel::{self, Hit, Hits};
use crate::theme::Theme;

const FIELD_H: f32 = 64.0;
const FOOT_H: f32 = 34.0;
const PAD: f32 = 24.0;
const TILE_H: f32 = 84.0;
const TILE_GAP: f32 = 10.0;
const FILE_H: f32 = 40.0;
const AGENT_H: f32 = 50.0;
/// Columns narrower than this list the apps in rows (a TV set, a small window of a test).
const NARROW: f32 = 300.0;
/// The actions beside the hits, where there is room for them.
const ACTIONS_W: f32 = 340.0;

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

/// Indices (in the agents list) of the sessions that wait for the user, longest first.
pub(super) fn waiting_at(app: &App) -> Vec<usize> {
    let l = &app.core.agents.list;
    let mut v: Vec<usize> = (0..l.len()).filter(|i| crate::agents::phase_of(app, &l[*i]) == crate::agents::Phase::NeedsYou).collect();
    v.sort_by_key(|i| l[*i].since);
    v
}

/// What a waiting session wants: the tool call it holds (Claude Code asks before running it).
fn wish(app: &App, s: &crate::agents::Session) -> String {
    if let Some(v) = crate::agents::views::open_of(app, s.pid) {
        return format!("shows you: {}", v.title);
    }
    match &s.detail.activity {
        Some((tool, target)) => wants(tool, target, ""),
        None => "is waiting for you".into(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(c: &mut Canvas, t: &Theme, g: &Geo, p: &Palette, v: &View, app: &App, start: usize) -> Hits {
    let mut hits = Hits::default();
    let (x, w) = (g.x + PAD, g.w - 2.0 * PAD);
    let mic = crate::dictate::mic(app);
    // The field, and the way to the AI's window.
    let tabs = if p.mode == Mode::All && crate::optional::part("ai") { ai_button(c, t, x + w, g.y, &mut hits) } else { 0.0 };
    let fw = w - tabs;
    palette::paint_input(c, t, p, x - 8.0, g.y, fw + 8.0, FIELD_H, mic);
    hits.push(x, g.y, fw, FIELD_H, Hit::Search);
    if mic.is_some() {
        hits.push(x + fw - palette::MIC_W, g.y + 4.0, palette::MIC_W, FIELD_H - 8.0, Hit::Mic);
    }
    c.rect(g.x, g.y + FIELD_H, g.w, t.border.max(1.0), t.line);
    let top = g.y + FIELD_H + 12.0;
    let fy = g.y + g.h - FOOT_H;
    let h = fy - top - 8.0;
    if palette::dashboard(p) {
        idle(c, t, app, p, v, x, top, w, h, &mut hits);
    } else {
        let actions = if w >= 1000.0 && p.mode == Mode::All { palette::hit_actions(app, p) } else { None };
        let lw = if actions.is_some() { w - ACTIONS_W - 32.0 } else { w };
        palette::paint_main(c, t, p, x - 8.0, top - 4.0, lw + 8.0, h + 4.0, &mut hits);
        if let Some((title, list)) = actions {
            let ax = x + lw + 32.0;
            c.rect(ax - 16.0, top, 1.0, h, t.line);
            head(c, t, &title, ax, top, ACTIONS_W);
            let f = panel::ui(t, t.fs_body, false);
            let n = (((h - 26.0) / FILE_H).floor().max(1.0) as usize).min(list.len());
            for (i, a) in list.iter().take(n).enumerate() {
                let ry = top + 26.0 + i as f32 * FILE_H;
                let s = panel::fit(c, a, f, ACTIONS_W);
                c.text(ax, ry + FILE_H / 2.0, &s, f, t.muted);
                hits.push(ax - 10.0, ry, ACTIONS_W + 10.0, FILE_H, Hit::RowAction(i));
            }
        }
    }
    // The footer: keys, or what just happened.
    c.rect(g.x, fy, g.w, t.border.max(1.0), t.line);
    let (hint, note, count) = palette::footer(p, p.area);
    let ff = panel::ui(t, t.fs_small, false);
    let (s, col) = match note {
        Some((s, err)) => (s, if err { t.warn } else { t.accent }),
        None => (hint, t.faint),
    };
    // More rows than fit: which ones show.
    let count = if palette::dashboard(p) { String::new() } else { count };
    let cw = c.measure(&count, ff);
    c.text(x + w - cw, fy + FOOT_H / 2.0, &count, ff, t.muted);
    let s = panel::fit(c, &s, ff, w - cw - 16.0);
    c.text(x, fy + FOOT_H / 2.0, &s, ff, col);
    hover_overlay(c, t, app, &hits);
    card_box(c, t, g, start, &mut hits);
    panel::leave(c);
    hits
}

/// "AI" at the field's right end; returns the room it takes.
fn ai_button(c: &mut Canvas, t: &Theme, right: f32, y: f32, hits: &mut Hits) -> f32 {
    const H: f32 = 28.0;
    let (f, kf) = (panel::ui(t, t.fs_small, false), panel::num(t, t.fs_small, false));
    let (lw, kw) = (c.measure("AI", f), c.measure("tab", kf));
    let (bw, by) = (lw + kw + 34.0, y + (FIELD_H - H) / 2.0);
    let bx = right - bw;
    c.border(bx, by, bw, H, H / 2.0, 1.0, t.line_strong);
    c.text(bx + 13.0, by + H / 2.0, "AI", f, t.text);
    c.text(bx + 21.0 + lw, by + H / 2.0, "tab", kf, t.faint);
    hits.push(bx, by, bw, H, Hit::AskField);
    bw + 18.0
}

fn head(c: &mut Canvas, t: &Theme, title: &str, x: f32, y: f32, w: f32) {
    let f = panel::ui(t, t.fs_label, false);
    let s = panel::fit(c, &panel::label(t, title), f, w);
    c.text(x, y + 9.0, &s, f, t.muted);
}

/// The columns before anything is typed: apps, files (if there is room), what came in.
#[allow(clippy::too_many_arguments)]
fn idle(c: &mut Canvas, t: &Theme, app: &App, p: &Palette, v: &View, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let id = &p.idle;
    let files = id.list.len() > id.apps && w >= 900.0;
    let n = if files { 3.0 } else { 2.0 };
    let gap = 32.0;
    let cw = ((w - gap * (n - 1.0)) / n).floor();
    // Four tiles in a column this narrow would only show the start of each name: rows then.
    let narrow = cw < NARROW;
    id.narrow.set(narrow);
    id.no_files.set(!files);
    // The rows need less than half; the notifications take the rest.
    let cw = if narrow { (cw * 0.85).floor() } else { cw };
    let sel = (p.area == Area::Main).then_some(id.sel);
    let r = (t.radius * 0.8).min(12.0);
    // Often used apps.
    head(c, t, "Often used", x, y, cw);
    let top = y + 26.0;
    let tw = (cw - TILE_GAP * (palette::idle::COLS as f32 - 1.0)) / palette::idle::COLS as f32;
    let f = panel::ui(t, t.fs_small, false);
    let row_h = ((h - 26.0) / id.apps.max(1) as f32).clamp(28.0, FILE_H);
    for (i, e) in id.list[..id.apps].iter().enumerate().filter(|_| narrow) {
        let ry = top + i as f32 * row_h;
        if ry + row_h > y + h + 4.0 {
            break;
        }
        let on = sel == Some(i);
        if on {
            c.rrect(x - 10.0, ry, cw + 20.0, row_h, r, t.surface_hi);
        }
        let (my, size) = (ry + row_h / 2.0, 22.0);
        if !e.icon.is_some_and(|k| c.image(x, my - size / 2.0, size, size, 5.0, k)) {
            crate::frame::tile(app, c, t, x, my - size / 2.0, size, None, &e.title);
        }
        let s = panel::fit(c, &e.title, f, cw - size - 10.0);
        c.text(x + size + 10.0, my, &s, f, if on { t.text } else { t.muted });
        hits.push(x - 10.0, ry, cw + 20.0, row_h, Hit::Idle(i));
    }
    for (i, e) in id.list[..id.apps].iter().enumerate().filter(|_| !narrow) {
        let tx = x + (i % palette::idle::COLS) as f32 * (tw + TILE_GAP);
        let ty = top + (i / palette::idle::COLS) as f32 * (TILE_H + TILE_GAP);
        let on = sel == Some(i);
        c.rrect(tx, ty, tw, TILE_H, r, if on { t.surface_hi } else { t.surface_2 });
        c.border(tx, ty, tw, TILE_H, r, 1.0, if on { t.line_strong } else { t.line });
        let ix = tx + (tw - 32.0) / 2.0;
        if !e.icon.is_some_and(|k| c.image(ix, ty + 14.0, 32.0, 32.0, 6.0, k)) {
            crate::frame::tile(app, c, t, ix, ty + 14.0, 32.0, None, &e.title);
        }
        let s = panel::fit(c, &e.title, f, tw - 12.0);
        let sw = c.measure(&s, f);
        c.text(tx + (tw - sw) / 2.0, ty + 64.0, &s, f, if on { t.text } else { t.muted });
        hits.push(tx, ty, tw, TILE_H, Hit::Idle(i));
    }
    let mut cx = x + cw + gap;
    if files {
        c.rect(cx - gap / 2.0, y, 1.0, h, t.line);
        head(c, t, "Recent files", cx, y, cw);
        let bf = panel::ui(t, t.fs_body, false);
        for (i, e) in id.list.iter().enumerate().skip(id.apps) {
            let ry = top + (i - id.apps) as f32 * FILE_H;
            if ry + FILE_H > y + h + 4.0 {
                break;
            }
            let on = sel == Some(i);
            if on {
                c.rrect(cx - 10.0, ry, cw + 20.0, FILE_H, r, t.surface_hi);
            }
            let my = ry + FILE_H / 2.0;
            c.text(cx, my, e.glyph.unwrap_or(""), panel::icon(16.0), if on { t.accent } else { t.muted });
            let ww = c.measure(&e.group, f);
            c.text(cx + cw - ww, my, &e.group, f, t.faint);
            let room = cw - 30.0 - ww - 16.0;
            let name = panel::fit(c, &e.title, bf, room);
            let nw = c.text(cx + 30.0, my, &name, bf, t.text);
            if room - nw > 60.0 {
                let d = panel::fit(c, &e.detail, f, room - nw - 12.0);
                c.text(cx + 30.0 + nw + 12.0, my, &d, f, t.faint);
            }
            hits.push(cx - 10.0, ry, cw + 20.0, FILE_H, Hit::Idle(i));
        }
        cx += cw + gap;
    }
    c.rect(cx - gap / 2.0, y, 1.0, h, t.line);
    incoming(c, t, app, p, v, cx, y, x + w - cx, h, hits);
}

/// What needs the user (waiting agents) above the notifications.
#[allow(clippy::too_many_arguments)]
fn incoming(c: &mut Canvas, t: &Theme, app: &App, p: &Palette, v: &View, x: f32, y: f32, w: f32, h: f32, hits: &mut Hits) {
    let f = panel::ui(t, t.fs_small, false);
    let bf = panel::ui(t, t.fs_body, false);
    let mut cy = y;
    let waits = waiting_at(app);
    if !waits.is_empty() {
        head(c, t, "Needs you", x, cy, w);
        cy += 26.0;
        for i in waits.iter().take(3) {
            let s = &app.core.agents.list[*i];
            if p.area == Area::Right && app.ui.agent_sel == Some(*i) {
                c.rrect(x - 10.0, cy, w + 20.0, AGENT_H, (t.radius * 0.8).min(12.0), t.surface_hi);
            }
            c.rrect(x, cy + 11.0, 8.0, 8.0, 4.0, t.warn);
            let since = ago(s.since);
            let sw = c.measure(&since, f);
            c.text(x + w - sw, cy + 16.0, &since, f, t.faint);
            let who = panel::fit(c, &format!("{} · {}", crate::agents::project_of(s), crate::agents::harness(s)), bf, w - 36.0 - sw);
            c.text(x + 20.0, cy + 16.0, &who, bf, t.text);
            let what = panel::fit(c, &wish(app, s), f, w - 20.0);
            c.text(x + 20.0, cy + 36.0, &what, f, t.muted);
            hits.push(x - 10.0, cy, w + 20.0, AGENT_H, Hit::Agent(s.pid));
            cy += AGENT_H;
        }
        if waits.len() > 3 {
            c.text(x + 20.0, cy + 8.0, &format!("+ {} more in Agents", waits.len() - 3), f, t.muted);
            cy += 20.0;
        }
        cy += 12.0;
    }
    let items = crate::ui::feed(app);
    let room = y + h - cy;
    if items.is_empty() || room < 90.0 {
        app.ui.feed_rect.set([0.0; 4]);
        if waits.is_empty() {
            head(c, t, "Notifications", x, cy, w);
            c.text(x, cy + 44.0, "Nothing new.", bf, t.faint);
        }
        return;
    }
    // The feed pads itself: its text lines up with the column's heading.
    let (fx, fw) = (x - t.pad, w + 2.0 * t.pad);
    let sel = if p.area == Area::Right { v.sel } else { None };
    let mut fhits = Hits::default();
    panel::paint_feed(c, t, &items, sel, fx, cy - t.pad * 0.5, fw, room, &v.ru, &app.ui.feed, &mut fhits);
    hits_extend(hits, fhits);
    app.ui.feed_rect.set([fx, cy, fw, room]);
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
