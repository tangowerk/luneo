//! Drawing one header bar (R3; look of mockups/r5-header variant E, KC 2026-12-16): left the path
//! as a breadcrumb, the folder's name (bold) and git, right the notes and the agent in small
//! capitals; a window without a folder shows its app (bold) and title. The focused window's bar has
//! an accent stripe on its left edge, an accent glow fading to the right and an accent line below. While Super is held the git and agent text give way to the
//! buttons. luneo-wm clips the bar with its window (rounded top corners).

use luneo_render::{Canvas, Font, Rgba};

use super::git::Git;
use crate::agents::Phase;
use crate::panel::{Hit, Hits};
use crate::theme::{ICON_FONT, Theme};

/// Bar height (logical px; 30 since mockups/r5-header, KC 2026-12-16).
pub const H: u32 = 30;
const PAD: f32 = 8.0;
const FS: f32 = 12.5;
/// The folder's (or app's) name.
const FS_NAME: f32 = 13.5;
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

/// A thin vertical divider centred on `cy`.
fn divider(c: &mut Canvas, t: &Theme, x: f32, cy: f32) {
    c.rect(x, cy - 7.0, 1.0, 14.0, t.line_strong);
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
    if bar.focused {
        // Variant E (mockups/r5-header): an accent glow that fades out to the right, a stripe on
        // the left edge and an accent line under the bar.
        let glow = w * 0.55;
        let n = 24;
        for i in 0..n {
            let a = 0.22 * (1.0 - i as f32 / n as f32);
            let Rgba(r, g, b, _) = t.accent;
            c.rect(glow * i as f32 / n as f32, 0.0, glow / n as f32 + 0.5, h, Rgba(r, g, b, (a * 255.0) as u8));
        }
        c.rrect(0.0, 6.0, 3.0, h - 12.0, 1.5, t.accent);
        c.rect(0.0, h - 2.0, w, 2.0, t.accent);
    } else {
        c.rect(0.0, h - 1.0, w, 1.0, t.line);
    }
    let cy = (h - 1.0) / 2.0;
    let regular = font(t, false);
    let name_f = crate::panel::ui(t, FS_NAME, true);
    let caps = crate::panel::ui(t, FS - 1.5, false);
    let mut x = PAD + 6.0;
    // Right side first (it keeps its room; the left side is cut).
    let mut right = w - PAD - 4.0;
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
            let word = word.to_uppercase();
            let ww = c.measure(&word, caps);
            let x0 = right - ww;
            c.text(x0, cy, &word, caps, col);
            let dot = if p == Phase::Done { t.faint } else { col };
            c.rrect(x0 - 13.0, cy - 3.5, 7.0, 7.0, 3.5, dot);
            right = x0 - 20.0;
        }
        if bar.notes > 0 && bar.folder.is_some() {
            if right < w - PAD - 4.0 {
                divider(c, t, right + 2.0, cy);
                right -= 10.0;
            }
            let s = format!("{GLYPH_NOTE} {}", bar.notes);
            let nw = c.measure(&s, regular);
            c.text(right - nw, cy, &s, regular, t.muted);
            right -= nw + 10.0;
        }
    }
    let room = |x: f32| (right - x).max(0.0);
    match &bar.folder {
        Some(folder) => {
            // The path up to the folder as a breadcrumb ("~/projects /"), then its name.
            let label = folder_label(folder);
            let parent = folder.trim_end_matches('/').rsplit_once('/').map(|(p, _)| p).filter(|p| !p.is_empty());
            if let Some(p) = parent.filter(|_| room(x) > 200.0) {
                let crumb = fit(c, &format!("{p} /"), regular, room(x) * 0.3);
                x += c.text(x, cy, &crumb, regular, t.faint) + 6.0;
            }
            let name = fit(c, &label, name_f, room(x));
            x += c.text(x, cy, &name, name_f, t.text) + 10.0;
            if let Some(g) = bar.git.as_ref().filter(|_| !bar.buttons && room(x) > 50.0) {
                divider(c, t, x - 1.0, cy);
                x += 10.0;
                x += c.text(x, cy, GLYPH_BRANCH, icon(), t.muted) + 5.0;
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
            let app = fit(c, &bar.app, name_f, room(x));
            x += c.text(x, cy, &app, name_f, t.text) + 10.0;
            if room(x) > 40.0 && !bar.title.is_empty() {
                divider(c, t, x - 1.0, cy);
                x += 10.0;
                let title = fit(c, &bar.title, regular, room(x));
                c.text(x, cy, &title, regular, t.muted);
            }
        }
    }
    // The whole bar is one region (hover opens the drop-down); buttons lie above it.
    hits.push_under(0.0, 0.0, w, h, Hit::HeaderBar(bar.id));
    hits
}
