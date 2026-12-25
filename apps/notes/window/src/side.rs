//! The right column: every note there is by its place, under it what is in the open one. The list begins at the same height
//! whatever is open, so it doesn't move under the pointer.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::SystemTime;

use luneo_kit::draw::{centred, fit, icon, ui};
use luneo_notes_store::{APPS, INBOX, Note, TERMINAL, task, text};
use luneo_render::Canvas;
use luneo_render::theme::Theme;

use crate::page::In;
use crate::switch::Scope;
use crate::view::{I_DELETE, I_FIND, I_MOVE, I_NEW, I_TASKS, place};
use crate::{Hit, Notes};

const LINE: f32 = 32.0;
const LABEL: f32 = 30.0;
/// The most of the column what is in the open note takes.
const LOW: f32 = 0.4;

/// The folders that have notes, with these (the newest first): the inbox, the user's own, terminals, apps.
fn groups(all: &[Note]) -> Vec<(&str, Vec<&Note>)> {
    let mut m: BTreeMap<(u8, String), (&str, Vec<&Note>)> = BTreeMap::new();
    for n in all {
        let f = n.folder();
        let beneath = |d: &str| f.strip_prefix(d).is_some_and(|r| r.is_empty() || r.starts_with('/'));
        let k = if f == INBOX { 0 } else if beneath(TERMINAL) { 2 } else if beneath(APPS) { 3 } else { 1 };
        m.entry((k, f.to_lowercase())).or_insert((f, Vec::new())).1.push(n);
    }
    m.into_values().collect()
}

fn sign(folder: &str) -> &'static str {
    match folder.split('/').next() {
        Some(INBOX) => "\u{f01c}",
        Some(TERMINAL) => "\u{f120}",
        Some(APPS) => "\u{f2d0}",
        _ => I_MOVE,
    }
}

/// How long ago, as short as it gets.
fn ago(t: SystemTime) -> String {
    let s = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{} min", s / 60),
        3600..86_400 => format!("{} h", s / 3600),
        86_400..2_592_000 => format!("{} d", s / 86_400),
        2_592_000..31_536_000 => format!("{} mo", s / 2_592_000),
        _ => format!("{} y", s / 31_536_000),
    }
}

/// The folders whose notes are folded away, kept from one window to the next.
fn file() -> PathBuf {
    luneo_proto::apps::dir("notes").join("folded.json")
}

pub fn folded() -> BTreeSet<String> {
    std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn fold(a: &mut Notes, folder: String) {
    if !a.folded.remove(&folder) {
        a.folded.insert(folder);
    }
    // One that is gone needn't be remembered.
    let there: BTreeSet<&str> = a.all.iter().map(Note::folder).collect();
    a.folded.retain(|f| there.contains(f.as_str()));
    let p = file();
    let r = std::fs::create_dir_all(p.parent().unwrap_or(&p)).and_then(|()| std::fs::write(&p, serde_json::to_vec(&a.folded).unwrap_or_default()));
    if let Err(e) = r {
        eprintln!("luneo-notes: {}: {e}", p.display());
    }
}

pub fn paint(a: &mut Notes, c: &mut Canvas, t: &Theme, [x, y, w, h]: [f32; 4]) {
    c.rect(x, y, 1.0, h, t.line);
    let (f, small) = (ui(t, t.fs_body, false), ui(t, t.fs_label, false));
    let (ix, iw) = (x + 12.0, w - 24.0);
    // Fixed at the bottom: the way to every other note.
    let foot = 138.0;
    // Beside the tasks of all notes only the way to the notes.
    let whole = a.tasks.is_some();
    let today = task::now().day;
    let tasks: Vec<(usize, String)> = if whole { Vec::new() } else { task::open(a.page.text()).into_iter().map(|t| (t.at, t.due.map_or(t.text.clone(), |d| format!("{} · {}", d.label(today), t.text)))).collect() };
    let tags = if whole { Vec::new() } else { text::tags(a.page.text()) };
    let high = |n: usize| if n == 0 { 0.0 } else { LABEL + n as f32 * LINE + 8.0 };
    let low = high(tasks.len()) + high(tags.len());
    let low_h = low.min((h - foot) * LOW);
    let view = h - foot - if low > 0.0 { low_h + 12.0 } else { 0.0 };
    a.low = (y + view, (low - low_h).max(0.0), a.low.2.clamp(0.0, (low - low_h).max(0.0)));
    let label = |c: &mut Canvas, cy: &mut f32, s: &str, n: Option<usize>| {
        let lw = c.text(ix + 10.0, *cy + 14.0, s, small, t.muted);
        if let Some(n) = n {
            c.text(ix + 10.0 + lw + 7.0, *cy + 14.0, &n.to_string(), small, t.faint);
        }
        *cy += LABEL;
    };
    let start = a.hits.len();
    c.clip(x + 1.0, y, w - 1.0, view);
    let mut cy = y + 14.0 - a.side_scroll;
    let seen = |cy: f32| cy + LINE > y && cy < y + view;
    if !a.all.is_empty() {
        label(c, &mut cy, "All notes", Some(a.all.len()));
    }
    for (folder, notes) in groups(&a.all) {
        let shut = a.folded.contains(folder);
        if seen(cy) {
            let my = cy + LINE / 2.0 - 1.0;
            let hit = Hit::Fold(folder.to_string());
            if a.hover.as_ref() == Some(&hit) {
                c.rrect(ix, cy, iw, LINE - 2.0, 7.0, t.surface_hi);
            }
            centred(c, ix + 12.0, my, if shut { "\u{f105}" } else { "\u{f107}" }, icon(12.0), t.faint);
            centred(c, ix + 30.0, my, sign(folder), icon(11.0), t.muted);
            let n = notes.len().to_string();
            let nw = c.measure(&n, small);
            c.text(ix + iw - 10.0 - nw, my, &n, small, t.faint);
            // Of a long path the end says more.
            let (mut p, room) = (place(folder), iw - 64.0 - nw);
            while c.measure(&p, f) > room
                && let Some((_, end)) = p.trim_start_matches("…/").split_once('/').filter(|e| !e.1.is_empty())
            {
                p = format!("…/{end}");
            }
            let p = fit(c, &p, f, room);
            c.text(ix + 43.0, my, &p, f, t.muted);
            a.hits.push([ix, cy, iw, LINE - 2.0], hit);
        }
        cy += LINE;
        for n in notes.into_iter().filter(|_| !shut) {
            if seen(cy) {
                let my = cy + LINE / 2.0 - 1.0;
                let hit = Hit::Open(n.path.clone());
                let open = !whole && a.open.path.as_ref() == Some(&n.path);
                if open || a.hover.as_ref() == Some(&hit) {
                    c.rrect(ix, cy, iw, LINE - 2.0, 7.0, if open { t.surface_2 } else { t.surface_hi });
                }
                if open {
                    c.rrect(ix, cy + 7.0, 3.0, LINE - 16.0, 1.5, t.accent);
                }
                let when = ago(n.changed);
                let ww = c.measure(&when, small);
                c.text(ix + iw - 10.0 - ww, my, &when, small, t.faint);
                let s = fit(c, &n.title, f, iw - 64.0 - ww);
                c.text(ix + 43.0, my, &s, f, t.text);
                a.hits.push([ix, cy, iw, LINE - 2.0], hit);
            }
            cy += LINE;
        }
    }
    if a.trash > 0 {
        cy += 12.0;
        if seen(cy) {
            let my = cy + LINE / 2.0 - 1.0;
            let hit = Hit::Switch(Some(Scope::Trash));
            if a.hover.as_ref() == Some(&hit) {
                c.rrect(ix, cy, iw, LINE - 2.0, 7.0, t.surface_hi);
            }
            centred(c, ix + 30.0, my, I_DELETE, icon(11.0), t.muted);
            c.text(ix + 43.0, my, "Trash", f, t.muted);
            let n = a.trash.to_string();
            let nw = c.measure(&n, small);
            c.text(ix + iw - 10.0 - nw, my, &n, small, t.faint);
            a.hits.push([ix, cy, iw, LINE - 2.0], hit);
        }
        cy += LINE;
    }
    cy += 8.0;
    c.unclip();
    a.hits.clip_since(start, [x, y, w, view]);
    a.side_max = (cy + a.side_scroll - y - view).max(0.0);
    a.side_scroll = a.side_scroll.min(a.side_max);
    if a.side_max > 0.0 {
        let k = view / (view + a.side_max);
        c.rrect(x + w - 6.0, y + a.side_scroll * k, 3.0, (view * k).max(24.0), 1.5, t.line_strong);
    }
    if low > 0.0 {
        let top = y + view;
        c.rect(ix, top, iw, 1.0, t.line);
        let area = [x + 1.0, top + 1.0, w - 1.0, low_h + 11.0];
        let start = a.hits.len();
        c.clip(area[0], area[1], area[2], area[3]);
        let mut cy = top + 6.0 - a.low.2;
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
        if !tasks.is_empty() {
            label(c, &mut cy, "Open in this note", None);
            for (at, s) in tasks {
                row(a, c, &mut cy, &s, Hit::Task(at), true);
            }
            cy += 8.0;
        }
        if !tags.is_empty() {
            label(c, &mut cy, "Tags in this note", None);
            for g in tags {
                row(a, c, &mut cy, &format!("#{g}"), Hit::In(In::Tag(g.clone())), false);
            }
        }
        c.unclip();
        a.hits.clip_since(start, area);
        if a.low.1 > 0.0 {
            let k = low_h / low;
            c.rrect(x + w - 6.0, top + 4.0 + a.low.2 * k, 3.0, (low_h * k).max(24.0), 1.5, t.line_strong);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_by_their_place() {
        let n = |p: &str| Note { path: p.into(), title: p.into(), preview: String::new(), tags: Vec::new(), changed: SystemTime::UNIX_EPOCH, text: String::new() };
        let all = ["Apps/mpv/a.md", "Terminal/p/b.md", "Garten/c.md", "Inbox/d.md", "Terminal/e.md", "f.md", "Terminal/p/g.md", "Terminals/h.md"].map(n);
        let g = groups(&all);
        assert_eq!(g.iter().map(|g| (g.0, g.1.len())).collect::<Vec<_>>(), [("Inbox", 1), ("", 1), ("Garten", 1), ("Terminals", 1), ("Terminal", 1), ("Terminal/p", 2), ("Apps/mpv", 1)]);
        assert_eq!(g[5].1[0].path, "Terminal/p/b.md", "in the order they came");
    }
}
