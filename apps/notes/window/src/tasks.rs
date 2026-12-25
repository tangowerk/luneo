//! The open tasks of all notes, by when they are due, and a field for a new one.

use luneo_kit::draw::{fit, ui};
use luneo_kit::input::Input;
use luneo_kit::Cx;
use luneo_notes_store::Note;
use luneo_notes_store::task::{self, Now, Task};
use luneo_render::Canvas;
use luneo_render::theme::Theme;

use crate::{Hit, Notes};

#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    Label(&'static str),
    Task { path: String, title: String, task: Task },
}

pub struct Tasks {
    pub input: Input,
    pub rows: Vec<Row>,
    /// None: the field has the keyboard.
    pub sel: Option<usize>,
    pub scroll: f32,
    pub follow: bool,
}

const GROUPS: [&str; 6] = ["Overdue", "Today", "Tomorrow", "Next 7 days", "Later", "Without a date"];

fn group(t: &Task, n: Now) -> usize {
    match t.due {
        None => 5,
        Some(d) if d.over(n) => 0,
        Some(d) => match d.day - n.day {
            0 => 1,
            1 => 2,
            2..=7 => 3,
            _ => 4,
        },
    }
}

/// How many are open, and how many of them are for today or overdue.
pub fn count(notes: &[Note], n: Now) -> (usize, usize) {
    let all = notes.iter().flat_map(|x| task::open(&x.text));
    all.fold((0, 0), |(a, b), t| (a + 1, b + usize::from(t.due.is_some_and(|d| d.day <= n.day))))
}

fn rows(notes: &[Note], n: Now) -> Vec<Row> {
    // The notes come newest first; in one, the tasks keep their order.
    let mut all: Vec<(usize, &Note, Task)> = notes.iter().flat_map(|x| task::open(&x.text).into_iter().map(move |t| (group(&t, n), x, t))).collect();
    // Without a time after those with one.
    all.sort_by_key(|(g, _, t)| (*g, t.due.map(|d| (d.day, d.min.unwrap_or(u16::MAX)))));
    let mut out = Vec::new();
    let mut last = None;
    for (g, x, task) in all {
        if last != Some(g) {
            out.push(Row::Label(GROUPS[g]));
            last = Some(g);
        }
        out.push(Row::Task { path: x.path.clone(), title: x.title.clone(), task });
    }
    out
}

impl Tasks {
    pub fn new(notes: &[Note]) -> Tasks {
        Tasks { input: Input::new(1), rows: rows(notes, task::now()), sel: None, scroll: 0.0, follow: false }
    }

    pub fn fill(&mut self, notes: &[Note]) {
        self.rows = rows(notes, task::now());
        // The one below moves up under the cursor.
        if let Some(i) = self.sel {
            let is = |i: &usize| matches!(self.rows.get(*i), Some(Row::Task { .. }));
            self.sel = Some(i).filter(is).or_else(|| (i..self.rows.len()).find(is)).or_else(|| (0..i.min(self.rows.len())).rfind(is));
        }
    }

    pub fn step(&mut self, down: bool) {
        let is = |i: &usize| matches!(self.rows[*i], Row::Task { .. });
        self.sel = match (self.sel, down) {
            (None, true) => (0..self.rows.len()).find(is),
            (None, false) => None,
            (Some(i), true) => (i + 1..self.rows.len()).find(is).or(Some(i)),
            // Above the first one is the field.
            (Some(i), false) => (0..i.min(self.rows.len())).rfind(is),
        };
        self.follow = true;
    }
}

const ROW: f32 = 38.0;
const LABEL: f32 = 40.0;

pub fn paint(a: &mut Notes, cx: &mut Cx<Notes>, c: &mut Canvas, t: &Theme, [x, tw, pw, h]: [f32; 4]) {
    let now = task::now();
    let Some(s) = a.tasks.as_mut() else { return };
    c.text(x, 34.0, "Tasks", ui(t, 22.0, true), t.text);
    let (f, small) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false));
    let open = s.rows.iter().filter(|r| matches!(r, Row::Task { .. })).count();
    let n = format!("{open} open");
    let nw = c.measure(&n, small);
    c.text(x + tw - nw, 36.0, &n, small, t.muted);
    let field = [x, 60.0, tw, 40.0];
    let on = s.sel.is_none() && a.focused && a.switch.is_none();
    c.rrect(field[0], field[1], field[2], field[3], 9.0, t.surface_2);
    c.border(field[0], field[1], field[2], field[3], 9.0, 1.0, if on { t.accent } else { t.line_strong });
    s.input.paint(c, t, f, x + 14.0, 70.0, tw - 28.0, on, "New task, e.g. Call back @mon 10:00", t.text);
    a.hits.push(field, Hit::TaskField);
    let (top, view) = (112.0, (h - 112.0).max(0.0));
    let high = |r: &Row| if matches!(r, Row::Label(_)) { LABEL } else { ROW };
    let all: f32 = s.rows.iter().map(high).sum::<f32>() + 24.0;
    if std::mem::take(&mut s.follow) {
        let at: f32 = s.sel.map_or(0.0, |i| s.rows[..i].iter().map(high).sum());
        s.scroll = s.scroll.min((at - LABEL).max(0.0)).max(at + ROW + 12.0 - view);
    }
    s.scroll = s.scroll.clamp(0.0, (all - view).max(0.0));
    if s.rows.is_empty() {
        c.text(x, top + 30.0, "Nothing open. A task is a box in any note: - [ ] text @tomorrow", f, t.muted);
    }
    let start = a.hits.len();
    c.clip(0.0, top, pw, view);
    let mut y = top - s.scroll;
    for (i, r) in s.rows.iter().enumerate() {
        let rh = high(r);
        if y + rh > top && y < h {
            let cy = y + rh / 2.0;
            match r {
                Row::Label(l) => _ = c.text(x, cy + 6.0, l, ui(t, t.fs_small, true), if *l == GROUPS[0] { t.warn } else { t.muted }),
                Row::Task { title, task, .. } => {
                    let row = [x - 10.0, y, tw + 20.0, ROW];
                    let over = a.hover == Some(Hit::TaskRow(i)) || a.hover == Some(Hit::TaskBox(i));
                    if over || s.sel == Some(i) {
                        c.rrect(row[0], row[1] + 1.0, row[2], row[3] - 2.0, 8.0, t.surface_hi);
                    }
                    let b = [x, cy - 8.5, 17.0, 17.0];
                    c.border(b[0], b[1], b[2], b[3], 4.0, 1.5, if a.hover == Some(Hit::TaskBox(i)) { t.accent } else { t.muted });
                    let mut rx = x + tw;
                    if let Some(d) = task.due {
                        let l = d.label(now.day);
                        rx -= c.measure(&l, small);
                        c.text(rx, cy, &l, small, if d.over(now) { t.warn } else { t.accent });
                        rx -= 14.0;
                    }
                    let n = fit(c, title, small, tw * 0.28);
                    rx -= c.measure(&n, small);
                    c.text(rx, cy, &n, small, t.faint);
                    let s = fit(c, &task.text, f, (rx - x - 42.0).max(40.0));
                    c.text(x + 28.0, cy, &s, f, t.text);
                    a.hits.push(row, Hit::TaskRow(i));
                    a.hits.push([x - 10.0, y, 36.0, ROW], Hit::TaskBox(i));
                }
            }
        }
        y += rh;
    }
    c.unclip();
    a.hits.clip_since(start, [0.0, top, pw, view]);
    let _ = cx;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_steps() {
        let day = |n: i64| task::Due { day: task::now().day + n, min: None }.written();
        let text = format!("- [ ] ohne\n- [ ] fern {}\n- [ ] heute {}\n- [x] weg\n- [ ] alt {}\n- [ ] bald {}", day(30), day(0), day(-2), day(3));
        let n = Note { path: "a.md".into(), title: "A".into(), preview: String::new(), tags: vec![], changed: std::time::UNIX_EPOCH, text };
        let notes = [n];
        let mut t = Tasks::new(&notes);
        let said: Vec<String> = t.rows.iter().map(|r| match r {
            Row::Label(l) => l.to_string(),
            Row::Task { task, .. } => task.text.clone(),
        }).collect();
        assert_eq!(said, ["Overdue", "alt", "Today", "heute", "Next 7 days", "bald", "Later", "fern", "Without a date", "ohne"]);
        assert_eq!(count(&notes, task::now()), (5, 2));
        t.step(false);
        assert_eq!(t.sel, None);
        t.step(true);
        t.step(true);
        assert_eq!(t.sel, Some(3));
        t.fill(&[]);
        assert_eq!(t.sel, None);
        let mut t = Tasks::new(&notes);
        t.step(true);
        t.step(false);
        assert_eq!(t.sel, None, "back to the field");
    }
}
