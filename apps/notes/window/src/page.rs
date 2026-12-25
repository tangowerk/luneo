//! The note being written: Markdown, styled while typing. The text stays plain; each line is laid out with the looks of
//! [`crate::md`], its marks only shown while the cursor is in it. A picture alone in its line is shown there.

use std::collections::HashMap;
use std::path::PathBuf;

use luneo_kit::Hits;
use luneo_kit::draw::{icon, ui};
use luneo_kit::textedit::{Field, Layout, lines};
use luneo_kit::window::keyboard::{KeyEvent, Keysym, Modifiers};
use luneo_kit::images::{Fit, Images, probe};
use luneo_notes_store::{Store, task, text};
use luneo_render::theme::{ICON_FONT, Theme};
use luneo_render::{Canvas, Font, Rgba, SpanStyle};
use unicode_segmentation::UnicodeSegmentation;

use crate::format::{self, Format};
use crate::md::{self, BOLD, ITALIC, Kind, Look, STRUCK};

/// The most undo steps kept.
const UNDO: usize = 200;
const SIZE: f32 = 15.0;
/// The highest a picture is shown.
const TALL: f32 = 460.0;
/// The longest note in characters.
pub const MAX: usize = 400_000;

/// What a key did.
#[derive(Debug, PartialEq)]
pub enum Did {
    No,
    Moved,
    Changed,
    Copy(String),
    Cut(String),
    Paste,
}

/// A piece drawn in one go: byte range in the line, look, x.
#[derive(Clone)]
struct Piece(usize, usize, Look, f32);

/// One row of a wrapped line.
#[derive(Clone)]
struct Row {
    from: usize,
    to: usize,
    /// x of every cluster boundary, by byte in the line.
    xs: Vec<(usize, f32)>,
    pieces: Vec<Piece>,
}

/// A laid out line, kept as long as its text and width stay.
#[derive(Clone)]
struct Para {
    kind: Kind,
    left: f32,
    row_h: f32,
    above: f32,
    rows: Vec<Row>,
    links: Vec<(usize, usize, String)>,
    /// The picture under its rows, with its size.
    pic: Option<(PathBuf, f32, f32)>,
}

impl Para {
    /// The room the picture takes.
    fn below(&self) -> f32 {
        self.pic.as_ref().map_or(0.0, |p| p.2 + 16.0)
    }
}

/// Finds the pictures of the note.
#[derive(Default)]
pub struct Pictures {
    pub store: Option<Store>,
    /// Where the note is.
    pub folder: String,
    /// File and size in pixels by link; None: there is none.
    #[allow(clippy::type_complexity)]
    known: HashMap<String, Option<(PathBuf, u32, u32)>>,
}

impl Pictures {
    fn get(&mut self, link: &str) -> Option<(PathBuf, u32, u32)> {
        if let Some(p) = self.known.get(link) {
            return p.clone();
        }
        let p = self.store.as_ref().and_then(|s| s.picture(&self.folder, link)).and_then(|p| probe(&p).map(|(w, h)| (p, w, h)));
        self.known.insert(link.into(), p.clone());
        p
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    text: String,
    code: bool,
    marks: bool,
}

/// Where a line begins in the text, its top, and its layout.
struct Placed {
    at: usize,
    y: f32,
    p: Para,
}

/// What a click in the text means besides placing the cursor.
#[derive(Clone, Debug, PartialEq)]
pub enum In {
    /// The box of the line that begins at this byte.
    Tick(usize),
    Link(String),
    Tag(String),
    /// Two clicks open it.
    Picture(PathBuf),
}

#[derive(Default)]
pub struct Page {
    pub field: Field,
    undo: Vec<Field>,
    redo: Vec<Field>,
    typing: bool,
    /// Something was typed since the cursor came into its line.
    fresh: bool,
    lay: Layout,
    /// Top and height of each row of `lay`.
    rows: Vec<(f32, f32)>,
    paras: Vec<Placed>,
    kept: HashMap<Key, Para>,
    width: f32,
    pub height: f32,
    stale: bool,
    /// Text box of the last frame, unscrolled.
    at: (f32, f32),
    pub hits: Hits<In>,
    pub pics: Pictures,
}

fn heading(n: u8) -> f32 {
    [26.0, 20.0, 17.0][usize::from(n.clamp(1, 3)) - 1]
}

fn font(t: &Theme, kind: Kind, look: Look) -> Font {
    match (kind, look) {
        (Kind::Code, _) | (_, Look::Code) => Font { family: ICON_FONT, size: SIZE - 2.0, weight: 400 },
        (Kind::Heading(n), _) => ui(t, heading(n), true),
        _ => ui(t, SIZE, matches!(look, Look::Text(s) if s & BOLD != 0)),
    }
}

/// Where a place of `old` is in `new`: after the same text, before the same text, or in the same line.
fn moved(old: &str, new: &str, at: usize) -> usize {
    if new.starts_with(&old[..at]) {
        return at;
    }
    if new.ends_with(&old[at..]) {
        return new.len() - (old.len() - at);
    }
    if old.matches('\n').count() != new.matches('\n').count() {
        return new.floor_char_boundary(at);
    }
    let (n, col) = (old[..at].matches('\n').count(), at - old[..at].rfind('\n').map_or(0, |i| i + 1));
    let l = new.split('\n').nth(n).unwrap_or("");
    l.as_ptr() as usize - new.as_ptr() as usize + l.floor_char_boundary(col)
}

/// The formats that have a key, with Ctrl.
fn by_key(k: Keysym, shift: bool) -> Option<Format> {
    Some(match k {
        Keysym::b => Format::Bold,
        Keysym::i => Format::Italic,
        Keysym::X | Keysym::x if shift => Format::Struck,
        Keysym::e => Format::Code,
        Keysym::l => Format::Link,
        Keysym::_1 => Format::Heading(1),
        Keysym::_2 => Format::Heading(2),
        Keysym::_3 => Format::Heading(3),
        _ => return None,
    })
}

/// Lays one line out at width `w`. `measure`: the width of a text in a look.
fn para(l: &str, code: bool, marks: bool, w: f32, mut measure: impl FnMut(&str, Kind, Look) -> f32) -> Para {
    let p = md::parse(l, code);
    let deep = l[..p.indent].chars().map(|c| if c == '\t' { 2.0 } else { 1.0 }).sum::<f32>().min(16.0) * 11.0;
    let left = match p.kind {
        Kind::Bullet => deep + 18.0,
        Kind::Box(_) => deep + 28.0,
        Kind::Number => deep,
        Kind::Quote => 16.0,
        Kind::Code => 12.0,
        _ => 0.0,
    };
    let (row_h, above) = match p.kind {
        Kind::Heading(n) => (heading(n) * 1.35, if n == 1 { 6.0 } else { 14.0 }),
        Kind::Box(_) => (SIZE * 1.8, 0.0),
        Kind::Code => (SIZE * 1.45, 0.0),
        _ => (SIZE * 1.6, 0.0),
    };
    let w = (w - left).max(60.0);
    // A list's own mark is drawn as a bullet or a box and never as text; a number is its own mark.
    let drawn_mark = matches!(p.kind, Kind::Bullet | Kind::Box(_));
    let shown = |r: &md::Run| match r.look {
        Look::Mark if r.from == 0 && p.body > 0 => p.kind == Kind::Number || marks && !drawn_mark,
        Look::Mark => marks,
        _ => true,
    };
    let mut rows = vec![Row { from: 0, to: 0, xs: vec![(0, 0.0)], pieces: Vec::new() }];
    let mut x = 0.0;
    for r in &p.runs {
        let s = &l[r.from..r.to];
        if !shown(r) {
            let row = rows.last_mut().expect("a row");
            row.xs.extend(s.grapheme_indices(true).map(|(i, g)| (r.from + i + g.len(), x)));
            row.to = r.to;
            continue;
        }
        let bar = measure("|", p.kind, r.look);
        for (i, word) in s.split_word_bound_indices() {
            // Trailing white space may measure as nothing: the difference to a marker.
            let mut wide = |t: &str| measure(&format!("{t}|"), p.kind, r.look) - bar;
            let ww = wide(word);
            let at = r.from + i;
            let space = word.chars().all(char::is_whitespace);
            if x + ww > w && x > 0.0 && !space {
                rows.push(Row { from: at, to: at, xs: vec![(at, 0.0)], pieces: Vec::new() });
                x = 0.0;
            }
            let (x0, mut done) = (x, 0.0);
            for (k, g) in word.grapheme_indices(true) {
                let mut to = wide(&word[..k + g.len()]);
                // A word longer than the row breaks anywhere.
                if x0 == 0.0 && to - done > w && to > done && k > 0 && !space {
                    let here = at + k;
                    rows.push(Row { from: here, to: here, xs: vec![(here, 0.0)], pieces: Vec::new() });
                    done = wide(&word[..k]);
                    to = to.max(done);
                }
                let row = rows.last_mut().expect("a row");
                x = x0 + to - done;
                let from = at + k;
                match row.pieces.last_mut() {
                    Some(q) if q.2 == r.look && q.1 == from => q.1 = from + g.len(),
                    _ => row.pieces.push(Piece(from, from + g.len(), r.look, row.xs.last().map_or(0.0, |b| b.1))),
                }
                row.to = from + g.len();
                row.xs.push((row.to, x));
            }
        }
    }
    Para { kind: p.kind, left, row_h, above, rows, links: p.links, pic: None }
}

impl Page {
    pub fn set(&mut self, text: &str) {
        let field = Field { text: text.to_string(), cur: 0, anchor: 0 };
        let mut pics = std::mem::take(&mut self.pics);
        pics.known.clear();
        *self = Page { field, stale: true, pics, ..Page::default() };
    }

    /// The text changed outside: the cursor stays about where it was.
    pub fn follow(&mut self, text: &str) {
        let at = moved(&self.field.text, text, self.field.cur);
        self.remember(false);
        self.field.text = text.to_string();
        self.field.set_cursor(at, false);
        self.stale = true;
    }

    /// Fonts or colours are other ones now.
    pub fn themed(&mut self) {
        self.kept.clear();
        self.stale = true;
    }

    /// The note lies in `folder` now, or files changed: its pictures are looked for again.
    pub fn look_again(&mut self, folder: &str) {
        self.pics.folder = folder.into();
        self.pics.known.clear();
        self.themed();
    }

    /// Looks again for pictures that weren't there.
    pub fn retry(&mut self) {
        if self.pics.known.values().any(Option::is_none) {
            self.pics.known.clear();
            self.themed();
        }
    }

    /// What a button over the text does. False: nothing here it could be done to.
    pub fn format(&mut self, f: Format) -> bool {
        let (a, b) = self.span();
        let Some((t, a, b)) = format::apply(&self.field.text, a, b, f).filter(|r| r.0.len() <= MAX) else { return false };
        self.remember(false);
        self.field.text = t;
        self.field.set_cursor(a, false);
        self.field.set_cursor(b, true);
        (self.stale, self.fresh) = (true, true);
        true
    }

    pub fn active(&self, f: Format) -> bool {
        let (a, b) = self.span();
        format::active(&self.field.text, a, b, f)
    }

    fn span(&self) -> (usize, usize) {
        self.field.sel().unwrap_or((self.field.cur, self.field.cur))
    }

    /// Puts a line of its own under the cursor's, or into it when it is empty; `apart`: with an empty one before it.
    pub fn put_line(&mut self, s: &str, apart: bool) {
        self.field.set_cursor(self.span().1, false);
        let (a, b) = self.line();
        let t = &self.field.text;
        let empty = t[a..b].trim().is_empty();
        let from = if empty { a } else { b };
        let bare = if empty { t[..a].strip_suffix('\n').is_none_or(|t| t.is_empty() || t.ends_with('\n')) } else { false };
        let lead = match (empty, apart && !bare) {
            (true, false) => "",
            (true, true) | (false, false) => "\n",
            (false, true) => "\n\n",
        };
        // Writing goes on in the line after it.
        let next = t[b..].starts_with('\n');
        self.replace(from, b, &format!("{lead}{s}{}", if next { "" } else { "\n" }));
        let at = from + lead.len() + s.len() + 1;
        self.field.set_cursor(at.min(self.field.text.len()), false);
    }

    /// The selection as the text of a link to `url`. False: nothing in one line is selected.
    pub fn link_to(&mut self, url: &str) -> bool {
        let Some((a, b)) = self.field.sel() else { return false };
        let s = &self.field.text[a..b];
        if s.contains(['\n', '[', ']']) || s.trim().is_empty() || !md::parse(s, false).links.is_empty() {
            return false;
        }
        let new = format!("[{s}]({url})");
        self.replace(a, b, &new);
        self.field.set_cursor(a + new.len(), false);
        true
    }

    pub fn text(&self) -> &str {
        &self.field.text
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

    fn line_no(&self) -> usize {
        self.field.text[..self.field.cur].matches('\n').count()
    }

    /// Writes a date out that was typed in words into line `n`. True: there was one.
    fn settle_line(&mut self, n: usize) -> bool {
        self.fresh = false;
        let Some(l) = self.field.text.split('\n').nth(n) else { return false };
        if !matches!(md::parse(l, false).kind, Kind::Box(_)) {
            return false;
        }
        let Some(new) = task::settle(l, task::now()) else { return false };
        let a = l.as_ptr() as usize - self.field.text.as_ptr() as usize;
        self.replace(a, a + l.len(), &new);
        true
    }

    /// The same for the line the cursor is in, when nothing more is typed there. True: the text changed.
    pub fn settle(&mut self) -> bool {
        self.fresh && self.settle_line(self.line_no())
    }

    /// Puts the cursor at a byte of the text.
    pub fn go(&mut self, at: usize) {
        let mut at = at.min(self.field.text.len());
        while !self.field.text.is_char_boundary(at) {
            at -= 1;
        }
        self.field.set_cursor(at, false);
        self.stale = true;
    }

    pub fn insert(&mut self, s: &str) {
        self.fresh = true;
        self.remember(false);
        self.field.insert(&lines(s), MAX);
        self.stale = true;
    }

    /// The line the cursor is in.
    fn line(&self) -> (usize, usize) {
        self.line_at(self.field.cur)
    }

    fn line_at(&self, at: usize) -> (usize, usize) {
        let t = &self.field.text;
        (t[..at].rfind('\n').map_or(0, |i| i + 1), t[at..].find('\n').map_or(t.len(), |i| at + i))
    }

    /// Replaces a range as one step; the cursor keeps its place in what follows.
    fn replace(&mut self, a: usize, b: usize, s: &str) {
        self.remember(false);
        let cur = self.field.cur;
        self.field.text.replace_range(a..b, s);
        let at = if cur >= b { cur - b + a + s.len() } else { cur.min(a + s.len()) };
        self.field.set_cursor(at, false);
        self.stale = true;
    }

    /// Ticks the box of the line at `at` (or gives it one).
    pub fn tick(&mut self, at: usize) {
        let (a, b) = self.line_at(at.min(self.field.text.len()));
        let new = md::toggled(&self.field.text[a..b]);
        self.replace(a, b, &new);
    }

    fn enter(&mut self) {
        let (a, _) = self.line();
        let code = luneo_notes_store::text::lines(&self.field.text[..self.field.cur]).last().is_some_and(|l| l.1);
        let before = &self.field.text[a..self.field.cur];
        match md::go_on(before).filter(|_| self.field.sel().is_none() && !code) {
            Some(Some(next)) => self.insert(&format!("\n{next}")),
            // An empty item: the list ends here.
            Some(None) => self.replace(a, self.field.cur, ""),
            None => self.insert("\n"),
        }
    }

    /// Tab: a list's line goes deeper or comes back.
    fn shift(&mut self, back: bool) {
        let (a, b) = self.line();
        let l = self.field.text[a..b].to_string();
        let list = matches!(md::parse(&l, false).kind, Kind::Bullet | Kind::Box(_) | Kind::Number);
        if back {
            let n = l.len() - l.trim_start_matches(' ').len();
            if n > 0 {
                self.replace(a, a + n.min(2), "");
            }
        } else if list {
            self.replace(a, a, "  ");
        } else {
            self.insert("  ");
        }
    }

    pub fn key(&mut self, e: &KeyEvent, m: Modifiers, view: f32) -> Did {
        let n = self.line_no();
        let did = self.act(e, m, view);
        let typed = matches!(did, Did::Changed | Did::Cut(_));
        self.fresh |= typed && !matches!(e.keysym, Keysym::z | Keysym::Z | Keysym::y);
        // The line is done: its date is written out.
        if self.fresh && self.line_no() != n && self.settle_line(n) && did == Did::Moved {
            return Did::Changed;
        }
        did
    }

    fn act(&mut self, e: &KeyEvent, m: Modifiers, view: f32) -> Did {
        let (ctrl, shift) = (m.ctrl, m.shift);
        let len = self.field.text.len();
        let f = &mut self.field;
        match e.keysym {
            Keysym::Left if ctrl => f.word_left(shift),
            Keysym::Right if ctrl => f.word_right(shift),
            Keysym::Left => f.left(shift),
            Keysym::Right => f.right(shift),
            Keysym::Up | Keysym::Down => f.vertical(&self.lay, e.keysym == Keysym::Down, shift),
            Keysym::Page_Up | Keysym::Page_Down => {
                let n = (view / (SIZE * 1.8)) as usize;
                for _ in 0..n.max(1) {
                    f.vertical(&self.lay, e.keysym == Keysym::Page_Down, shift);
                }
            }
            Keysym::Home if ctrl => f.text_start(shift),
            Keysym::End if ctrl => f.text_end(shift),
            Keysym::Home => f.home(&self.lay, shift),
            Keysym::End => f.end(&self.lay, shift),
            Keysym::BackSpace | Keysym::Delete => {
                self.remember(false);
                if e.keysym == Keysym::Delete { self.field.delete(ctrl) } else { self.field.backspace(ctrl) }
                self.stale = true;
                return if self.field.text.len() != len { Did::Changed } else { Did::Moved };
            }
            Keysym::Return | Keysym::KP_Enter if ctrl => {
                self.tick(self.field.cur);
                return Did::Changed;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.enter();
                return Did::Changed;
            }
            Keysym::Tab | Keysym::ISO_Left_Tab if !ctrl => {
                self.shift(shift || e.keysym == Keysym::ISO_Left_Tab);
                return Did::Changed;
            }
            Keysym::Insert if shift => return Did::Paste,
            _ if ctrl && !m.alt => return self.command(e.keysym, shift),
            _ => {
                let Some(t) = e.utf8.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control)) else { return Did::No };
                if m.logo {
                    return Did::No;
                }
                self.remember(!t.starts_with(' ') && self.field.sel().is_none());
                self.field.insert(t, MAX);
                self.stale = true;
                return Did::Changed;
            }
        }
        self.typing = false;
        self.stale = true;
        Did::Moved
    }

    fn command(&mut self, k: Keysym, shift: bool) -> Did {
        match k {
            Keysym::a => self.field.select_all(),
            Keysym::c | Keysym::x if !shift && self.field.sel().is_none() => return Did::No,
            Keysym::c => return Did::Copy(self.field.selected().to_string()),
            Keysym::x if !shift => {
                let s = self.field.selected().to_string();
                self.insert("");
                return Did::Cut(s);
            }
            Keysym::v => return Did::Paste,
            _ if by_key(k, shift).is_some_and(|f| self.format(f)) => return Did::Changed,
            Keysym::z | Keysym::Z | Keysym::y => {
                let back = k != Keysym::y && !shift;
                let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
                let Some(f) = from.pop() else { return Did::Moved };
                to.push(std::mem::replace(&mut self.field, f));
                self.typing = false;
                self.stale = true;
                return Did::Changed;
            }
            _ => return Did::No,
        }
        self.stale = true;
        Did::Moved
    }

    /// Lays the text out for width `w`; only lines that changed are measured.
    fn layout(&mut self, w: f32, mut measure: impl FnMut(&str, Kind, Look) -> f32) {
        if !self.stale && self.width == w {
            return;
        }
        if self.width != w {
            self.kept.clear();
        }
        (self.width, self.stale) = (w, false);
        let (ca, cb) = self.field.sel().unwrap_or((self.field.cur, self.field.cur));
        let mut kept = HashMap::new();
        self.paras.clear();
        self.rows.clear();
        let mut lay = Layout::default();
        let (mut at, mut y, mut code) = (0, 0.0, false);
        for l in self.field.text.split('\n') {
            let fence = l.trim_start().starts_with("```");
            let in_code = code || fence;
            code ^= fence;
            let end = at + l.len();
            let k = Key { text: l.to_string(), code: in_code, marks: ca <= end && cb >= at };
            let p = self.kept.remove(&k).or_else(|| kept.get(&k).cloned()).unwrap_or_else(|| {
                let pic = if in_code { None } else { text::picture(l).and_then(|u| self.pics.get(u)) };
                // One that can't be shown is its text.
                let mut p = para(l, in_code, k.marks || pic.is_none() && text::picture(l).is_some(), w, &mut measure);
                if let Some((f, pw, ph)) = pic {
                    let z = (w / pw as f32).min(TALL / ph as f32).min(1.0);
                    p.pic = Some((f, (pw as f32 * z).max(1.0), (ph as f32 * z).max(1.0)));
                    if !k.marks {
                        p.row_h = 0.0;
                    }
                }
                p
            });
            if y > 0.0 {
                y += p.above;
            }
            let top = y;
            for (i, r) in p.rows.iter().enumerate() {
                lay.lines.push((at + r.from, at + r.to));
                lay.xs.push(r.xs.iter().map(|b| (at + b.0, b.1 + p.left)).collect());
                lay.soft.push(i + 1 < p.rows.len());
                self.rows.push((y, p.row_h));
                y += p.row_h;
            }
            y += p.below();
            self.paras.push(Placed { at, y: top, p: p.clone() });
            kept.insert(k, p);
            at = end + 1;
        }
        self.kept = kept;
        self.lay = lay;
        self.height = y;
    }

    /// Top and bottom of the cursor's row.
    pub fn cursor(&self) -> (f32, f32) {
        self.rows.get(self.lay.line_of(self.field.cur)).map_or((0.0, SIZE), |r| (r.0, r.0 + r.1))
    }

    pub fn measure(&mut self, c: &mut Canvas, t: &Theme, w: f32) {
        self.layout(w, |s, k, l| c.measure(s, font(t, k, l)));
    }

    /// Draws what of the text lies in `view` (y, height); (`x`, `y`) is where its first row goes.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, view: (f32, f32), focused: bool, hint: &str, images: &Images) {
        self.measure(c, t, w);
        self.at = (x, y);
        self.hits = Hits::default();
        if self.field.text.is_empty() {
            c.text(x, y + self.rows.first().map_or(12.0, |r| r.1 / 2.0), hint, ui(t, SIZE, false), t.faint);
        }
        let seen = |top: f32, h: f32| y + top + h > view.0 && y + top < view.0 + view.1;
        if let Some((a, b)) = self.field.sel() {
            for (k, &(s, e)) in self.lay.lines.iter().enumerate() {
                let (top, h) = self.rows[k];
                if a > e || b < s || !seen(top, h) {
                    continue;
                }
                let x0 = self.x_in(k, a.max(s));
                let x1 = if b > e { self.x_in(k, e) + 5.0 } else { self.x_in(k, b) };
                c.rrect(x + x0, y + top + 1.0, (x1 - x0).max(0.0), h - 2.0, 3.0, Rgba(t.accent.0, t.accent.1, t.accent.2, 80));
            }
        }
        let text = &self.field.text;
        let now = task::now();
        let late = |s: &str| task::due_in(s).is_some_and(|d| d.2.over(now));
        for q in &self.paras {
            let p = &q.p;
            let h = p.row_h * p.rows.len() as f32;
            if !seen(q.y, h + p.below()) {
                continue;
            }
            if let Some((f, w, h2)) = &p.pic {
                let r = [x, y + q.y + h + 6.0, *w, *h2];
                let key = images.file_fit(f, Fit::Contain);
                if !c.image(r[0], r[1], r[2], r[3], 6.0, key) {
                    c.rrect(r[0], r[1], r[2], r[3], 6.0, t.surface_2);
                    let (iw, ih) = c.image_px(r[2], r[3]);
                    if images.is_failed((key, iw, ih)) {
                        luneo_kit::draw::centred(c, x + w / 2.0, r[1] + h2 / 2.0, "Can't be shown", ui(t, SIZE, false), t.muted);
                    }
                }
                if focused && p.row_h > 0.0 {
                    c.border(r[0], r[1], r[2], r[3], 6.0, 1.5, t.accent);
                }
                self.hits.push(r, In::Picture(f.clone()));
            }
            let (top, mid) = (y + q.y, y + q.y + p.row_h / 2.0);
            match p.kind {
                Kind::Bullet => c.rrect(x + p.left - 12.0, mid - 2.5, 5.0, 5.0, 2.5, t.accent),
                Kind::Box(on) => {
                    let r = [x + p.left - 27.0, mid - 8.5, 17.0, 17.0];
                    if on {
                        c.rrect(r[0], r[1], r[2], r[3], 4.0, t.accent);
                        luneo_kit::draw::centred(c, r[0] + 8.5, mid, "\u{f00c}", icon(10.0), t.on_accent);
                    } else {
                        c.border(r[0], r[1], r[2], r[3], 4.0, 1.5, t.muted);
                    }
                    self.hits.push([r[0] - 4.0, r[1] - 4.0, 25.0, 25.0], In::Tick(q.at));
                }
                Kind::Quote => c.rect(x, top, 3.0, h, t.line_strong),
                Kind::Code => c.rect(x, top, w, h, t.surface_2),
                Kind::Rule if p.rows[0].pieces.is_empty() => c.rect(x, mid, w, 1.0, t.line_strong),
                _ => {}
            }
            for (i, r) in p.rows.iter().enumerate() {
                let cy = mid + i as f32 * p.row_h;
                for &Piece(a, b, look, px) in &r.pieces {
                    let s = &text[q.at + a..q.at + b];
                    let f = font(t, p.kind, look);
                    let col = match look {
                        Look::Due if p.kind == Kind::Box(false) && late(s) => t.warn,
                        Look::Due if p.kind == Kind::Box(true) => t.faint,
                        Look::Tag | Look::Link | Look::Due => t.accent,
                        Look::Mark => t.faint,
                        Look::Text(s) if s & STRUCK != 0 => t.muted,
                        _ if p.kind == Kind::Box(true) => t.faint,
                        _ if p.kind == Kind::Quote => t.muted,
                        _ => t.text,
                    };
                    let px = x + p.left + px;
                    let pw = r.xs.iter().find(|q| q.0 >= b).map_or(0.0, |q| q.1 + p.left + x) - px;
                    if look == Look::Code && p.kind != Kind::Code {
                        c.rrect(px - 2.0, cy - 10.0, pw + 4.0, 20.0, 4.0, t.surface_hi);
                    }
                    let style = if let Look::Text(s) = look { s } else { 0 };
                    if style & ITALIC != 0 {
                        let st = SpanStyle { bold: style & BOLD != 0, italic: true, underline: false, color: col };
                        c.rich_at(px, cy - f.size * 0.65, &[(s, st)], f, None, 1.3);
                    } else {
                        c.text(px, cy, s, f, col);
                    }
                    let r = [px, cy - p.row_h / 2.0, pw, p.row_h];
                    match look {
                        Look::Text(s) if s & STRUCK != 0 => c.rect(px, cy, pw, 1.0, col),
                        Look::Link => {
                            c.rect(px, cy + 9.0, pw, 1.0, col);
                            // The whole address, also when it goes on in the next row.
                            if let Some(l) = p.links.iter().find(|l| l.0 <= a && b <= l.1) {
                                self.hits.push(r, In::Link(l.2.clone()));
                            }
                        }
                        Look::Tag => self.hits.push(r, In::Tag(s[1..].to_lowercase())),
                        _ => {}
                    }
                    if p.kind == Kind::Box(true) && style & STRUCK == 0 {
                        c.rect(px, cy + 1.0, pw, 1.0, t.faint);
                    }
                }
            }
        }
        if focused {
            let k = self.lay.line_of(self.field.cur);
            if let Some(&(top, h)) = self.rows.get(k) {
                let ch = (h * 0.8).min(30.0);
                c.rect(x + self.lay.x_of(self.field.cur), y + top + (h - ch) / 2.0, 1.5, ch, t.accent);
            }
        }
    }

    fn x_in(&self, k: usize, at: usize) -> f32 {
        self.lay.xs[k].iter().find(|b| b.0 >= at).or(self.lay.xs[k].last()).map_or(0.0, |b| b.1)
    }

    fn place(&self, x: f32, y: f32) -> usize {
        let y = y - self.at.1;
        let k = self.rows.iter().rposition(|r| r.0 <= y).unwrap_or(0);
        self.lay.at_x(k, x - self.at.0)
    }

    /// 2 clicks select the word, 3 the line.
    pub fn press(&mut self, x: f32, y: f32, clicks: u32, shift: bool) {
        let at = self.place(x, y);
        (self.typing, self.stale) = (false, true);
        match clicks {
            0 | 1 => self.field.set_cursor(at, shift),
            2 => {
                let word = self.field.text.split_word_bound_indices().find(|(i, w)| i + w.len() > at).map_or((at, at), |(i, w)| (i, i + w.len()));
                self.field.set_cursor(word.0, false);
                self.field.set_cursor(word.1, true);
            }
            _ => {
                let (a, b) = self.line_at(at);
                self.field.set_cursor(a, false);
                self.field.set_cursor(b, true);
            }
        }
    }

    pub fn drag(&mut self, x: f32, y: f32) {
        let at = self.place(x, y);
        self.field.set_cursor(at, true);
        self.stale = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ten pixels per character.
    fn laid(text: &str, cur: usize, w: f32) -> Page {
        let mut p = Page::default();
        p.set(text);
        p.field.set_cursor(cur, false);
        p.layout(w, |s, _, _| s.chars().count() as f32 * 10.0);
        p
    }

    fn rows(p: &Page) -> Vec<&str> {
        p.lay.lines.iter().map(|l| &p.field.text[l.0..l.1]).collect()
    }

    #[test]
    fn wraps_at_words_and_long_words_anywhere() {
        assert_eq!(rows(&laid("aaa bbb ccc", 0, 80.0)), ["aaa bbb ", "ccc"]);
        assert_eq!(rows(&laid("abcdefghijklmnop", 0, 60.0)), ["abcdef", "ghijkl", "mnop"]);
        assert_eq!(rows(&laid("a\n\nb", 0, 100.0)), ["a", "", "b"]);
        assert_eq!(rows(&laid("", 0, 100.0)), [""]);
    }

    #[test]
    fn marks_only_show_where_the_cursor_is() {
        let t = "**ab** c\nx";
        // Hidden marks have no width: the text begins at 0.
        let away = laid(t, t.len(), 500.0);
        assert_eq!(away.lay.xs[0].last().unwrap().1, 40.0);
        let there = laid(t, 0, 500.0);
        assert_eq!(there.lay.xs[0].last().unwrap().1, 80.0);
        // Every cluster boundary has a place either way.
        assert_eq!(away.lay.xs[0].len(), there.lay.xs[0].len());
    }

    #[test]
    fn every_cursor_place_is_reachable() {
        let t = "# Kopf\n- [ ] Käsekuchen backen und **sofort** essen 👩‍👩‍👧\n\n```\ncode #x\n```\n1. `a`";
        let mut p = laid(t, 0, 120.0);
        let mut n = 0;
        while p.field.cur < t.len() {
            let before = p.field.cur;
            p.field.right(false);
            assert!(p.field.cur > before);
            p.stale = true;
            p.layout(120.0, |s, _, _| s.chars().count() as f32 * 10.0);
            let k = p.lay.line_of(p.field.cur);
            assert!(p.lay.xs[k].iter().any(|b| b.0 == p.field.cur), "byte {} has no place", p.field.cur);
            n += 1;
        }
        assert!(n > 60);
    }

    #[test]
    fn dates_are_written_out_when_the_line_is_done() {
        let mut p = laid("- [ ] a @+0\nplain @+0", 11, 500.0);
        assert!(!p.settle(), "nothing was typed");
        p.fresh = true;
        assert!(p.settle());
        let l = format!("- [ ] a {}", task::Due { day: task::now().day, min: None }.written());
        assert_eq!((p.text(), p.field.cur), (format!("{l}\nplain @+0").as_str(), l.len()));
        p.fresh = true;
        assert!(!p.settle_line(1), "only in a box");
        assert!(!p.settle_line(7));
    }

    #[test]
    fn lists_boxes_and_undo() {
        let mut p = laid("- [ ] a", 7, 500.0);
        p.enter();
        assert_eq!(p.text(), "- [ ] a\n- [ ] ");
        p.enter();
        assert_eq!(p.text(), "- [ ] a\n");
        p.tick(0);
        assert_eq!((p.text(), p.field.cur), ("- [x] a\n", 8));
        p.command(Keysym::z, false);
        assert_eq!(p.text(), "- [ ] a\n");
        let mut p = laid("- a", 3, 500.0);
        p.shift(false);
        assert_eq!(p.text(), "  - a");
        p.shift(true);
        assert_eq!(p.text(), "- a");
        p.field.select_all();
        p.format(Format::Bold);
        assert_eq!(p.text(), "- **a**");
        p.format(Format::Bold);
        assert_eq!(p.text(), "- a");
        p.command(Keysym::z, false);
        p.command(Keysym::z, false);
        assert_eq!((p.text(), p.field.sel()), ("- a", Some((0, 3))), "each press is one step");
    }

    #[test]
    fn the_cursor_stays_when_the_text_changes_elsewhere() {
        for (old, new, at) in [("a|b", "abc", 1), ("x\na|b", "xyz\nab", 5), ("x\na|b\nc", "xyz\nab\ncd", 5), ("x\nabc|\nc", "y\na\nd", 3), ("a\nb|", "c", 1), ("a\nb|c\nd", "x\nü\ny", 2)] {
            let cur = old.find('|').unwrap();
            assert_eq!(moved(&old.replace('|', ""), new, cur), at, "{old}");
        }
    }

    #[test]
    fn lines_of_their_own() {
        let put = |t: &str, cur: usize, apart: bool| {
            let mut p = laid(t, cur, 500.0);
            p.put_line("X", apart);
            let mut s = p.text().to_string();
            s.insert(p.field.cur, '|');
            s
        };
        assert_eq!(put("", 0, true), "X\n|");
        assert_eq!(put("ab", 1, false), "ab\nX\n|");
        assert_eq!(put("ab", 1, true), "ab\n\nX\n|");
        assert_eq!(put("ab\n", 3, true), "ab\n\nX\n|");
        assert_eq!(put("ab\n\nc", 3, true), "ab\n\nX\n|c");
        assert_eq!(put("ab\nc", 0, false), "ab\nX\n|c");
        let mut p = laid("ein Wort", 4, 500.0);
        assert!(!p.link_to("https://a.de"));
        p.field.set_cursor(8, true);
        assert!(p.link_to("https://a.de"));
        assert_eq!(p.text(), "ein [Wort](https://a.de)");
    }

    #[test]
    fn a_picture_that_is_not_there_is_text() {
        let p = laid("a\n![](x.png)", 0, 500.0);
        assert_eq!((p.rows.len(), p.paras[1].p.rows[0].pieces.len()), (2, 1));
    }
}
