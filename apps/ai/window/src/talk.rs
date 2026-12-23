//! The conversation as lines: what was asked, what was done, the answer.

use std::collections::HashSet;

use luneo_kit::draw::ui;
use luneo_kit::textedit::wrap_by;
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Font, Rgba};
use serde::Deserialize;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Step {
    pub effect: String,
    pub ok: bool,
    /// Outside luneo's undo (Claude Code's shell and file tools).
    pub irreversible: bool,
    pub output: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Turn {
    pub ask: String,
    pub answer: String,
    pub steps: Vec<Step>,
    pub error: Option<String>,
    pub done: bool,
    pub by: String,
    pub timing: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Plain,
    /// Opens or closes the output of step .0.
    Fold(usize),
    /// The button that undoes the newest answer's changes.
    Undo,
}

#[derive(Clone, Debug)]
pub struct Line {
    pub text: String,
    pub font: Font,
    pub color: Rgba,
    pub indent: f32,
    /// It goes on where the line above was wrapped.
    pub goes_on: bool,
    /// On the card with what was done.
    pub card: bool,
    pub kind: Kind,
}

/// "DONE · 2 CHANGES", "PARTLY DONE · 1 OF 2" …
fn headline(steps: &[Step]) -> String {
    let ok = steps.iter().filter(|s| s.ok).count();
    match ok {
        0 => "NOT DONE".into(),
        _ if ok < steps.len() => format!("PARTLY DONE · {ok} OF {}", steps.len()),
        1 => "DONE · 1 STEP".into(),
        n => format!("DONE · {n} STEPS"),
    }
}

/// The lines of turn `n` in a room `w` wide. `by`: say who answered; `open`: unfolded outputs (turn, step).
#[allow(clippy::too_many_arguments)]
pub fn lines(c: &mut Canvas, t: &Theme, n: usize, turn: &Turn, by: bool, undo: bool, undone: bool, open: &HashSet<(usize, usize)>, w: f32) -> Vec<Line> {
    let (bf, sf, nf) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), Font { family: t.font_num, size: t.fs_small, weight: 400 });
    let mut out: Vec<Line> = Vec::new();
    let mut put = |text: &str, font: Font, color: Rgba, indent: f32, card: bool, kind: Kind| {
        for (k, (a, b)) in wrap_by(text, w - indent, |s| c.measure(s, font)).into_iter().enumerate() {
            let new = a == 0 || text.as_bytes()[a - 1] == b'\n';
            out.push(Line { text: text[a..b].to_string(), font, color, indent, goes_on: k > 0 && !new, card, kind });
        }
    };
    put(turn.ask.trim(), ui(t, t.fs_body, true), t.text, 0.0, false, Kind::Plain);
    if !turn.steps.is_empty() {
        put(&if undone { "UNDONE".to_string() } else { headline(&turn.steps) }, nf, t.faint, 16.0, true, Kind::Plain);
    }
    for (i, s) in turn.steps.iter().enumerate() {
        let (mark, color) = match (s.ok, s.irreversible) {
            (false, _) => ("×", t.warn),
            (true, false) => ("•", t.text),
            (true, true) => ("•", t.muted),
        };
        put(&format!("{mark}  {}{}", s.effect, if s.irreversible { " · not undoable" } else { "" }), sf, color, 16.0, true, Kind::Plain);
        if let Some(o) = s.output.as_deref().map(str::trim_end) {
            let lines = o.lines().count();
            let shown = open.contains(&(n, i));
            let head = if shown { "−  output".to_string() } else { format!("+  {lines} line{} of output", if lines == 1 { "" } else { "s" }) };
            put(&head, sf, t.faint, 32.0, true, Kind::Fold(i));
            if shown {
                put(o, Font { family: t.font_num, ..sf }, t.muted, 44.0, true, Kind::Plain);
            }
        }
    }
    if undo && !turn.steps.is_empty() {
        put("Undo all of it", sf, t.text, 28.0, true, Kind::Undo);
    }
    let answer = turn.answer.trim();
    if !answer.is_empty() {
        put(answer, bf, t.text, 0.0, false, Kind::Plain);
    }
    if let Some(e) = &turn.error {
        put(e, bf, t.warn, 0.0, false, Kind::Plain);
    }
    if !turn.done && answer.is_empty() {
        put("…", bf, t.faint, 0.0, false, Kind::Plain);
    }
    let foot: Vec<&str> = [if by { turn.by.as_str() } else { "" }, turn.timing.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
    if turn.done && !foot.is_empty() {
        put(&foot.join(" · "), nf, t.faint, 0.0, false, Kind::Plain);
    }
    out
}

/// Lines `a..=b` as they were before wrapping.
pub fn plain(lines: &[Line], a: usize, b: usize) -> String {
    let mut s = String::new();
    for (i, l) in lines.iter().enumerate().take(b + 1).skip(a) {
        if i > a && !l.goes_on {
            s.push('\n');
        }
        s.push_str(&l.text);
    }
    s
}

/// "now", "5 min", "3 h", "2 d", then the weeks.
pub fn ago(unix: u64, now: u64) -> String {
    match now.saturating_sub(unix) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{} min", s / 60),
        s @ 3600..86_400 => format!("{} h", s / 3600),
        s @ 86_400..1_209_600 => format!("{} d", s / 86_400),
        s => format!("{} weeks", s / 604_800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(ok: bool) -> Step {
        Step { ok, ..Step::default() }
    }

    #[test]
    fn headlines() {
        assert_eq!(headline(&[step(true)]), "DONE · 1 STEP");
        assert_eq!(headline(&[step(true), step(false)]), "PARTLY DONE · 1 OF 2");
        assert_eq!(headline(&[step(false)]), "NOT DONE");
    }

    #[test]
    fn copied_as_written() {
        let l = |text: &str, goes_on| Line {
            text: text.into(), font: Font { family: "x", size: 1.0, weight: 400 }, color: Rgba(0, 0, 0, 0), indent: 0.0, goes_on, card: false, kind: Kind::Plain,
        };
        let v = [l("a long ", false), l("sentence", true), l("next", false)];
        assert_eq!(plain(&v, 0, 2), "a long sentence\nnext");
        assert_eq!(plain(&v, 1, 1), "sentence");
    }

    #[test]
    fn times() {
        assert_eq!((ago(100, 130).as_str(), ago(0, 7200).as_str(), ago(0, 3 * 604_800).as_str()), ("now", "2 h", "3 weeks"));
    }
}
