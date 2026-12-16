//! Drawing one header bar (R3, mockups/r3-header variant A): left the folder (bold, in the accent
//! colour on the focused window) and git, right the notes and the agent; a window without a folder
//! shows its app (bold) and title. While Super is held the git and agent text give way to the
//! buttons. luneo-wm clips the bar with its window (rounded top corners).

use luneo_render::{Canvas, Font, Rgba};

use super::git::Git;
use crate::agents::Phase;
use crate::panel::{Hit, Hits};
use crate::theme::{ICON_FONT, Theme};

/// Bar height (logical px).
pub const H: u32 = 22;
const PAD: f32 = 8.0;
const FS: f32 = 11.5;
const GLYPH_DIR: &str = "\u{f024b}";
const GLYPH_APP: &str = "\u{f0379}";
const GLYPH_BRANCH: &str = "\u{e725}";
const GLYPH_NOTE: &str = "\u{f039e}";

/// A header's buttons (shown while Super is held, and in the drop-down).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Btn {
    Notes,
    AddNote,
    Folder,
    Move,
}

/// Everything one bar shows: what it was drawn from is its signature (repaint on change only).
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Bar {
    pub id: u32,
    /// `~` form.
    pub folder: Option<String>,
    pub git: Option<Git>,
    pub notes: usize,
    pub agent: Option<Phase>,
    pub app: String,
    pub title: String,
    pub focused: bool,
    pub buttons: bool,
}

/// "Needs you" yellow of the mockup per theme (the themes have no such token).
pub fn wait(t: &Theme) -> Rgba {
    match t.name {
        crate::theme::ThemeName::Ember => Rgba::hex(0xe6c20d),
        crate::theme::ThemeName::Lunar => Rgba::hex(0xe6d08a),
        crate::theme::ThemeName::Glass => Rgba::hex(0xffe08a),
    }
}

pub fn agent_word(p: Phase) -> Option<&'static str> {
    match p {
        Phase::Working => Some("working"),
        Phase::NeedsYou => Some("needs you"),
        Phase::Done => Some("idle"),
        Phase::Other => None,
    }
}

fn font(t: &Theme, strong: bool) -> Font {
    crate::panel::ui(t, FS, strong)
}

fn icon() -> Font {
    Font { family: ICON_FONT, size: FS + 1.0, weight: 400 }
}

/// `s` cut with "…" to fit `w`.
pub fn fit(c: &mut Canvas, s: &str, f: Font, w: f32) -> String {
    if w <= 0.0 {
        return String::new();
    }
    if c.measure(s, f) <= w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let t: String = chars[..mid].iter().collect::<String>() + "…";
        if c.measure(&t, f) <= w { lo = mid } else { hi = mid - 1 }
    }
    if lo == 0 { String::new() } else { chars[..lo].iter().collect::<String>() + "…" }
}

/// The folder's name as the bar shows it ("luneo" for ~/projects/luneo).
pub fn folder_label(folder: &str) -> String {
    crate::wsdir::label(folder)
}

/// A button's label.
pub fn btn_label(b: Btn, notes: usize) -> String {
    match b {
        Btn::Notes => format!("{GLYPH_NOTE} Notes {notes}"),
        Btn::AddNote => "+ Note".into(),
        Btn::Folder => "Folder ›".into(),
        Btn::Move => "Move ›".into(),
    }
}

/// The buttons a bar has: notes only with a folder (they belong to it).
pub fn buttons(bar: &Bar) -> Vec<Btn> {
    if bar.folder.is_some() { vec![Btn::Notes, Btn::AddNote, Btn::Folder, Btn::Move] } else { vec![Btn::Folder, Btn::Move] }
}

/// Draws a small button at `x` (vertically centred on `cy`); returns its width.
pub fn button(c: &mut Canvas, t: &Theme, x: f32, cy: f32, label: &str, hot: bool) -> f32 {
    let f = crate::panel::ui(t, 11.0, false);
    let w = c.measure(label, f) + 14.0;
    let (bg, fg) = if hot { (t.accent, t.on_accent) } else { (t.surface_hi, t.text) };
    c.rrect(x, cy - 9.0, w, 18.0, 4.0, bg);
    c.text(x + 7.0, cy, label, f, fg);
    w
}

pub fn paint(c: &mut Canvas, t: &Theme, bar: &Bar, w: f32, h: f32, hot: Option<Btn>) -> Hits {
    let mut hits = Hits::default();
    c.rect(0.0, 0.0, w, h, t.surface);
    c.rect(0.0, h - 1.0, w, 1.0, t.line);
    let cy = (h - 1.0) / 2.0;
    let (regular, bold) = (font(t, false), font(t, true));
    let mut x = PAD;
    // Right side first (it keeps its room; the left side is cut).
    let mut right = w - PAD;
    if bar.buttons {
        let bs = buttons(bar);
        let fb = crate::panel::ui(t, 11.0, false);
        let total: f32 = bs.iter().map(|b| c.measure(&btn_label(*b, bar.notes), fb) + 14.0 + 4.0).sum::<f32>() - 4.0;
        let mut bx = (right - total).max(x + 60.0);
        for b in bs {
            let bw = button(c, t, bx, cy, &btn_label(b, bar.notes), hot == Some(b));
            hits.push(bx, 0.0, bw, h, Hit::Header(bar.id, b));
            bx += bw + 4.0;
        }
        right = (right - total - 10.0).max(x);
    } else {
        if let Some(p) = bar.agent
            && let Some(word) = agent_word(p)
        {
            let col = match p {
                Phase::Working => t.accent,
                Phase::NeedsYou => wait(t),
                _ => t.muted,
            };
            let ww = c.measure(word, regular);
            let x0 = right - ww;
            c.text(x0, cy, word, regular, col);
            let dot = if p == Phase::Done { t.faint } else { col };
            c.rrect(x0 - 12.0, cy - 3.5, 7.0, 7.0, 3.5, dot);
            right = x0 - 20.0;
        }
        if bar.notes > 0 && bar.folder.is_some() {
            let s = format!("{GLYPH_NOTE} {}", bar.notes);
            let nw = c.measure(&s, regular);
            c.text(right - nw, cy, &s, regular, t.muted);
            right -= nw + 10.0;
        }
    }
    let room = |x: f32| (right - x).max(0.0);
    match &bar.folder {
        Some(folder) => {
            x += c.text(x, cy, GLYPH_DIR, icon(), t.muted) + 5.0;
            let name = fit(c, &folder_label(folder), bold, room(x));
            x += c.text(x, cy, &name, bold, if bar.focused { t.accent } else { t.text }) + 8.0;
            if let Some(g) = bar.git.as_ref().filter(|_| !bar.buttons && room(x) > 40.0) {
                x += c.text(x, cy, GLYPH_BRANCH, icon(), t.muted) + 4.0;
                let b = fit(c, &g.branch, regular, room(x) - 60.0);
                x += c.text(x, cy, &b, regular, t.text);
                if g.changed > 0 && room(x) > 30.0 {
                    x += c.text(x + 6.0, cy, &format!("±{}", g.changed), regular, wait(t)) + 6.0;
                }
                if g.ahead > 0 && room(x) > 30.0 {
                    c.text(x + 6.0, cy, &format!("↑{}", g.ahead), regular, t.muted);
                }
            }
        }
        None => {
            x += c.text(x, cy, GLYPH_APP, icon(), t.muted) + 5.0;
            let app = fit(c, &bar.app, bold, room(x));
            x += c.text(x, cy, &app, bold, if bar.focused { t.accent } else { t.text }) + 8.0;
            let title = fit(c, &bar.title, regular, room(x));
            c.text(x, cy, &title, regular, t.muted);
        }
    }
    // The whole bar is one region (hover opens the drop-down); buttons lie above it.
    hits.push_under(0.0, 0.0, w, h, Hit::HeaderBar(bar.id));
    hits
}
