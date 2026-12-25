//! One line of Markdown as the editor shows it: what kind of line it is, and its pieces with their looks. The text
//! itself never changes; marks are pieces that can be hidden.

use luneo_notes_store::task::due_in;
use luneo_notes_store::text::tag_ranges;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Plain,
    /// Level 1 to 6.
    Heading(u8),
    Bullet,
    Number,
    /// A box, ticked or not.
    Box(bool),
    Quote,
    /// A line of a code block, its fences too.
    Code,
    Rule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Text,
    Bold,
    Italic,
    Code,
    Struck,
    Tag,
    Link,
    /// The date of a task.
    Due,
    /// Marks: only shown on the line the cursor is in.
    Mark,
}

/// A piece of the line: byte range and look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub from: usize,
    pub to: usize,
    pub look: Look,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    /// Bytes of white space before a list's mark.
    pub indent: usize,
    /// Where the text begins, after the mark.
    pub body: usize,
    pub runs: Vec<Run>,
}

pub fn parse(l: &str, code: bool) -> Line {
    let whole = |kind, look| Line { kind, indent: 0, body: 0, runs: if l.is_empty() { Vec::new() } else { vec![Run { from: 0, to: l.len(), look }] } };
    if code {
        return whole(Kind::Code, Look::Code);
    }
    let indent = l.len() - l.trim_start_matches([' ', '\t']).len();
    let rest = &l[indent..];
    if indent == 0 && rest.len() >= 3 && ["---", "***", "___"].contains(&rest.trim_end()) {
        return whole(Kind::Rule, Look::Mark);
    }
    let (kind, mark) = mark(rest, indent);
    // White space before plain text is part of it.
    let body = if kind == Kind::Plain { 0 } else { indent + mark };
    let mut runs = Vec::new();
    if body > 0 {
        runs.push(Run { from: 0, to: body, look: Look::Mark });
    }
    let due = matches!(kind, Kind::Box(_)).then(|| due_in(l)).flatten().filter(|d| d.0 >= body).map(|d| (d.0, d.1));
    inline(l, body, due, &mut runs);
    Line { kind, indent: if matches!(kind, Kind::Plain) { 0 } else { indent }, body, runs }
}

/// The kind of a line that begins with `r`, and how long its mark is.
fn mark(r: &str, indent: usize) -> (Kind, usize) {
    let h = r.len() - r.trim_start_matches('#').len();
    if indent == 0 && (1..=6).contains(&h) && r[h..].starts_with(' ') {
        return (Kind::Heading(h as u8), h + 1);
    }
    if indent == 0 && r.starts_with("> ") {
        return (Kind::Quote, 2);
    }
    if ["- ", "* ", "+ "].iter().any(|m| r.starts_with(m)) {
        for (m, on) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
            if r[2..].starts_with(m) {
                return (Kind::Box(on), 6);
            }
        }
        return (Kind::Bullet, 2);
    }
    let d = r.len() - r.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if (1..=4).contains(&d) && r[d..].starts_with(". ") {
        return (Kind::Number, d + 2);
    }
    (Kind::Plain, 0)
}

/// The pieces of `l` from `at` on; `due`: where a date is.
fn inline(l: &str, at: usize, due: Option<(usize, usize)>, out: &mut Vec<Run>) {
    let tags = tag_ranges(l);
    let mut push = |from: usize, to: usize, look| {
        if to > from {
            out.push(Run { from, to, look });
        }
    };
    let (mut i, mut plain) = (at, at);
    while i < l.len() {
        let r = &l[i..];
        let found = if let Some(d) = due.filter(|d| d.0 == i) {
            Some((0, d.1 - i, 0, Look::Due))
        } else if let Some(t) = tags.iter().find(|t| t.0 == i) {
            Some((0, t.1 - i, 0, Look::Tag))
        } else if r.starts_with("http://") || r.starts_with("https://") {
            let n = r.find(|c: char| c.is_whitespace() || "<>\"".contains(c)).unwrap_or(r.len());
            Some((0, r[..n].trim_end_matches(['.', ',', ';', ')', '!', '?']).len(), 0, Look::Link))
        } else {
            // The longer marks first.
            [("**", Look::Bold), ("__", Look::Bold), ("~~", Look::Struck), ("`", Look::Code), ("*", Look::Italic), ("_", Look::Italic)]
                .iter()
                .find_map(|&(m, look)| enclosed(l, i, m).map(|n| (m.len(), n, m.len(), look)))
        };
        match found {
            Some((open, n, close, look)) => {
                push(plain, i, Look::Text);
                push(i, i + open, Look::Mark);
                push(i + open, i + open + n, look);
                push(i + open + n, i + open + n + close, Look::Mark);
                i += open + n + close;
                plain = i;
            }
            None => i += r.chars().next().map_or(1, char::len_utf8),
        }
    }
    push(plain, l.len(), Look::Text);
}

/// The length of what is between mark `m` at `i` and the next one, when both sit tight on the text.
fn enclosed(l: &str, i: usize, m: &str) -> Option<usize> {
    let inner = l[i..].strip_prefix(m)?;
    let before = l[..i].chars().next_back();
    // snake_case and 2*3*4 are no emphasis.
    if m != "`" && before.is_some_and(char::is_alphanumeric) || inner.starts_with(char::is_whitespace) || inner.starts_with(m) {
        return None;
    }
    let mut from = 0;
    while let Some(n) = inner[from..].find(m).map(|n| n + from) {
        let after = inner[n + m.len()..].chars().next();
        let tight = !inner[..n].ends_with(char::is_whitespace) && n > 0;
        if tight && (m == "`" || !after.is_some_and(char::is_alphanumeric)) {
            return Some(n);
        }
        from = n + m.len();
    }
    None
}

/// What Enter puts at the beginning of the next line, `line` up to the cursor being its text. Some(None): the line is an
/// empty item, Enter ends the list. None: no list.
pub fn go_on(line: &str) -> Option<Option<String>> {
    let p = parse(line, false);
    let lead = &line[..p.indent];
    let empty = line[p.body..].trim().is_empty();
    let next = match p.kind {
        Kind::Bullet => format!("{lead}{}", &line[p.indent..p.body]),
        Kind::Box(_) => format!("{lead}{} [ ] ", &line[p.indent..p.indent + 1]),
        Kind::Number => {
            let n: u32 = line[p.indent..p.body - 2].parse().ok()?;
            format!("{lead}{}. ", n + 1)
        }
        Kind::Quote => "> ".into(),
        _ => return None,
    };
    Some((!empty).then_some(next))
}

/// The line with its box ticked or not; a line without one gets one.
pub fn toggled(line: &str) -> String {
    let p = parse(line, false);
    let (lead, rest) = (&line[..p.indent], &line[p.body..]);
    match p.kind {
        Kind::Box(on) => format!("{lead}{} [{}] {rest}", &line[p.indent..p.indent + 1], if on { ' ' } else { 'x' }),
        Kind::Bullet => format!("{lead}- [ ] {rest}"),
        Kind::Plain => format!("- [ ] {}", line.trim_start()),
        _ => line.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looks(l: &str) -> Vec<(&str, Look)> {
        let p = parse(l, false);
        assert_eq!(p.runs.iter().map(|r| &l[r.from..r.to]).collect::<String>(), l, "every byte is in one piece");
        p.runs.iter().map(|r| (&l[r.from..r.to], r.look)).collect()
    }

    #[test]
    fn kinds() {
        for (l, k, body) in [
            ("# Kopf", Kind::Heading(1), 2), ("#Kopf", Kind::Plain, 0), ("  - a", Kind::Bullet, 4), ("- [ ] a", Kind::Box(false), 6),
            ("* [x] a", Kind::Box(true), 6), ("12. a", Kind::Number, 4), ("> a", Kind::Quote, 2), ("---", Kind::Rule, 0), ("  a", Kind::Plain, 0), ("", Kind::Plain, 0), ("-", Kind::Plain, 0),
        ] {
            let p = parse(l, false);
            assert_eq!((p.kind, p.body), (k, body), "{l}");
        }
        assert_eq!(parse("# x", true).kind, Kind::Code);
    }

    #[test]
    fn pieces() {
        use Look::*;
        assert_eq!(looks("ein **fettes** ü"), [("ein ", Text), ("**", Mark), ("fettes", Bold), ("**", Mark), (" ü", Text)]);
        assert_eq!(looks("- *a* `b*c*`"), [("- ", Mark), ("*", Mark), ("a", Italic), ("*", Mark), (" ", Text), ("`", Mark), ("b*c*", Code), ("`", Mark)]);
        assert_eq!(looks("- [ ] a @2026-12-28 9:0"), [("- [ ] ", Mark), ("a ", Text), ("@2026-12-28", Due), (" 9:0", Text)]);
        assert_eq!(looks("a @2026-12-28"), [("a @2026-12-28", Text)]);
        assert_eq!(looks("snake_case_x 2*3*4 ** a"), [("snake_case_x 2*3*4 ** a", Text)]);
        assert_eq!(looks("~~weg~~ #tag, https://a.de/x."), [("~~", Mark), ("weg", Struck), ("~~", Mark), (" ", Text), ("#tag", Tag), (", ", Text), ("https://a.de/x", Link), (".", Text)]);
        for l in ["**", "****", "*", "``", "**ü", "_ü_", "#", "a*ü* b", "🎉*🎉*"] {
            looks(l);
        }
    }

    #[test]
    fn lists_go_on() {
        assert_eq!(go_on("  - a"), Some(Some("  - ".into())));
        assert_eq!(go_on("- [x] a"), Some(Some("- [ ] ".into())));
        assert_eq!(go_on("9. a"), Some(Some("10. ".into())));
        assert_eq!(go_on("- [ ] "), Some(None));
        assert_eq!(go_on("a"), None);
        assert_eq!(toggled("  - [ ] a"), "  - [x] a");
        assert_eq!(toggled("- [x] a"), "- [ ] a");
        assert_eq!((toggled("- a"), toggled("a")), ("- [ ] a".into(), "- [ ] a".into()));
    }
}
