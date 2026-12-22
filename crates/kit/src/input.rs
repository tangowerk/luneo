//! A text field: typing, selection, undo, wrapping, scrolling and drawing. One line or several.
//! The clipboard is the owner's: [`Edit`] says what a key asks for.

use luneo_render::theme::Theme;
use luneo_render::{Canvas, Font, Rgba};
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};

use crate::textedit::{Field, Layout, lines};

/// The most undo steps kept.
const UNDO: usize = 100;
/// Line height as a multiple of the font size.
const LINE: f32 = 1.4;

/// What a key did.
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    /// Not a key of the field.
    No,
    /// Cursor or selection moved.
    Moved,
    Changed,
    /// To be put on the clipboard (after a cut the text has changed too).
    Copy(String),
    Cut(String),
    /// The owner reads the clipboard and calls [`Input::insert`].
    Paste,
}

pub struct Input {
    pub field: Field,
    /// Longest text in characters.
    pub max: usize,
    /// Rows shown before it scrolls; 1: a single line without line breaks.
    pub rows: usize,
    lay: Layout,
    /// What `lay` was made for.
    laid: (String, f32),
    /// Text box of the last frame.
    at: [f32; 4],
    size: f32,
    scroll: usize,
    undo: Vec<Field>,
    redo: Vec<Field>,
    /// The last change was typing (goes into one undo step).
    typing: bool,
}

impl Input {
    pub fn new(rows: usize) -> Input {
        Input {
            field: Field::default(),
            max: 20_000,
            rows: rows.max(1),
            lay: Layout::default(),
            laid: (String::new(), -1.0),
            at: [0.0; 4],
            size: 14.0,
            scroll: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
        }
    }

    pub fn text(&self) -> &str {
        &self.field.text
    }

    /// Replaces everything (another chat's draft); nothing to undo.
    pub fn set(&mut self, text: &str) {
        self.field = Field::new(text);
        self.undo.clear();
        self.redo.clear();
        self.typing = false;
        self.scroll = 0;
    }

    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            self.undo.push(self.field.clone());
            if self.undo.len() > UNDO {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.typing = typing;
    }

    /// Inserts `s` at the cursor, over the selection.
    pub fn insert(&mut self, s: &str) {
        let s = if self.rows > 1 { lines(s) } else { lines(s).replace('\n', " ") };
        self.remember(false);
        self.field.insert(&s, self.max);
    }

    /// A key; `mods` as they are now. Enter, Tab and Escape are the owner's (Shift+Enter breaks a line).
    pub fn key(&mut self, e: &KeyEvent, mods: Modifiers) -> Edit {
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let before = self.field.text.len();
        match e.keysym {
            Keysym::Left if ctrl => self.field.word_left(shift),
            Keysym::Right if ctrl => self.field.word_right(shift),
            Keysym::Left => self.field.left(shift),
            Keysym::Right => self.field.right(shift),
            Keysym::Up | Keysym::Down if self.rows > 1 => self.field.vertical(&self.lay, e.keysym == Keysym::Down, shift),
            Keysym::Home if ctrl => self.field.text_start(shift),
            Keysym::End if ctrl => self.field.text_end(shift),
            Keysym::Home => self.field.home(&self.lay, shift),
            Keysym::End => self.field.end(&self.lay, shift),
            Keysym::BackSpace => {
                self.remember(false);
                self.field.backspace(ctrl);
                return if self.field.text.len() != before { Edit::Changed } else { Edit::Moved };
            }
            Keysym::Delete => {
                self.remember(false);
                self.field.delete(ctrl);
                return if self.field.text.len() != before { Edit::Changed } else { Edit::Moved };
            }
            Keysym::Return | Keysym::KP_Enter if shift && self.rows > 1 => {
                self.remember(false);
                self.field.insert("\n", self.max);
                return Edit::Changed;
            }
            Keysym::Insert if shift => return Edit::Paste,
            _ if ctrl && !mods.alt => return self.command(e.keysym, shift),
            _ => {
                let Some(t) = e.utf8.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) else { return Edit::No };
                if mods.logo {
                    return Edit::No;
                }
                // A new undo step at every word.
                self.remember(!t.starts_with(' ') && self.field.sel().is_none());
                self.field.insert(t, self.max);
                return Edit::Changed;
            }
        }
        self.typing = false;
        Edit::Moved
    }

    fn command(&mut self, k: Keysym, shift: bool) -> Edit {
        match k {
            Keysym::a => {
                self.field.select_all();
                Edit::Moved
            }
            Keysym::c | Keysym::x if self.field.sel().is_none() => Edit::No,
            Keysym::c => Edit::Copy(self.field.selected().to_string()),
            Keysym::x => {
                let s = self.field.selected().to_string();
                self.remember(false);
                self.field.insert("", self.max);
                Edit::Cut(s)
            }
            Keysym::v => Edit::Paste,
            Keysym::z | Keysym::Z | Keysym::y => {
                let back = k != Keysym::y && !shift;
                let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
                let Some(f) = from.pop() else { return Edit::Moved };
                to.push(std::mem::replace(&mut self.field, f));
                self.typing = false;
                Edit::Changed
            }
            _ => Edit::No,
        }
    }

    fn layout(&mut self, c: &mut Canvas, f: Font, w: f32) {
        if self.laid.1 != w || self.laid.0 != self.field.text || self.lay.is_empty() || self.size != f.size {
            // A single line never wraps, it scrolls sideways.
            let wrap = if self.rows > 1 { w } else { f32::MAX };
            self.lay = Layout::build(&self.field.text, wrap, |t| c.measure(t, f));
            self.laid = (self.field.text.clone(), w);
            self.size = f.size;
        }
    }

    /// Height it takes at width `w`.
    pub fn height(&mut self, c: &mut Canvas, f: Font, w: f32) -> f32 {
        self.layout(c, f, w);
        self.lay.lines.len().clamp(1, self.rows) as f32 * f.size * LINE
    }

    /// Draws the field at (`x`, `y`), `w` wide; `hint` while it is empty.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, c: &mut Canvas, t: &Theme, f: Font, x: f32, y: f32, w: f32, focused: bool, hint: &str, color: Rgba) {
        self.layout(c, f, w);
        let lh = f.size * LINE;
        let rows = self.lay.lines.len().clamp(1, self.rows);
        self.at = [x, y, w, rows as f32 * lh];
        let line = self.lay.line_of(self.field.cur);
        self.scroll = self.scroll.min(self.lay.lines.len() - rows).clamp((line + 1).saturating_sub(rows), line);
        if self.field.text.is_empty() {
            c.text(x, y + lh / 2.0, hint, f, t.faint);
        }
        let dx = self.shift(w);
        c.clip(x - 1.0, y, w + 2.0, rows as f32 * lh);
        for row in 0..rows {
            let k = row + self.scroll;
            let (s, e) = self.lay.lines[k];
            let top = y + row as f32 * lh;
            if let Some((a, b)) = self.field.sel()
                && a <= e
                && b >= s
                && focused
            {
                let x0 = self.x_in(k, a.max(s));
                // A selected line break shows as a little width.
                let x1 = if b > e { self.x_in(k, e) + 5.0 } else { self.x_in(k, b) };
                let mut sel = t.accent;
                sel.3 = 80;
                c.rrect(x - dx + x0, top + 1.0, (x1 - x0).max(0.0), lh - 2.0, 3.0, sel);
            }
            c.text(x - dx, top + lh / 2.0, &self.field.text[s..e], f, color);
            if focused && k == line {
                c.rect(x - dx + self.lay.x_of(self.field.cur), top + 2.0, 1.5, lh - 4.0, t.accent);
            }
        }
        c.unclip();
    }

    fn x_in(&self, k: usize, at: usize) -> f32 {
        self.lay.xs[k].iter().find(|b| b.0 >= at).or(self.lay.xs[k].last()).map_or(0.0, |b| b.1)
    }

    /// How far a single line is scrolled sideways, so the cursor stays in view.
    fn shift(&self, w: f32) -> f32 {
        if self.rows > 1 { 0.0 } else { (self.lay.x_of(self.field.cur) - w + 2.0).max(0.0) }
    }

    /// Whether a point is in the text box.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        crate::inside(self.at, x, y)
    }

    fn hit(&self, x: f32, y: f32) -> usize {
        let lh = self.size * LINE;
        let row = ((y - self.at[1]) / lh).floor().max(0.0) as usize + self.scroll;
        self.lay.at_x(row, x - self.at[0] + self.shift(self.at[2]))
    }

    /// A press in the field: 2 clicks select the word, 3 everything.
    pub fn press(&mut self, x: f32, y: f32, clicks: u32, shift: bool) {
        let at = self.hit(x, y);
        self.typing = false;
        match clicks {
            0 | 1 => self.field.set_cursor(at, shift),
            2 => {
                let end = self.field.word_end(at);
                self.field.set_cursor(self.field.word_start(end), false);
                self.field.set_cursor(end, true);
            }
            _ => self.field.select_all(),
        }
    }

    /// The pointer moved with the button held.
    pub fn drag(&mut self, x: f32, y: f32) {
        let at = self.hit(x, y);
        self.field.set_cursor(at, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(i: &mut Input, k: Keysym, t: Option<&str>, m: Modifiers) -> Edit {
        i.key(&KeyEvent { time: 0, raw_code: 0, keysym: k, utf8: t.map(str::to_string) }, m)
    }

    #[test]
    fn typing_undo_and_clipboard() {
        let none = Modifiers::default();
        let ctrl = Modifiers { ctrl: true, ..none };
        let mut i = Input::new(5);
        for ch in ["H", "a", "l", "l", "o", " ", "d", "u"] {
            assert_eq!(press(&mut i, Keysym::a, Some(ch), none), Edit::Changed);
        }
        assert_eq!(i.text(), "Hallo du");
        press(&mut i, Keysym::z, Some("\u{1a}"), ctrl);
        assert_eq!(i.text(), "Hallo ");
        press(&mut i, Keysym::y, None, ctrl);
        assert_eq!(i.text(), "Hallo du");
        press(&mut i, Keysym::a, Some("\u{1}"), ctrl);
        assert_eq!(press(&mut i, Keysym::x, None, ctrl), Edit::Cut("Hallo du".into()));
        assert_eq!(i.text(), "");
        assert_eq!(press(&mut i, Keysym::v, None, ctrl), Edit::Paste);
        i.insert("a\r\nb");
        assert_eq!(i.text(), "a\nb");
        assert_eq!(press(&mut i, Keysym::Return, Some("\r"), none), Edit::No);
        let mut one = Input::new(1);
        one.insert("a\nb");
        assert_eq!(one.text(), "a b");
    }
}
