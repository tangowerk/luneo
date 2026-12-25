//! Drawing of the window.

use std::time::SystemTime;

use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_kit::{Cx, Hits};
use luneo_notes_store::{SYSTEM, TERMINAL, task, text};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};

use crate::page::In;
use crate::switch::{Row, Scope};
use crate::{Hit, Notes};

/// Below this width there is no right column.
const NARROW: f32 = 860.0;
const SIDE: f32 = 290.0;
/// The widest text.
const TEXT: f32 = 680.0;
const TOP: f32 = 64.0;
const LINE: f32 = 32.0;

const I_NEW: &str = "\u{f067}";
const I_FIND: &str = "\u{f002}";
const I_MOVE: &str = "\u{f07b}";
const I_TASKS: &str = "\u{f046}";
const I_DELETE: &str = "\u{f1f8}";

pub fn side_width(w: f32) -> f32 {
    if w < NARROW { 0.0 } else { SIDE }
}

/// When a note was changed, in short.
fn when(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        86_400..172_800 => "yesterday".into(),
        172_800..604_800 => format!("{} days ago", s / 86_400),
        _ => text::day(t),
    }
}

fn place(folder: &str) -> String {
    // A directory as the terminal says it.
    if let Some(d) = folder.strip_prefix(TERMINAL).filter(|d| d.is_empty() || d.starts_with('/')) {
        return match d.strip_prefix('/').and_then(|d| d.strip_prefix(SYSTEM)) {
            Some("") => "/".into(),
            Some(d) if d.starts_with('/') => d.into(),
            _ => format!("~{d}"),
        };
    }
    let f = folder.strip_prefix("Apps/").unwrap_or(folder);
    if f.is_empty() { "Notes".into() } else { f.replace('/', " › ") }
}

pub fn paint(a: &mut Notes, cx: &mut Cx<Notes>, c: &mut Canvas, w: f32, h: f32) {
    let t = cx.theme;
    a.hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    let side = side_width(w);
    let pw = w - side;
    let pad = if pw < 560.0 { 22.0 } else { 48.0 };
    let tw = (pw - 2.0 * pad).min(TEXT);
    let x = (pw - tw) / 2.0;
    if a.tasks.is_some() {
        crate::tasks::paint(a, cx, c, &t, [x, tw, pw, h]);
    } else {
        text_page(a, cx, c, &t, [x, tw, pw, h]);
        head(a, c, &t, [x, tw, pw], side > 0.0);
    }
    if side > 0.0 {
        side_column(a, c, &t, [pw, 0.0, side, h]);
    }
    if let Some(n) = a.note.clone() {
        message(a, c, &t, &n, pw, h);
    }
    if a.switch.is_some() {
        switcher(a, cx, c, &t, w, h);
    }
    if a.help {
        help(c, &t, w, h);
    }
}

fn text_page(a: &mut Notes, cx: &mut Cx<Notes>, c: &mut Canvas, t: &Theme, [x, tw, pw, h]: [f32; 4]) {
    a.page.measure(c, t, tw);
    let view = h - TOP;
    // Room below the last line, so it needn't be written at the edge.
    a.max = (a.page.height + view * 0.4 - view).max(0.0);
    if std::mem::take(&mut a.follow) {
        let (top, bottom) = a.page.cursor();
        a.scroll = a.scroll.min(top - 12.0).max(bottom + 24.0 - view);
    }
    a.scroll = a.scroll.clamp(0.0, a.max);
    a.hits.push([0.0, TOP, pw, view], Hit::Text);
    let n = a.hits.len();
    c.clip(0.0, TOP, pw, view);
    let focused = a.focused && a.switch.is_none();
    let hint = if a.ready { "Write…" } else { "" };
    a.page.paint(c, t, x, TOP - a.scroll, tw, (TOP, view), focused, hint);
    c.unclip();
    for (r, h) in a.page.hits.iter() {
        // A press beside a box or a link still sets the cursor.
        a.hits.push(*r, Hit::In(h.clone()));
    }
    a.hits.clip_since(n, [0.0, TOP, pw, view]);
    if a.max > 0.0 {
        let k = view / (view + a.max);
        c.rrect(pw - 6.0, TOP + a.scroll * k, 3.0, (view * k).max(24.0), 1.5, t.line_strong);
    }
    let _ = cx;
}

/// The line over the text: where the note is, when it was changed, and what can be done with it.
fn head(a: &mut Notes, c: &mut Canvas, t: &Theme, [x, tw, pw]: [f32; 3], wide: bool) {
    c.rect(0.0, 0.0, pw, TOP - 8.0, t.surface);
    let f = ui(t, t.fs_small, false);
    let cy = 32.0;
    let mut bx = x + tw;
    let mut buttons = vec![(I_DELETE, Hit::Delete), (I_MOVE, Hit::Move)];
    if !wide {
        buttons.extend([(I_NEW, Hit::New), (I_TASKS, Hit::Tasks), (I_FIND, Hit::Switch(None))]);
    }
    for (g, hit) in buttons {
        bx -= 30.0;
        let on = a.hover.as_ref() == Some(&hit);
        if on {
            c.rrect(bx, cy - 14.0, 28.0, 28.0, 7.0, t.surface_hi);
        }
        centred(c, bx + 14.0, cy, g, icon(13.0), if on { t.text } else { t.muted });
        a.hits.push([bx, cy - 14.0, 28.0, 28.0], hit);
    }
    let p = place(&a.open.folder);
    let p = fit(c, &p, f, (bx - x - 110.0).max(40.0));
    let hit = Hit::Switch(Some(Scope::Folder(a.open.folder.clone())));
    let known = !a.open.folder.is_empty();
    let on = known && a.hover.as_ref() == Some(&hit);
    let pw = c.text(x, cy, &p, f, if on { t.accent } else { t.muted });
    if known {
        a.hits.push([x, cy - 12.0, pw, 24.0], hit);
    }
    let s = if a.open.path.is_none() { "new note".to_string() } else { when(a.open.changed) };
    let s = fit(c, &format!("  ·  {s}"), f, bx - x - pw - 10.0);
    c.text(x + pw, cy, &s, f, t.faint);
}

fn side_column(a: &mut Notes, c: &mut Canvas, t: &Theme, [x, y, w, h]: [f32; 4]) {
    c.rect(x, y, 1.0, h, t.line);
    let (f, small) = (ui(t, t.fs_body, false), ui(t, t.fs_label, false));
    let (ix, iw) = (x + 12.0, w - 24.0);
    // Fixed at the bottom: the way to every other note.
    let foot = 138.0;
    let start = a.hits.len();
    c.clip(x + 1.0, y, w - 1.0, h - foot);
    let mut cy = y + 14.0 - a.side_scroll;
    let label = |c: &mut Canvas, cy: &mut f32, s: &str| {
        c.text(ix + 10.0, *cy + 14.0, s, small, t.muted);
        *cy += 30.0;
    };
    let row = |a: &mut Notes, c: &mut Canvas, cy: &mut f32, s: &str, hit: Hit, tick: bool| {
        if a.hover.as_ref() == Some(&hit) {
            c.rrect(ix, *cy, iw, LINE - 2.0, 7.0, t.surface_hi);
        }
        let mut tx = ix + 10.0;
        if tick {
            c.border(tx, *cy + 8.0, 14.0, 14.0, 3.5, 1.5, t.muted);
            tx += 23.0;
        }
        let s = fit(c, s, f, ix + iw - tx - 8.0);
        c.text(tx, *cy + LINE / 2.0 - 1.0, &s, f, t.text);
        a.hits.push([ix, *cy, iw, LINE - 2.0], hit);
        *cy += LINE;
    };
    // Beside the tasks of all notes only the way to the notes.
    let whole = a.tasks.is_some();
    let today = task::now().day;
    let tasks: Vec<(usize, String)> = if whole { Vec::new() } else { task::open(a.page.text()).into_iter().map(|t| (t.at, t.due.map_or(t.text.clone(), |d| format!("{} · {}", d.label(today), t.text)))).collect() };
    if !tasks.is_empty() {
        label(c, &mut cy, "Open in this note");
        for (at, s) in tasks {
            row(a, c, &mut cy, &s, Hit::Task(at), true);
        }
        cy += 12.0;
    }
    let tags = if whole { Vec::new() } else { text::tags(a.page.text()) };
    if !tags.is_empty() {
        label(c, &mut cy, "Tags");
        for g in tags {
            row(a, c, &mut cy, &format!("#{g}"), Hit::In(In::Tag(g.clone())), false);
        }
        cy += 12.0;
    }
    let recent: Vec<(String, String)> = a.all.iter().filter(|n| whole || Some(&n.path) != a.open.path.as_ref()).take(12).map(|n| (n.title.clone(), n.path.clone())).collect();
    if !recent.is_empty() {
        label(c, &mut cy, "Recent");
        for (s, p) in recent {
            row(a, c, &mut cy, &s, Hit::Open(p), false);
        }
    }
    c.unclip();
    a.hits.clip_since(start, [x, y, w, h - foot]);
    a.side_max = (cy + a.side_scroll - y - (h - foot)).max(0.0);
    a.side_scroll = a.side_scroll.min(a.side_max);
    for (i, (g, s, k, hit)) in [(I_FIND, "Find or switch", "Ctrl+P", Hit::Switch(None)), (I_TASKS, "Tasks", "Ctrl+T", Hit::Tasks), (I_NEW, "New note", "Ctrl+N", Hit::New)].into_iter().enumerate() {
        let r = [ix, h - foot + 6.0 + i as f32 * 42.0, iw, 36.0];
        let on = a.hover.as_ref() == Some(&hit);
        c.rrect(r[0], r[1], r[2], r[3], 8.0, if on { t.surface_hi } else { t.surface_2 });
        c.border(r[0], r[1], r[2], r[3], 8.0, 1.0, t.line_strong);
        let my = r[1] + 18.0;
        centred(c, r[0] + 18.0, my, g, icon(12.0), t.muted);
        c.text(r[0] + 34.0, my, s, f, t.text);
        let kw = c.measure(k, small);
        c.text(r[0] + iw - 12.0 - kw, my, k, small, t.faint);
        a.hits.push(r, hit);
    }
}

fn message(a: &mut Notes, c: &mut Canvas, t: &Theme, n: &str, pw: f32, h: f32) {
    let f = ui(t, t.fs_body, false);
    let undo = if a.undo.is_some() { 70.0 } else { 0.0 };
    let s = fit(c, n, f, pw - 90.0 - undo);
    let w = c.measure(&s, f) + 32.0 + undo;
    let r = [(pw - w) / 2.0, h - 58.0, w, 40.0];
    c.rrect(r[0], r[1], r[2], r[3], 12.0, t.surface_hi);
    c.border(r[0], r[1], r[2], r[3], 12.0, 1.0, t.line_strong);
    c.text(r[0] + 16.0, r[1] + 20.0, &s, f, t.text);
    a.hits.push(r, Hit::ClearNote);
    if undo > 0.0 {
        c.text(r[0] + w - undo, r[1] + 20.0, "Undo", ui(t, t.fs_body, true), t.accent);
        a.hits.push([r[0] + w - undo - 8.0, r[1], undo + 8.0, 40.0], Hit::Undo);
    }
}

fn switcher(a: &mut Notes, cx: &mut Cx<Notes>, c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    let Some(s) = a.switch.as_mut() else { return };
    c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 110));
    a.hits.push([0.0, 0.0, w, h], Hit::Beside);
    let bw = 620.0f32.min(w - 32.0);
    let (x, y) = ((w - bw) / 2.0, (h * 0.1).max(16.0));
    const ROW: f32 = 44.0;
    const LABEL: f32 = 28.0;
    let high = |r: &Row| if matches!(r, Row::Label(_)) { LABEL } else { ROW };
    let all: f32 = s.rows.iter().map(high).sum();
    let list = all.min(h - 2.0 * y - 72.0).max(if s.rows.is_empty() { ROW } else { 0.0 });
    let bh = 60.0 + list + 10.0;
    c.rrect(x, y, bw, bh, 12.0, t.surface);
    c.border(x, y, bw, bh, 12.0, 1.0, t.line_strong);
    a.hits.push([x, y, bw, bh], Hit::Field);
    let f = ui(t, 16.0, false);
    let mut ix = x + 18.0;
    let chip = match &s.scope {
        _ if s.moving => Some("Move to".to_string()),
        Some(Scope::Folder(d)) => Some(place(d)),
        Some(Scope::Tag(g)) => Some(format!("#{g}")),
        Some(Scope::Trash) => Some("Deleted".into()),
        None => None,
    };
    if let Some(k) = chip {
        let cf = ui(t, t.fs_small, false);
        let k = fit(c, &k, cf, bw * 0.4);
        let kw = c.measure(&k, cf) + 18.0;
        c.rrect(ix, y + 17.0, kw, 26.0, 7.0, t.surface_hi);
        c.text(ix + 9.0, y + 30.0, &k, cf, t.accent);
        ix += kw + 10.0;
    }
    let hint = if s.moving { "Folder, or a new one" } else { "Find a note, #tag or folder" };
    s.input.paint(c, t, f, ix, y + 19.0, x + bw - 18.0 - ix, a.focused, hint, t.text);
    c.rect(x + 1.0, y + 59.0, bw - 2.0, 1.0, t.line);
    let top = y + 64.0;
    let max = (all - list).max(0.0);
    if std::mem::take(&mut s.follow) {
        let at: f32 = s.rows[..s.sel.min(s.rows.len())].iter().map(high).sum();
        // The label over the first row comes along.
        s.scroll = s.scroll.min((at - LABEL).max(0.0)).max(at + ROW - list);
    }
    s.scroll = s.scroll.clamp(0.0, max);
    let start = a.hits.len();
    c.clip(x, top, bw, list);
    let (tf, sf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
    if s.rows.is_empty() {
        c.text(x + 18.0, top + ROW / 2.0, "Nothing here", tf, t.muted);
    }
    let mut cy = top - s.scroll;
    for (i, r) in s.rows.iter().enumerate() {
        let rh = high(r);
        if cy + rh > top && cy < top + list {
            let my = cy + rh / 2.0;
            let (g, title, sub) = match r {
                Row::Label(l) => {
                    c.text(x + 18.0, my + 3.0, l, ui(t, t.fs_label, false), t.muted);
                    cy += rh;
                    continue;
                }
                Row::Note(p) => {
                    let n = a.all.iter().find(|n| n.path == *p);
                    ("\u{f15c}", n.map_or(p.clone(), |n| n.title.clone()), n.map_or(String::new(), |n| format!("{} · {}", place(n.folder()), when(n.changed))))
                }
                Row::Into(Scope::Tag(k), n) => ("\u{f02b}", format!("#{k}"), n.to_string()),
                Row::Into(Scope::Folder(d), n) => (I_MOVE, place(d), n.to_string()),
                Row::Into(Scope::Trash, n) => (I_DELETE, "Deleted notes".into(), format!("{n}, kept for 30 days")),
                Row::New(k) => (I_NEW, format!("New note “{k}”"), String::new()),
                Row::Move(d) => (I_MOVE, place(d), if a.folders.contains(d) || d == luneo_notes_store::INBOX { String::new() } else { "new folder".into() }),
                Row::Tasks(n) => (I_TASKS, "Tasks".into(), format!("{n} open")),
                Row::Restore(_, k) => (I_DELETE, k.clone(), "bring back".into()),
            };
            if i == s.sel || a.hover == Some(Hit::Row(i)) {
                c.rrect(x + 8.0, cy + 1.0, bw - 16.0, rh - 2.0, 8.0, t.surface_hi);
            }
            if i == s.sel {
                c.rrect(x + 8.0, cy + 10.0, 3.0, rh - 20.0, 1.5, t.accent);
            }
            centred(c, x + 31.0, my, g, icon(13.0), t.muted);
            let sw = c.measure(&sub, sf);
            let sub = if sw > bw * 0.45 { fit(c, &sub, sf, bw * 0.45) } else { sub };
            let sw = sw.min(bw * 0.45);
            c.text(x + bw - 20.0 - sw, my, &sub, sf, t.muted);
            let title = fit(c, &title, tf, bw - 90.0 - sw);
            c.text(x + 50.0, my, &title, tf, t.text);
            a.hits.push([x + 8.0, cy, bw - 16.0, rh], Hit::Row(i));
        }
        cy += rh;
    }
    c.unclip();
    a.hits.clip_since(start, [x, top, bw, list]);
    let _ = cx;
}

fn help(c: &mut Canvas, t: &Theme, w: f32, h: f32) {
    const KEYS: [(&str, &str); 13] = [
        ("Ctrl+P", "find or switch: notes, folders, #tags"),
        ("Ctrl+T", "tasks of all notes"),
        ("Ctrl+N", "new note beside this one"),
        ("Ctrl+Enter", "tick the box, or make one"),
        ("@mon 10:00", "behind a box: its date (@tomorrow, @28.12.)"),
        ("Tab · Shift+Tab", "list item deeper, or back"),
        ("Ctrl+B · Ctrl+I", "selection bold, italic"),
        ("Ctrl+Z · Ctrl+Y", "undo, redo"),
        ("Ctrl+M", "move the note to a folder"),
        ("Ctrl+Shift+D", "delete the note (kept for 30 days)"),
        ("Super+N", "quick note from anywhere"),
        ("# · - · - [ ] · >", "heading, list, box, quote"),
        ("F1", "these keys"),
    ];
    let (bw, bh) = (500.0f32.min(w - 24.0), KEYS.len() as f32 * 30.0 + 36.0);
    let (x, y) = ((w - bw) / 2.0, ((h - bh) / 2.0).max(8.0));
    c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 110));
    c.rrect(x, y, bw, bh, 12.0, t.surface);
    c.border(x, y, bw, bh, 12.0, 1.0, t.line_strong);
    for (i, (k, what)) in KEYS.iter().enumerate() {
        let cy = y + 33.0 + i as f32 * 30.0;
        c.text(x + 22.0, cy, k, ui(t, t.fs_body, true), t.text);
        let s = fit(c, what, ui(t, t.fs_body, false), bw - 190.0);
        c.text(x + 170.0, cy, &s, ui(t, t.fs_body, false), t.muted);
    }
}
