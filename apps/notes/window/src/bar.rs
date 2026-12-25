//! The row of buttons over the text: what Markdown can do, without knowing its marks.

use luneo_kit::draw::{centred, icon, ui};
use luneo_render::Canvas;
use luneo_render::theme::Theme;

use crate::format::Format;
use crate::{Hit, Notes};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool {
    Format(Format),
    Picture,
    Rule,
}

const BUTTON: f32 = 30.0;
const GAP: f32 = 13.0;
const ROW: f32 = 34.0;

/// Sign, tool, and what it says under the pointer; an empty sign parts the groups.
const TOOLS: [(&str, Tool, &str); 17] = [
    ("H1", Tool::Format(Format::Heading(1)), "Heading, large  ·  Ctrl+1"),
    ("H2", Tool::Format(Format::Heading(2)), "Heading, medium  ·  Ctrl+2"),
    ("H3", Tool::Format(Format::Heading(3)), "Heading, small  ·  Ctrl+3"),
    ("", Tool::Rule, ""),
    ("\u{f032}", Tool::Format(Format::Bold), "Bold  ·  Ctrl+B"),
    ("\u{f033}", Tool::Format(Format::Italic), "Italic  ·  Ctrl+I"),
    ("\u{f0cc}", Tool::Format(Format::Struck), "Struck out  ·  Ctrl+Shift+X"),
    ("\u{f121}", Tool::Format(Format::Code), "Code  ·  Ctrl+E"),
    ("\u{f0c1}", Tool::Format(Format::Link), "Link  ·  Ctrl+L"),
    ("", Tool::Rule, ""),
    ("\u{f0ca}", Tool::Format(Format::Bullet), "List"),
    ("\u{f0cb}", Tool::Format(Format::Number), "Numbered list"),
    ("\u{f046}", Tool::Format(Format::Box), "Task  ·  Ctrl+Enter"),
    ("\u{f10d}", Tool::Format(Format::Quote), "Quote"),
    ("\u{f1c9}", Tool::Format(Format::Block), "Lines of code"),
    ("\u{f068}", Tool::Rule, "Line across"),
    ("\u{f03e}", Tool::Picture, "Picture  ·  or paste one, or drop it here"),
];

/// Where each button goes in a width, as column x and row.
fn places(w: f32) -> Vec<(usize, f32, usize)> {
    let (mut out, mut x, mut row) = (Vec::new(), 0.0, 0);
    for (i, t) in TOOLS.iter().enumerate() {
        if t.0.is_empty() {
            x += if x > 0.0 { GAP } else { 0.0 };
            continue;
        }
        if x + BUTTON > w && x > 0.0 {
            (x, row) = (0.0, row + 1);
        }
        out.push((i, x, row));
        x += BUTTON;
    }
    out
}

pub fn height(w: f32) -> f32 {
    places(w).last().map_or(0.0, |p| (p.2 + 1) as f32 * ROW)
}

pub fn paint(a: &mut Notes, c: &mut Canvas, t: &Theme, x: f32, y: f32, w: f32, pw: f32) {
    let mut tip = None;
    for (i, bx, row) in places(w) {
        let (sign, tool, says) = TOOLS[i];
        // The signs stand flush with the text.
        let (bx, by) = (x + bx - 6.0, y + row as f32 * ROW);
        let hit = Hit::Tool(tool);
        let over = a.hover.as_ref() == Some(&hit);
        let on = matches!(tool, Tool::Format(f) if a.page.active(f));
        if on || over {
            c.rrect(bx, by, BUTTON - 2.0, 28.0, 7.0, if on { t.surface_2 } else { t.surface_hi });
        }
        let col = if on { t.accent } else if over { t.text } else { t.muted };
        let f = if sign.starts_with('H') { ui(t, 13.0, true) } else { icon(13.0) };
        centred(c, bx + 14.0, by + 14.0, sign, f, col);
        a.hits.push([bx, by, BUTTON - 2.0, 28.0], hit);
        if over {
            tip = Some((bx + 14.0, by + 33.0, says));
        }
    }
    if let Some((cx, y, s)) = tip {
        let f = ui(t, t.fs_small, false);
        let tw = c.measure(s, f) + 20.0;
        let x = (cx - tw / 2.0).min(pw - tw - 6.0).max(6.0);
        c.rrect(x, y, tw, 26.0, 7.0, t.surface_hi);
        c.border(x, y, tw, 26.0, 7.0, 1.0, t.line_strong);
        c.text(x + 10.0, y + 13.0, s, f, t.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_button_has_a_place() {
        for w in [336.0, 500.0, 680.0] {
            let p = places(w);
            assert_eq!(p.len(), 15);
            assert!(p.iter().all(|p| p.1 + BUTTON <= w), "{w}");
        }
        assert_eq!((height(680.0), height(336.0)), (ROW, 2.0 * ROW));
    }
}
