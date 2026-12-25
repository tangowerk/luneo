//! One line of Markdown as the editor shows it: what kind of line it is, and its pieces with their looks. The text
//! itself never changes; marks are pieces that can be hidden.

use luneo_notes_store::task::due_in;
use luneo_notes_store::text::{link_at, picture, tag_ranges};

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
    /// A picture alone in its line.
    Picture,
}

/// Styles of text, together in one [`Look::Text`]; a [`Span`] has one of all five.
pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const STRUCK: u8 = 4;
pub const CODE: u8 = 8;
pub const LINK: u8 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// With its styles.
    Text(u8),
    Code,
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

/// Text between two marks: where it begins and ends with them (`from`, `to`) and without (`a`, `b`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: usize,
    pub a: usize,
    pub b: usize,
    pub to: usize,
    pub style: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub kind: Kind,
    /// Bytes of white space before a list's mark.
    pub indent: usize,
    /// Where the text begins, after the mark.
    pub body: usize,
    pub runs: Vec<Run>,
    pub spans: Vec<Span>,
    /// Where the pieces that are links lead.
    pub links: Vec<(usize, usize, String)>,
}

pub fn parse(l: &str, code: bool) -> Line {
    let whole = |kind, look| {
        let runs = if l.is_empty() { Vec::new() } else { vec![Run { from: 0, to: l.len(), look }] };
        Line { kind, indent: 0, body: 0, runs, spans: Vec::new(), links: Vec::new() }
    };
    if code {
        return whole(Kind::Code, Look::Code);
    }
    if picture(l).is_some() {
        return whole(Kind::Picture, Look::Mark);
    }
    let indent = l.len() - l.trim_start_matches([' ', '\t']).len();
    let rest = &l[indent..];
    if indent == 0 && rest.len() >= 3 && ["---", "***", "___"].contains(&rest.trim_end()) {
        return whole(Kind::Rule, Look::Mark);
    }
    let (kind, mark) = mark(rest, indent);
    // White space before plain text is part of it.
    let body = if kind == Kind::Plain { 0 } else { indent + mark };
    let mut out = Line { kind, indent: if matches!(kind, Kind::Plain) { 0 } else { indent }, body, runs: Vec::new(), spans: Vec::new(), links: Vec::new() };
    out.push(0, body, Look::Mark);
    let due = matches!(kind, Kind::Box(_)).then(|| due_in(l)).flatten().filter(|d| d.0 >= body).map(|d| (d.0, d.1));
    inline(l, (body, l.len()), 0, due, &tag_ranges(l), &mut out);
    out
}

impl Line {
    fn push(&mut self, from: usize, to: usize, look: Look) {
        if to > from {
            self.runs.push(Run { from, to, look });
        }
    }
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

const MARKS: [(&str, u8); 6] = [("**", BOLD), ("__", BOLD), ("~~", STRUCK), ("`", CODE), ("*", ITALIC), ("_", ITALIC)];

/// The pieces of `l` between `at` and `end`, all with `style`; `due`: where a date is.
fn inline(l: &str, (at, end): (usize, usize), style: u8, due: Option<(usize, usize)>, tags: &[(usize, usize)], out: &mut Line) {
    let (mut i, mut plain) = (at, at);
    while i < end {
        let r = &l[i..end];
        let whole = if let Some(d) = due.filter(|d| d.0 == i && d.1 <= end) {
            Some((d.1, Look::Due))
        } else if let Some(t) = tags.iter().find(|t| t.0 == i && t.1 <= end) {
            Some((t.1, Look::Tag))
        } else if r.starts_with("http://") || r.starts_with("https://") {
            let n = r.find(|c: char| c.is_whitespace() || "<>\"".contains(c)).unwrap_or(r.len());
            let n = r[..n].trim_end_matches(['.', ',', ';', ')', '!', '?']).len();
            out.links.push((i, i + n, r[..n].to_string()));
            Some((i + n, Look::Link))
        } else {
            None
        };
        if let Some((to, look)) = whole {
            out.push(plain, i, Look::Text(style));
            out.push(i, to, look);
            (i, plain) = (to, to);
            continue;
        }
        // The longer marks first.
        let found = match link_at(&l[..end], i).filter(|k| web(&l[k.1.0..k.1.1]) && k.0.1 > k.0.0 && !l[..i].ends_with('!')) {
            Some((t, w, to)) => {
                out.links.push((t.0, t.1, l[w.0..w.1].to_string()));
                Some(Span { from: i, a: t.0, b: t.1, to, style: LINK })
            }
            None => MARKS.iter().find_map(|&(m, s)| enclosed(&l[..end], i, m).map(|n| Span { from: i, a: i + m.len(), b: i + m.len() + n, to: i + 2 * m.len() + n, style: s })),
        };
        let Some(s) = found else {
            i += r.chars().next().map_or(1, char::len_utf8);
            continue;
        };
        out.push(plain, i, Look::Text(style));
        out.push(s.from, s.a, Look::Mark);
        out.spans.push(s);
        match s.style {
            CODE => out.push(s.a, s.b, Look::Code),
            LINK => out.push(s.a, s.b, Look::Link),
            b => inline(l, (s.a, s.b), style | b, due, tags, out),
        }
        out.push(s.b, s.to, Look::Mark);
        (i, plain) = (s.to, s.to);
    }
    out.push(plain, end, Look::Text(style));
}

/// Whether a link leads where one can be opened.
fn web(u: &str) -> bool {
    ["https://", "http://", "mailto:"].iter().any(|p| u.starts_with(p))
}

/// The length of what is between mark `m` at `i` and the next one, when both sit tight on the text.
fn enclosed(l: &str, i: usize, m: &str) -> Option<usize> {
    let inner = l[i..].strip_prefix(m)?;
    let before = l[..i].chars().next_back();
    // snake_case and 2*3*4 are no emphasis.
    if m != "`" && before.is_some_and(char::is_alphanumeric) || inner.starts_with(char::is_whitespace) {
        return None;
    }
    let c = &m[..1];
    let run = |n: usize| inner[n..].len() - inner[n..].trim_start_matches(c).len();
    // `***a***`: bold, and italic within.
    if inner.starts_with(m) || m.len() == 1 && m != "`" && run(0) > 0 {
        return None;
    }
    let mut from = run(0);
    while let Some(n) = inner[from..].find(m).map(|n| n + from) {
        let k = run(n);
        // Of three the outer mark is the last; two are none of a single one's.
        let at = match (m.len(), k) {
            (_, 3) if m != "`" => n + 3 - m.len(),
            (1, 2) if m != "`" => {
                from = n + 2;
                continue;
            }
            _ => n,
        };
        let after = inner[at + m.len()..].chars().next();
        let tight = !inner[..at].ends_with(char::is_whitespace) && at > 0;
        if tight && (m == "`" || !after.is_some_and(char::is_alphanumeric)) {
            return Some(at);
        }
        from = n + k.max(m.len());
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
        use Look::{Code, Due, Link, Mark, Tag};
        #[allow(non_upper_case_globals)]
        const Text: Look = Look::Text(0);
        #[allow(non_upper_case_globals)]
        const Italic: Look = Look::Text(ITALIC);
        assert_eq!(looks("ein **fettes** ü"), [("ein ", Text), ("**", Mark), ("fettes", Look::Text(BOLD)), ("**", Mark), (" ü", Text)]);
        assert_eq!(looks("- *a* `b*c*`"), [("- ", Mark), ("*", Mark), ("a", Italic), ("*", Mark), (" ", Text), ("`", Mark), ("b*c*", Code), ("`", Mark)]);
        assert_eq!(looks("- [ ] a @2026-12-28 9:0"), [("- [ ] ", Mark), ("a ", Text), ("@2026-12-28", Due), (" 9:0", Text)]);
        assert_eq!(looks("a @2026-12-28"), [("a @2026-12-28", Text)]);
        assert_eq!(looks("snake_case_x 2*3*4 ** a"), [("snake_case_x 2*3*4 ** a", Text)]);
        assert_eq!(looks("~~weg~~ #tag, https://a.de/x."), [("~~", Mark), ("weg", Look::Text(STRUCK)), ("~~", Mark), (" ", Text), ("#tag", Tag), (", ", Text), ("https://a.de/x", Link), (".", Text)]);
        assert_eq!(looks("***a*** b"), [("**", Mark), ("*", Mark), ("a", Look::Text(BOLD | ITALIC)), ("*", Mark), ("**", Mark), (" b", Text)]);
        assert_eq!(looks("*a **b***"), [("*", Mark), ("a ", Italic), ("**", Mark), ("b", Look::Text(BOLD | ITALIC)), ("**", Mark), ("*", Mark)]);
        assert_eq!(looks("*a **b** c*").len(), 7);
        assert_eq!(looks("**a [b](https://c.de)**"), [("**", Mark), ("a ", Look::Text(BOLD)), ("[", Mark), ("b", Link), ("](https://c.de)", Mark), ("**", Mark)]);
        assert_eq!(parse("[b](https://c.de) https://d.de", false).links, [(1, 2, "https://c.de".to_string()), (18, 30, "https://d.de".into())]);
        assert_eq!(looks("[b](c.md) x[1]"), [("[b](c.md) x[1]", Text)]);
        assert_eq!(parse(" ![a](b.png) ", false).kind, Kind::Picture);
        for l in ["***", "*****a", "***a**", "**a***", "`` a``", "[](https://a)", "[a](https://b", "~~*a~~*", "____", "**[a](https://b**)", "![a](https://b.de/c.png) d", "**",  "****", "*", "``", "**ü", "_ü_", "#", "a*ü* b", "🎉*🎉*"] {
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
