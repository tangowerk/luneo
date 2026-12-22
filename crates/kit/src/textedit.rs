//! A small multi-line text field model: cursor and selection as byte offsets, word jumps, and
//! movement over the wrapped lines of a [`Layout`]. No drawing and no clipboard here (the owner
//! does both), so it is plain unit-testable. Used by the note editors. Steps, deletes and
//! click positions are on extended grapheme clusters (an emoji with skin tone, a flag, a letter
//! with a combining mark each count as one).

use unicode_segmentation::UnicodeSegmentation;

/// Byte ranges of `text` wrapped to `w` (at spaces, else anywhere); line breaks end a line.
pub fn wrap_by(text: &str, w: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut base = 0;
    for para in text.split('\n') {
        // Grapheme cluster boundaries of the paragraph (and its end): a break never splits an emoji.
        let idx: Vec<usize> = unicode_segmentation::UnicodeSegmentation::grapheme_indices(para, true)
            .map(|(i, _)| i)
            .chain(std::iter::once(para.len()))
            .collect();
        let mut k0 = 0; // index into idx where the line starts
        while k0 + 1 < idx.len() {
            let start = idx[k0];
            let last = idx.len() - 1;
            // Galloping, then binary search: the most characters (at least one) that still fit. Only
            // pieces about a line long are measured, so long drafts stay linear.
            let (mut lo, mut step) = (k0 + 1, 16);
            let mut hi = loop {
                let probe = (lo + step).min(last);
                if measure(&para[start..idx[probe]]) > w {
                    break probe - 1;
                }
                if probe == last {
                    break last;
                }
                lo = probe;
                step *= 2;
            };
            if hi == last && measure(&para[start..]) <= w {
                break;
            }
            hi = hi.max(lo);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if measure(&para[start..idx[mid]]) <= w { lo = mid } else { hi = mid - 1 }
            }
            let fit = idx[lo];
            // Break after the last space inside the line, if any; else mid-word.
            let brk = para[start..fit].rfind(' ').map(|j| start + j + 1).filter(|&b| b > start).unwrap_or(fit);
            out.push((base + start, base + brk));
            k0 = idx.partition_point(|&j| j < brk);
        }
        out.push((base + idx[k0.min(idx.len() - 1)], base + para.len()));
        base += para.len() + 1;
    }
    out
}

/// The text with a cursor and the selection's other end (`anchor`; equal to `cur` when nothing is
/// selected). Both are byte offsets on char boundaries.
#[derive(Clone, Debug, Default)]
pub struct Field {
    pub text: String,
    pub cur: usize,
    pub anchor: usize,
}

/// Wrapped lines (byte ranges) and, per line, the x of every char boundary (byte offset, x).
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub lines: Vec<(usize, usize)>,
    pub xs: Vec<Vec<(usize, f32)>>,
    /// Per line: it wraps on into the next one (no line break).
    pub soft: Vec<bool>,
}

impl Layout {
    /// Wraps `text` to `w` and measures every char boundary of every line with `measure`.
    pub fn build(text: &str, w: f32, mut measure: impl FnMut(&str) -> f32) -> Layout {
        let mut lines = if text.is_empty() { Vec::new() } else { wrap_by(text, w, &mut measure) };
        if lines.is_empty() {
            lines.push((0, 0));
        }
        // Trailing spaces may measure as nothing: take the difference to a marker glyph.
        let bar = measure("|");
        let xs = lines
            .iter()
            .map(|&(s, e)| {
                let seg = &text[s..e];
                seg.grapheme_indices(true)
                    .map(|(i, _)| i)
                    .chain(std::iter::once(seg.len()))
                    .map(|i| (s + i, if i == 0 { 0.0 } else { measure(&format!("{}|", &seg[..i])) - bar }))
                    .collect()
            })
            .collect();
        let soft = (0..lines.len())
            .map(|k| lines.get(k + 1).is_some_and(|n| n.0 == lines[k].1))
            .collect();
        Layout { lines, xs, soft }
    }

    /// The line a cursor at `at` is drawn on (a break position belongs to the line after it).
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.lines.iter().rposition(|l| l.0 <= at).unwrap_or(0)
    }

    pub fn x_of(&self, at: usize) -> f32 {
        let k = self.line_of(at);
        self.xs.get(k).and_then(|l| l.iter().find(|b| b.0 >= at)).map_or(0.0, |b| b.1)
    }

    /// The boundary of line `k` nearest to `x`. A line that wraps on doesn't offer its very end
    /// (that position is the next line's start, so End on a wrap inside a word stops before the
    /// line's last character); a line ended by a line break does.
    pub fn at_x(&self, k: usize, x: f32) -> usize {
        if self.is_empty() {
            return 0;
        }
        let k = k.min(self.lines.len() - 1);
        let b = &self.xs[k];
        let n = if self.soft[k] && b.len() > 1 { b.len() - 1 } else { b.len() };
        b[..n].iter().min_by(|a, c| (a.1 - x).abs().total_cmp(&(c.1 - x).abs())).map_or(0, |b| b.0)
    }
}

impl Field {
    pub fn new(text: &str) -> Field {
        Field { text: text.to_string(), cur: text.len(), anchor: text.len() }
    }

    /// The selected range, if any.
    pub fn sel(&self) -> Option<(usize, usize)> {
        (self.cur != self.anchor).then(|| (self.cur.min(self.anchor), self.cur.max(self.anchor)))
    }

    pub fn selected(&self) -> &str {
        self.sel().map_or("", |(a, b)| &self.text[a..b])
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cur = self.text.len();
    }

    /// `at` as a cluster boundary of the current text (an offset from an older layout can be past
    /// the end or inside a character).
    fn snap(&self, at: usize) -> usize {
        if at >= self.text.len() {
            return self.text.len();
        }
        self.text.grapheme_indices(true).map(|(i, _)| i).take_while(|&i| i <= at).last().unwrap_or(0)
    }

    fn go(&mut self, to: usize, extend: bool) {
        let to = self.snap(to);
        self.cur = to;
        if !extend {
            self.anchor = to;
        }
    }

    pub fn set_cursor(&mut self, at: usize, extend: bool) {
        self.go(at.min(self.text.len()), extend);
    }

    fn prev(&self, at: usize) -> usize {
        self.text[..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i)
    }

    fn next(&self, at: usize) -> usize {
        self.text[at..].graphemes(true).next().map_or(at, |g| at + g.len())
    }

    pub fn left(&mut self, extend: bool) {
        match self.sel() {
            Some((a, _)) if !extend => self.go(a, false),
            _ => self.go(self.prev(self.cur), extend),
        }
    }

    pub fn right(&mut self, extend: bool) {
        match self.sel() {
            Some((_, b)) if !extend => self.go(b, false),
            _ => self.go(self.next(self.cur), extend),
        }
    }

    /// Start of the word before the cursor (spaces skipped first).
    pub fn word_start(&self, from: usize) -> usize {
        let mut at = from;
        while at > 0 && self.text[..at].ends_with(char::is_whitespace) {
            at = self.prev(at);
        }
        while at > 0 && !self.text[..at].ends_with(char::is_whitespace) {
            at = self.prev(at);
        }
        at
    }

    /// End of the word after the cursor (spaces skipped first).
    pub fn word_end(&self, from: usize) -> usize {
        let mut at = from;
        while self.text[at..].starts_with(char::is_whitespace) {
            at = self.next(at);
        }
        while at < self.text.len() && !self.text[at..].starts_with(char::is_whitespace) {
            at = self.next(at);
        }
        at
    }

    pub fn word_left(&mut self, extend: bool) {
        self.go(self.word_start(self.cur), extend);
    }

    pub fn word_right(&mut self, extend: bool) {
        self.go(self.word_end(self.cur), extend);
    }

    pub fn home(&mut self, lay: &Layout, extend: bool) {
        let at = lay.lines.get(lay.line_of(self.cur)).map_or(0, |l| l.0);
        self.go(at, extend);
    }

    /// End of the line: before the last character of a line that wraps on (after it is the next
    /// line's start: that is the trailing space, or inside a word its last character); at the
    /// line's end for a line break and the last line.
    pub fn end(&mut self, lay: &Layout, extend: bool) {
        let k = lay.line_of(self.cur);
        if lay.lines.get(k).is_none() {
            return self.go(self.text.len(), extend);
        }
        self.go(lay.at_x(k, 1.0e5), extend);
    }

    pub fn text_start(&mut self, extend: bool) {
        self.go(0, extend);
    }

    pub fn text_end(&mut self, extend: bool) {
        self.go(self.text.len(), extend);
    }

    /// One line up/down at the same x; past the first/last line to the text's start/end.
    pub fn vertical(&mut self, lay: &Layout, down: bool, extend: bool) {
        let k = lay.line_of(self.cur);
        let to = if down { k + 1 } else { k.wrapping_sub(1) };
        if to >= lay.lines.len() || lay.is_empty() {
            return self.go(if down { self.text.len() } else { 0 }, extend);
        }
        let x = lay.x_of(self.cur);
        self.go(lay.at_x(to, x), extend);
    }

    /// Replaces the selection (or inserts) `s`, keeping the text at most `max` chars.
    pub fn insert(&mut self, s: &str, max: usize) {
        let (a, b) = self.sel().unwrap_or((self.cur, self.cur));
        let kept = self.text[..a].chars().count() + self.text[b..].chars().count();
        // Whole clusters only.
        let mut room = max.saturating_sub(kept);
        let mut ins = String::new();
        for g in s.graphemes(true) {
            let n = g.chars().count();
            if n > room {
                break;
            }
            room -= n;
            ins.push_str(g);
        }
        self.text.replace_range(a..b, &ins);
        self.go(a + ins.len(), false);
    }

    /// Backspace: the selection, else the char (or with `word` the word) before the cursor.
    pub fn backspace(&mut self, word: bool) {
        if self.sel().is_none() {
            let from = if word { self.word_start(self.cur) } else { self.prev(self.cur) };
            self.anchor = from;
        }
        self.insert("", usize::MAX);
    }

    pub fn delete(&mut self, word: bool) {
        if self.sel().is_none() {
            let to = if word { self.word_end(self.cur) } else { self.next(self.cur) };
            self.anchor = to;
        }
        self.insert("", usize::MAX);
    }
}

/// Pasted text for a multi-line field: line breaks kept (CR LF and CR become LF), tabs become
/// spaces, other control characters go.
pub fn lines(s: &str) -> String {
    s.replace("\r\n", "\n").chars().filter_map(|c| match c {
        '\n' | '\r' => Some('\n'),
        '\t' => Some(' '),
        c => (!c.is_control()).then_some(c),
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every char 10 wide.
    fn lay(text: &str, w: f32) -> Layout {
        Layout::build(text, w, |t| t.chars().count() as f32 * 10.0)
    }

    fn at(text: &str, cur: usize) -> Field {
        Field { text: text.into(), cur, anchor: cur }
    }

    #[test]
    fn utf8_steps() {
        let mut f = at("aä😀b", 0);
        for want in [1, 3, 7, 8] {
            f.right(false);
            assert_eq!(f.cur, want);
        }
        f.right(false);
        assert_eq!(f.cur, 8);
        for want in [7, 3, 1, 0] {
            f.left(false);
            assert_eq!(f.cur, want);
        }
        f.cur = 3;
        f.anchor = 3;
        f.backspace(false);
        assert_eq!((f.text.as_str(), f.cur), ("a😀b", 1));
        f.delete(false);
        assert_eq!(f.text, "ab");
    }

    #[test]
    fn words() {
        let mut f = at("foo  bär baz", 13);
        f.word_left(false);
        assert_eq!(f.cur, 10);
        f.word_left(false);
        assert_eq!(f.cur, 5);
        f.word_left(false);
        f.word_left(false);
        assert_eq!(f.cur, 0);
        f.word_right(false);
        assert_eq!(f.cur, 3);
        f.word_right(false);
        assert_eq!(f.cur, 9);
        f.cur = 13;
        f.anchor = 13;
        f.backspace(true);
        assert_eq!(f.text, "foo  bär ");
        f.backspace(true);
        assert_eq!(f.text, "foo  ");
        let mut g = at("foo bar", 0);
        g.delete(true);
        assert_eq!(g.text, " bar");
    }

    #[test]
    fn selection_replaced_and_collapsed() {
        let mut f = at("hello world", 5);
        f.word_right(true);
        assert_eq!((f.sel(), f.selected()), (Some((5, 11)), " world"));
        f.left(false);
        assert_eq!((f.cur, f.sel()), (5, None));
        f.select_all();
        f.insert("ö", 400);
        assert_eq!((f.text.as_str(), f.cur), ("ö", 2));
        let mut g = at("abcdef", 1);
        g.right(true);
        g.right(true);
        g.right(false);
        assert_eq!(g.cur, 3);
        g.insert("XY", 400);
        assert_eq!(g.text, "abcXYdef");
    }

    #[test]
    fn insert_respects_max() {
        let mut f = at("abcd", 2);
        f.anchor = 4;
        f.insert("123456", 5);
        assert_eq!(f.text, "ab123");
        let mut g = at("ab", 2);
        g.insert("😀😀😀", 3);
        assert_eq!(g.text, "ab😀");
    }

    #[test]
    fn lines_home_end_vertical() {
        // 4 chars per line: "aaa " "bbb " "cc"
        let text = "aaa bbb cc";
        let l = lay(text, 40.0);
        assert_eq!(l.lines, vec![(0, 4), (4, 8), (8, 10)]);
        let mut f = at(text, 6);
        f.home(&l, false);
        assert_eq!(f.cur, 4);
        f.end(&l, false);
        assert_eq!(f.cur, 7); // before the trailing space
        f.cur = 6;
        f.vertical(&l, true, false);
        assert_eq!(f.cur, 10); // line "cc" is shorter: clamps to its end
        f.cur = 6;
        f.vertical(&l, false, false);
        assert_eq!(f.cur, 2);
        f.vertical(&l, false, false);
        assert_eq!(f.cur, 0);
        f.cur = 9;
        f.vertical(&l, true, false);
        assert_eq!(f.cur, 10);
        // Shift+Down selects.
        let mut g = at(text, 1);
        g.vertical(&l, true, true);
        assert_eq!(g.sel(), Some((1, 5)));
    }

    #[test]
    fn click_positions() {
        let l = lay("aä😀b cd", 1000.0);
        assert_eq!(l.at_x(0, 0.0), 0);
        assert_eq!(l.at_x(0, 14.0), 1);
        assert_eq!(l.at_x(0, 21.0), 3);
        assert_eq!(l.at_x(0, 9999.0), l.lines[0].1);
        let w = lay("aaa bbb", 40.0);
        assert_eq!(w.at_x(0, 9999.0), 3);
        assert_eq!(w.line_of(4), 1);
    }

    #[test]
    fn empty_and_one_line() {
        let l = lay("", 100.0);
        assert_eq!(l.lines, vec![(0, 0)]);
        let mut f = at("", 0);
        f.vertical(&l, true, false);
        f.left(false);
        f.backspace(true);
        f.delete(true);
        assert_eq!(f.cur, 0);
        assert_eq!(lines("a\r\nb\t\u{7}c\rd"), "a\nb c\nd");
    }

    #[test]
    fn grapheme_clusters() {
        for g in ["👍🏽", "🇩🇪", "👨\u{200d}👩\u{200d}👧", "e\u{301}"] {
            let text = format!("a{g}b");
            let mut f = at(&text, 0);
            f.right(false);
            f.right(false);
            assert_eq!(f.cur, 1 + g.len(), "{g}");
            f.left(false);
            assert_eq!(f.cur, 1, "{g}");
            f.right(false);
            f.backspace(false);
            assert_eq!(f.text, "ab", "{g}");
            // Click/measure boundaries are cluster boundaries too.
            let l = lay(&text, 1000.0);
            assert_eq!(l.xs[0].len(), 4, "{g}");
        }
        // An insert that doesn't fit whole is cut before the cluster.
        let mut f = at("", 0);
        f.insert("a🇩🇪b", 2);
        assert_eq!(f.text, "a");
        f.insert("🇩🇪", 3);
        assert_eq!(f.text, "a🇩🇪");
    }

    #[test]
    fn empty_layout_does_not_panic() {
        let l = Layout::default();
        let mut f = at("abc", 1);
        f.home(&l, false);
        f.end(&l, false);
        f.vertical(&l, true, false);
        f.vertical(&l, false, true);
        assert_eq!(l.at_x(0, 5.0), 0);
        assert_eq!(l.x_of(1), 0.0);
    }

    #[test]
    fn end_on_wrapped_and_break_lines() {
        // Wrap after a space: before the space.
        let l = lay("aaa bbb", 40.0);
        let mut f = at("aaa bbb", 1);
        f.end(&l, false);
        assert_eq!(f.cur, 3);
        // A line break: at the very end of the line.
        let t = "ab\ncd";
        let l = lay(t, 100.0);
        let mut f = at(t, 0);
        f.end(&l, false);
        assert_eq!(f.cur, 2);
        f.vertical(&l, true, false);
        f.end(&l, false);
        assert_eq!(f.cur, 5);
        // Wrap inside a word: stays on its line, before the last character.
        let l = lay("abcdefgh", 40.0);
        let mut f = at("abcdefgh", 1);
        f.end(&l, false);
        assert_eq!(f.cur, 3);
        assert_eq!(l.line_of(f.cur), 0);
    }

    #[test]
    fn stale_offsets_are_clamped() {
        let mut f = at("aä", 3);
        f.set_cursor(99, false);
        assert_eq!(f.cur, 3);
        // An offset from an older, longer text, or inside "ä".
        let l = lay("abcdefg", 1000.0);
        f.cur = l.at_x(0, 1000.0);
        f.go(7, false);
        assert_eq!(f.cur, 3);
        f.go(2, false);
        assert_eq!(f.cur, 1);
        f.right(false);
        f.backspace(false);
        assert_eq!(f.text, "a");
    }

    #[test]
    fn wraps_on_cluster_boundaries() {
        // 3 chars per 30 wide: the flag (2 chars) must not be cut in the middle.
        let t = "ab🇩🇪cd";
        let l = lay(t, 30.0);
        for &(s, e) in &l.lines {
            assert!(t.is_char_boundary(s) && t.is_char_boundary(e));
        }
        let joined: Vec<&str> = l.lines.iter().map(|&(s, e)| &t[s..e]).collect();
        assert!(joined.iter().all(|x| !x.contains('\u{1f1e9}') || x.contains('\u{1f1ea}')), "{joined:?}");
    }
}
