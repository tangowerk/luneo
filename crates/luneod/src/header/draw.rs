//! Drawing one header bar (look of mockups/r6-header variant I1 "paper", KC 2026-12-17): a light
//! bar with dark text. Left the path as a breadcrumb, the folder's name (bold), git, the workspace
//! with its monitor and how long the window is open; right the notes, the agent in small capitals
//! and the window buttons (float, fullscreen, close). A window without a folder shows its app
//! (bold) and title. The focused window's bar has an accent stripe on its left edge and an accent
//! line below, the others are a little greyer. While Super is held git and the rest give way to
//! the folder buttons. luneo-wm clips the bar with its window (rounded top corners).

use luneo_render::{Canvas, Font, Rgba};

use super::git::Git;
use crate::agents::Phase;
use crate::panel::{Hit, Hits};
use crate::theme::{ICON_FONT, Theme};

/// Bar height (logical px; 44 since mockups/r6-header, KC 2026-12-17).
pub const H: u32 = 44;
const PAD: f32 = 8.0;
const FS: f32 = 14.0;
/// Workspace, time, git.
const FS_META: f32 = 12.5;
/// The folder's (or app's) name.
const FS_NAME: f32 = 15.5;
const GLYPH_MONITOR: &str = "\u{f0379}";
const GLYPH_CLOCK: &str = "\u{f0150}";
const GLYPH_FLOAT: &str = "\u{f05b2}";
const GLYPH_FULL: &str = "\u{f0293}";
const GLYPH_CLOSE: &str = "\u{f0156}";
const GLYPH_HIDE: &str = "\u{f0143}";
/// Window buttons: width, height, gap.
const WB: (f32, f32, f32) = (32.0, 30.0, 2.0);
const GLYPH_BRANCH: &str = "\u{e725}";
const GLYPH_NOTE: &str = "\u{f039e}";

/// A header's buttons (shown while Super is held, and in the drop-down).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Btn {
    Notes,
    AddNote,
    Folder,
    Move,
    /// The window buttons at the right end.
    Float,
    Full,
    Close,
    /// Hides the header shown on demand (`[look] header = "hidden"`).
    Hide,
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
    /// Shown on demand: the bar has a hide button at its right end.
    pub hide: bool,
    /// "DP-2 · 3": its monitor and workspace.
    pub ws: String,
    /// "2 h 14 min": since luneod first saw it.
    pub since: String,
}

/// The paper look's colours per theme (mockups/r6-header): bar, text, secondary, faint.
pub struct Paper {
    pub bar: Rgba,
    pub dim_bar: Rgba,
    pub ink: Rgba,
    pub ink2: Rgba,
    pub ink3: Rgba,
    pub line: Rgba,
    /// Git changes / "needs you" on paper (the themes' yellow is too light there).
    pub warm: Rgba,
}

fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Rgba(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), m(a.3, b.3))
}

pub fn paper(t: &Theme) -> Paper {
    use crate::theme::ThemeName::*;
    let (bar, ink, ink2, ink3) = match t.name {
        Ember => (Rgba::hex(0xe9e3d6), Rgba::hex(0x14120f), Rgba::hex(0x5c564b), Rgba::hex(0x8a8374)),
        Lunar => (Rgba::hex(0xe8e9ec), Rgba::hex(0x131417), Rgba::hex(0x555860), Rgba::hex(0x868a93)),
        Glass => (Rgba(244, 246, 252, 240), Rgba::hex(0x0e1220), Rgba::hex(0x4c5266), Rgba::hex(0x7d8399)),
    };
    Paper {
        bar,
        dim_bar: mix(bar, Rgba(136, 136, 136, bar.3), 0.28),
        ink,
        ink2,
        ink3,
        line: Rgba(ink.0, ink.1, ink.2, 46),
        warm: Rgba::hex(0x8a6d00),
    }
}

/// "2 h 14 min" / "38 min" / "1 d 3 h".
pub fn since_text(secs: u64) -> String {
    let m = secs / 60;
    match m {
        0 => "just now".into(),
        1..60 => format!("{m} min"),
        60..1440 => format!("{} h {} min", m / 60, m % 60),
        _ => format!("{} d {} h", m / 1440, m % 1440 / 60),
    }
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
fn divider(c: &mut Canvas, p: &Paper, x: f32, cy: f32) {
    c.rect(x, cy - 8.0, 1.0, 16.0, p.line);
}

/// A button's label.
pub fn btn_label(b: Btn, notes: usize) -> String {
    match b {
        Btn::Notes => format!("{GLYPH_NOTE} Notes {notes}"),
        Btn::AddNote => "+ Note".into(),
        Btn::Folder => "Folder ›".into(),
        Btn::Move => "Move ›".into(),
        Btn::Float => GLYPH_FLOAT.into(),
        Btn::Full => GLYPH_FULL.into(),
        Btn::Close => GLYPH_CLOSE.into(),
        Btn::Hide => GLYPH_HIDE.into(),
    }
}

/// The buttons a bar has: notes only with a folder (they belong to it).
pub fn buttons(bar: &Bar) -> Vec<Btn> {
    if bar.folder.is_some() { vec![Btn::Notes, Btn::AddNote, Btn::Folder, Btn::Move] } else { vec![Btn::Folder, Btn::Move] }
}

/// Draws a small button at `x` (vertically centred on `cy`); returns its width. Dark buttons for
/// the drop-down (`paper` None), ink on paper in the bar.
pub fn button(c: &mut Canvas, t: &Theme, x: f32, cy: f32, label: &str, hot: bool, paper: Option<&Paper>) -> f32 {
    let f = crate::panel::ui(t, 12.0, false);
    let w = c.measure(label, f) + 16.0;
    let (bg, fg) = match (hot, paper) {
        (true, _) => (t.accent, t.on_accent),
        (false, Some(p)) => (Rgba(p.ink.0, p.ink.1, p.ink.2, 26), p.ink),
        (false, None) => (t.surface_hi, t.text),
    };
    c.rrect(x, cy - 11.0, w, 22.0, 5.0, bg);
    c.text(x + 8.0, cy, label, f, fg);
    w
}

pub fn paint(c: &mut Canvas, t: &Theme, bar: &Bar, w: f32, h: f32, hot: Option<Btn>) -> Hits {
    let mut hits = Hits::default();
    let p = paper(t);
    c.rect(0.0, 0.0, w, h, if bar.focused { p.bar } else { p.dim_bar });
    if bar.focused {
        // Variant I1 (mockups/r6-header): an accent stripe on the left edge, an accent line below.
        c.rect(0.0, 0.0, 5.0, h, t.accent);
        c.rect(0.0, h - 3.0, w, 3.0, t.accent);
    } else {
        c.rect(0.0, h - 1.0, w, 1.0, p.line);
    }
    let cy = (h - 1.0) / 2.0;
    let regular = font(t, false);
    let meta = crate::panel::ui(t, FS_META, false);
    let name_f = crate::panel::ui(t, FS_NAME, true);
    let caps = crate::panel::ui(t, FS - 2.5, true);
    let glyph = Font { family: ICON_FONT, size: FS_META + 1.5, weight: 400 };
    let mut x = PAD + 10.0;
    // Right side first (it keeps its room; the left side is cut). The window buttons at the end.
    let mut right = w - PAD + 2.0;
    let wglyph = Font { family: ICON_FONT, size: 15.0, weight: 400 };
    let wbs: &[Btn] = if bar.hide { &[Btn::Hide, Btn::Close, Btn::Full, Btn::Float] } else { &[Btn::Close, Btn::Full, Btn::Float] };
    for &b in wbs {
        let bx = right - WB.0;
        if bx < x + 120.0 {
            break;
        }
        let on = hot == Some(b);
        if on {
            let bg = if b == Btn::Close { t.warn } else { Rgba(p.ink.0, p.ink.1, p.ink.2, 30) };
            c.rrect(bx, cy - WB.1 / 2.0, WB.0, WB.1, 6.0, bg);
        }
        let fg = if on && b == Btn::Close { Rgba::hex(0xffffff) } else { p.ink2 };
        let label = btn_label(b, 0);
        let gw = c.measure(&label, wglyph);
        c.text(bx + (WB.0 - gw) / 2.0, cy, &label, wglyph, fg);
        hits.push(bx, 0.0, WB.0, h, Hit::Header(bar.id, b));
        right = bx - WB.2;
    }
    right -= 10.0;
    if bar.buttons {
        let bs = buttons(bar);
        let fb = crate::panel::ui(t, 12.0, false);
        let total: f32 = bs.iter().map(|b| c.measure(&btn_label(*b, bar.notes), fb) + 16.0 + 4.0).sum::<f32>() - 4.0;
        let mut bx = (right - total).max(x + 60.0);
        for b in bs {
            let bw = button(c, t, bx, cy, &btn_label(b, bar.notes), hot == Some(b), Some(&p));
            hits.push(bx, 0.0, bw, h, Hit::Header(bar.id, b));
            bx += bw + 4.0;
        }
        right = (right - total - 10.0).max(x);
    } else {
        if let Some(ph) = bar.agent
            && let Some(word) = agent_word(ph)
        {
            let col = match ph {
                Phase::Working => mix(t.accent, p.ink, 0.25),
                Phase::NeedsYou => p.warm,
                _ => p.ink3,
            };
            let word = word.to_uppercase();
            let ww = c.measure(&word, caps);
            let x0 = right - ww;
            c.text(x0, cy, &word, caps, col);
            let dot = match ph {
                Phase::Working => t.accent,
                Phase::NeedsYou => wait(t),
                _ => p.ink3,
            };
            c.rrect(x0 - 14.0, cy - 4.0, 8.0, 8.0, 4.0, dot);
            right = x0 - 24.0;
        }
        if bar.notes > 0 && bar.folder.is_some() {
            let s = format!("{GLYPH_NOTE} {}", bar.notes);
            let nw = c.measure(&s, meta);
            c.text(right - nw, cy, &s, meta, p.ink3);
            right -= nw + 12.0;
        }
    }
    let room = |x: f32| (right - x).max(0.0);
    match &bar.folder {
        Some(folder) => {
            // The path up to the folder as a breadcrumb ("~/projects /"), then its name.
            let label = folder_label(folder);
            let parent = folder.trim_end_matches('/').rsplit_once('/').map(|(p, _)| p).filter(|p| !p.is_empty());
            if let Some(par) = parent.filter(|_| room(x) > 260.0) {
                let crumb = fit(c, &format!("{par} /"), regular, room(x) * 0.3);
                x += c.text(x, cy, &crumb, regular, p.ink3) + 7.0;
            }
            let name = fit(c, &label, name_f, room(x));
            x += c.text(x, cy, &name, name_f, p.ink) + 12.0;
            if let Some(g) = bar.git.as_ref().filter(|_| !bar.buttons && room(x) > 60.0) {
                divider(c, &p, x - 1.0, cy);
                x += 12.0;
                x += c.text(x, cy, GLYPH_BRANCH, glyph, p.ink3) + 5.0;
                let b = fit(c, &g.branch, meta, room(x) - 60.0);
                x += c.text(x, cy, &b, meta, p.ink2);
                if g.changed > 0 && room(x) > 30.0 {
                    x += c.text(x + 6.0, cy, &format!("±{}", g.changed), crate::panel::ui(t, FS_META, true), p.warm) + 6.0;
                }
                if g.ahead > 0 && room(x) > 30.0 {
                    x += c.text(x + 6.0, cy, &format!("↑{}", g.ahead), meta, p.ink3) + 6.0;
                }
                x += 12.0;
            }
        }
        None => {
            let app = fit(c, &bar.app, name_f, room(x));
            x += c.text(x, cy, &app, name_f, p.ink) + 12.0;
            if room(x) > 60.0 && !bar.title.is_empty() && !bar.buttons {
                divider(c, &p, x - 1.0, cy);
                x += 12.0;
                let title = fit(c, &bar.title, meta, (room(x) * 0.55).max(80.0).min(room(x)));
                x += c.text(x, cy, &title, meta, p.ink2) + 12.0;
            }
        }
    }
    // Workspace + monitor and the time open, while they fit.
    if !bar.buttons {
        for (g, s) in [(GLYPH_MONITOR, &bar.ws), (GLYPH_CLOCK, &bar.since)] {
            if s.is_empty() {
                continue;
            }
            let need = c.measure(g, glyph) + 8.0 + c.measure(s, meta) + 14.0;
            if room(x) < need {
                break;
            }
            divider(c, &p, x - 1.0, cy);
            x += 12.0;
            x += c.text(x, cy, g, glyph, p.ink3) + 8.0;
            x += c.text(x, cy, s, meta, p.ink2) + 12.0;
        }
    }
    // The whole bar is one region (a click opens the drop-down); buttons lie above it.
    hits.push_under(0.0, 0.0, w, h, Hit::HeaderBar(bar.id));
    hits
}
