//! What the buttons over the text do: they put Markdown's marks around a selection or before its lines, or take them away.
//! Text and selection in, text and selection out.

use crate::md::{self, BOLD, CODE, ITALIC, Kind, LINK, Line, STRUCK, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Heading(u8),
    Bold,
    Italic,
    Struck,
    Code,
    Link,
    Bullet,
    Number,
    Box,
    Quote,
    /// Lines of code.
    Block,
}

/// Text, cursor's fixed end, cursor.
pub type Done = (String, usize, usize);

impl Format {
    /// Its marks when it goes around text.
    fn around(self) -> Option<(u8, &'static str, &'static str)> {
        Some(match self {
            Format::Bold => (BOLD, "**", "**"),
            Format::Italic => (ITALIC, "*", "*"),
            Format::Struck => (STRUCK, "~~", "~~"),
            Format::Code => (CODE, "`", "`"),
            Format::Link => (LINK, "[", "]()"),
            _ => return None,
        })
    }

    fn is(self, k: Kind) -> bool {
        match (self, k) {
            (Format::Heading(a), Kind::Heading(b)) => a == b,
            (Format::Bullet, Kind::Bullet) | (Format::Number, Kind::Number) | (Format::Box, Kind::Box(_)) | (Format::Quote, Kind::Quote) => true,
            _ => false,
        }
    }
}

/// The lines `a..=b` touches: where each begins, its text, and whether it is code.
fn touched(t: &str, a: usize, b: usize) -> Vec<(usize, &str, bool)> {
    let (mut out, mut at, mut code) = (Vec::new(), 0, false);
    for l in t.split('\n') {
        let fence = l.trim_start().starts_with("```");
        if at > b {
            break;
        }
        // A selection that ends at the beginning of a line doesn't mean that line.
        if at + l.len() >= a && (at < b || a == b || at == a) {
            out.push((at, l, code || fence));
        }
        code ^= fence;
        at += l.len() + 1;
    }
    out
}

fn letter(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphanumeric)
}

/// A piece of one line that marks go around, by bytes in the line.
struct Part {
    at: usize,
    line: Line,
    a: usize,
    b: usize,
}

/// The parts a selection has; without one, the word at the cursor.
fn parts(t: &str, a: usize, b: usize) -> Vec<Part> {
    let mut out = Vec::new();
    for (at, l, code) in touched(t, a, b) {
        let line = md::parse(l, code);
        if matches!(line.kind, Kind::Code | Kind::Rule | Kind::Picture) {
            continue;
        }
        let (mut x, mut y) = (a.max(at) - at, (b - at).min(l.len()));
        if y < line.body {
            continue;
        }
        x = x.max(line.body);
        if a != b {
            y = x + l[x..y].trim_end().len();
            x = y - l[x..y].trim_start().len();
            if x == y {
                continue;
            }
        }
        // Marks within a word are none: the whole word.
        while x > line.body && letter(l[..x].chars().next_back()) && (a == b || letter(l[x..].chars().next())) {
            x -= l[..x].chars().next_back().map_or(1, char::len_utf8);
        }
        while letter(l[y..].chars().next()) && (a == b || letter(l[..y].chars().next_back())) {
            y += l[y..].chars().next().map_or(1, char::len_utf8);
        }
        out.push(Part { at, line, a: x, b: y });
    }
    out
}

fn overlaps(s: &Span, a: usize, b: usize) -> bool {
    s.from < b && a < s.to
}

/// Whether all of the part has the style already.
fn covered(t: &str, p: &Part, style: u8) -> bool {
    let l = &t[p.at..];
    let mut any = false;
    for r in p.line.runs.iter().filter(|r| r.look != md::Look::Mark && r.from < p.b && p.a < r.to) {
        let (a, b) = (r.from.max(p.a), r.to.min(p.b));
        if l[a..b].trim().is_empty() {
            continue;
        }
        any = true;
        if !p.line.spans.iter().any(|s| s.style == style && s.a <= a && b <= s.b) {
            return false;
        }
    }
    any
}

/// The span with this style the cursor is in.
fn holding(p: &Part, cur: usize, style: u8) -> Option<Span> {
    p.line.spans.iter().find(|s| s.style == style && s.a <= cur && cur <= s.b).copied()
}

/// Something taken out and something put in at a byte.
struct Edit(usize, usize, &'static str);

/// `a`, `b`: places in the text, and whether each stays behind what is put in right there.
fn edited(t: &str, mut e: Vec<Edit>, a: (usize, bool), b: (usize, bool)) -> Done {
    e.sort_by_key(|e| e.0);
    let (mut out, mut from) = (String::with_capacity(t.len() + 16), 0);
    for x in &e {
        out.push_str(&t[from..x.0.max(from)]);
        out.push_str(x.2);
        from = from.max(x.0 + x.1);
    }
    out.push_str(&t[from..]);
    let place = |p: usize, after: bool| {
        let mut n = p as isize;
        for x in &e {
            if x.0 + x.1 <= p && (x.0 < p || after) {
                n += x.2.len() as isize - x.1 as isize;
            } else if x.0 < p {
                n -= (p - x.0) as isize;
            }
        }
        n.max(0) as usize
    };
    let (start, end) = (place(a.0, a.1), place(b.0, b.1));
    (out, start, end)
}

pub fn active(t: &str, a: usize, b: usize, f: Format) -> bool {
    if let Some((style, ..)) = f.around() {
        let p = parts(t, a, b);
        if a == b {
            return p.first().is_some_and(|p| holding(p, a - p.at, style).is_some());
        }
        return !p.is_empty() && p.iter().all(|p| covered(t, p, style));
    }
    let l = touched(t, a, b);
    if f == Format::Block {
        return l.first().is_some_and(|l| l.2);
    }
    let mut full = l.iter().filter(|l| l.1.trim() != "" || a == b).peekable();
    full.peek().is_some() && full.all(|l| f.is(md::parse(l.1, l.2).kind))
}

/// Does what the button says, or takes it back when it is so already. None: nothing here it could be done to.
pub fn apply(t: &str, a: usize, b: usize, f: Format) -> Option<Done> {
    match f.around() {
        Some(m) => around(t, a, b, m),
        None if f == Format::Block => block(t, a, b),
        None => lines(t, a, b, f),
    }
}

fn around(t: &str, a: usize, b: usize, (style, open, close): (u8, &'static str, &'static str)) -> Option<Done> {
    let mut parts = parts(t, a, b);
    if style == LINK {
        parts.truncate(1);
    }
    let off = |p: &Part, s: &Span| [Edit(p.at + s.from, s.a - s.from, ""), Edit(p.at + s.b, s.to - s.b, "")];
    if a == b {
        let p = parts.first()?;
        if let Some(s) = holding(p, a - p.at, style) {
            return Some(edited(t, off(p, &s).into(), (a, true), (a, true)));
        }
        if p.a == p.b {
            // Between the marks of a press before: they go.
            let n = t[..a].len() - t[..a].trim_end_matches(&open[..1]).len();
            if (n == open.len() || n == 3) && t[a..].starts_with(close) {
                let x = a - open.len();
                return Some((format!("{}{}", &t[..x], &t[a + close.len()..]), x, x));
            }
            let at = a + open.len();
            return Some((format!("{}{open}{close}{}", &t[..a], &t[a..]), at, at));
        }
    }
    if parts.is_empty() {
        return None;
    }
    let all = parts.iter().all(|p| covered(t, p, style));
    let mut e = Vec::new();
    for p in &mut parts {
        let spans = &p.line.spans;
        if all {
            e.extend(spans.iter().filter(|s| s.style == style && overlaps(s, p.a, p.b)).flat_map(|s| off(p, s)));
            continue;
        }
        if covered(t, p, style) {
            continue;
        }
        // Marks nest: what is cut by the edge comes in whole, and code and links are never opened.
        loop {
            let cut = |s: &&Span| {
                let within = s.a <= p.a && p.b <= s.b && s.style & (CODE | LINK) == 0;
                let whole = p.a <= s.from && s.to <= p.b;
                overlaps(s, p.a, p.b) && !within && !whole
            };
            let Some(s) = spans.iter().find(cut).copied() else { break };
            (p.a, p.b) = (p.a.min(s.from), p.b.max(s.to));
        }
        let gone = |s: &&Span| p.a <= s.from && s.to <= p.b && (s.style == style || style == CODE);
        e.extend(spans.iter().filter(gone).flat_map(|s| off(p, s)));
        e.push(Edit(p.at + p.a, 0, open));
        e.push(Edit(p.at + p.b, 0, close));
    }
    // An opening mark comes before what is taken out at its place.
    e.sort_by_key(|e| (e.0, e.1));
    let (first, last) = (&parts[0], &parts[parts.len() - 1]);
    let (x, y) = if a == b {
        let c = (a, a == first.at + first.a);
        (c, c)
    } else {
        ((first.at + first.a, true), (last.at + last.b, false))
    };
    let (s, x, y) = edited(t, e, x, y);
    if style == LINK && !all {
        // Where it leads is typed or pasted next.
        let at = s[y..].find("](").map_or(y, |i| y + i + 2);
        return Some((s, at, at));
    }
    Some((s, x, y))
}

/// Takes the lines' marks away and gives them the others.
fn lines(t: &str, a: usize, b: usize, f: Format) -> Option<Done> {
    let all = touched(t, a, b);
    let on = active(t, a, b, f);
    let (from, last) = (all.first()?.0, all.last()?);
    let to = last.0 + last.1.len();
    let mut n = t[..from].strip_suffix('\n').and_then(|b| {
        let l = b.rsplit('\n').next()?;
        let p = md::parse(l, false);
        (p.kind == Kind::Number).then(|| l[p.indent..p.body - 2].parse::<u32>().ok())?
    });
    let (mut out, mut cur, mut changed) = (Vec::new(), a, false);
    for (at, l, code) in &all {
        let p = md::parse(l, *code);
        if matches!(p.kind, Kind::Code | Kind::Rule | Kind::Picture) || l.trim().is_empty() && all.len() > 1 {
            out.push(l.to_string());
            continue;
        }
        let list = matches!(p.kind, Kind::Bullet | Kind::Box(_) | Kind::Number);
        let rest = if p.body == 0 { l.trim_start() } else { &l[p.body..] };
        let lead = if list && matches!(f, Format::Bullet | Format::Number | Format::Box) { &l[..p.indent] } else { "" };
        let mark = match f {
            _ if on => String::new(),
            Format::Heading(n) => format!("{} ", "#".repeat(n.into())),
            Format::Bullet => "- ".into(),
            Format::Box if matches!(p.kind, Kind::Box(_)) => l[p.indent..p.body].to_string(),
            Format::Box => "- [ ] ".into(),
            Format::Number => {
                n = Some(n.unwrap_or(0) + 1);
                format!("{}. ", n.unwrap_or(1))
            }
            _ => "> ".into(),
        };
        let new = format!("{lead}{mark}{rest}");
        if a == b {
            // The cursor stays at its letter.
            let old = l.len() - rest.len();
            cur = at + lead.len() + mark.len() + (a - at).saturating_sub(old);
        }
        changed |= new != *l;
        out.push(new);
    }
    if !changed {
        return None;
    }
    let new = out.join("\n");
    let s = format!("{}{new}{}", &t[..from], &t[to..]);
    Some(if a == b { (s, cur, cur) } else { (s, from, from + new.len()) })
}

fn block(t: &str, a: usize, b: usize) -> Option<Done> {
    let l = touched(t, a, b);
    let (from, last) = (l.first()?.0, l.last()?);
    if !l[0].2 {
        // Fences within would end it.
        if l.iter().any(|l| l.2) {
            return None;
        }
        let to = last.0 + last.1.len();
        return Some((format!("{}```\n{}\n```{}", &t[..from], &t[from..to], &t[to..]), a + 4, b + 4));
    }
    // The fences around the line.
    let (mut open, mut at) = (None, 0);
    for l in t.split('\n') {
        let end = (at + l.len() + 1).min(t.len());
        if l.trim_start().starts_with("```") {
            match open.take() {
                None => open = Some((at, end)),
                Some((x, y)) if at + l.len() >= from => {
                    let s = format!("{}{}{}", &t[..x], &t[y.min(at)..at], &t[end..]);
                    let s = if end == t.len() && !l.is_empty() && !t.ends_with('\n') { s.strip_suffix('\n').map_or(s.clone(), String::from) } else { s };
                    let back = |p: usize| (p.clamp(y, at.max(y)) - (y - x)).min(s.len());
                    let (a, b) = (back(a), back(b));
                    return Some((s, a, b));
                }
                Some(_) => {}
            }
        }
        at = end;
    }
    // One that was never closed.
    let (x, y) = open?;
    let back = |p: usize| p.max(y) - (y - x);
    Some((format!("{}{}", &t[..x], &t[y..]), back(a), back(b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` is the cursor, `<…>` a selection.
    fn case(s: &str) -> (String, usize, usize) {
        match s.find('|') {
            Some(i) => (s.replacen('|', "", 1), i, i),
            None => {
                let (a, b) = (s.find('<').unwrap(), s.find('>').unwrap() - 1);
                (s.replacen('<', "", 1).replacen('>', "", 1), a, b)
            }
        }
    }

    fn does(s: &str, f: Format) -> String {
        let (t, a, b) = case(s);
        let Some((mut t, a, b)) = apply(&t, a, b, f) else { return "nothing".into() };
        if a == b {
            t.insert(a, '|');
        } else {
            t.insert(b, '>');
            t.insert(a, '<');
        }
        t
    }

    #[test]
    fn marks_go_around_and_away() {
        use Format::*;
        for (from, f, to) in [
            ("ein <Wort> da", Bold, "ein **<Wort>** da"),
            ("ein **<Wort>** da", Bold, "ein <Wort> da"),
            ("ein **<Wort>** da", Italic, "ein ***<Wort>*** da"),
            ("ein ***<Wort>*** da", Bold, "ein *<Wort>* da"),
            ("ein ***<Wort>*** da", Italic, "ein **<Wort>** da"),
            // The word at the cursor.
            ("ein Wo|rt da", Bold, "ein **Wo|rt** da"),
            ("ein |Wort da", Bold, "ein **|Wort** da"),
            ("ein Wort| da", Bold, "ein **Wort|** da"),
            ("ein **Wo|rt** da", Bold, "ein Wo|rt da"),
            ("a | b", Italic, "a *|* b"),
            ("a *|* b", Italic, "a | b"),
            ("|", Struck, "~~|~~"),
            // Blanks at the edge stay outside, half words come in whole.
            ("ein< Wort >da", Struck, "ein ~~<Wort>~~ da"),
            ("üb<er>all", Code, "`<überall>`"),
            // Over several lines each has its own, behind a list's mark.
            ("<- eins\n\n- [ ] zwei>", Bold, "- **<eins**\n\n- [ ] **zwei>**"),
            ("- **<eins**\n- zwei>", Bold, "- **<eins**\n- **zwei>**"),
            ("- **<eins**\n- **zwei>**", Bold, "- <eins\n- zwei>"),
            // What it cuts comes in whole.
            ("a **b <c** d>", Italic, "a *<**b c** d>*"),
            ("a <b **c** d>", Bold, "a **<b c d>**"),
            ("a <b **c** d>", Code, "a `<b c d>`"),
            ("x `a <b> c`", Bold, "x **<`a b c`>**"),
            ("<Wort>", Link, "[Wort](|)"),
            ("a | b", Link, "a [|]() b"),
            ("[Wo|rt](https://a.de) b", Link, "Wo|rt b"),
            ("```\na <b> c\n```", Bold, "nothing"),
        ] {
            assert_eq!(does(from, f), to, "{from} {f:?}");
        }
    }

    #[test]
    fn lines_change_their_kind() {
        use Format::*;
        for (from, f, to) in [
            ("a\nKo|pf\nb", Heading(1), "a\n# Ko|pf\nb"),
            ("# Ko|pf", Heading(2), "## Ko|pf"),
            ("## Ko|pf", Heading(2), "Ko|pf"),
            ("- [ ] Ko|pf", Heading(1), "# Ko|pf"),
            ("|", Bullet, "- |"),
            ("- |", Bullet, "|"),
            ("  - a|", Box, "  - [ ] a|"),
            ("- [x] a|", Box, "a|"),
            ("<a\n\nb\n>c", Number, "<1. a\n\n2. b>\nc"),
            ("3. x\na|", Number, "3. x\n4. a|"),
            ("<- a\nb>", Bullet, "<- a\n- b>"),
            ("<- [x] a\nb>", Box, "<- [x] a\n- [ ] b>"),
            ("<a\nb>", Quote, "<> a\n> b>"),
            ("a\n---|", Bullet, "nothing"),
            ("a|b", Block, "```\na|b\n```"),
            ("x\n```\na|b\n```\ny", Block, "x\na|b\ny"),
            ("x\n```\na|b\n```", Block, "x\na|b"),
            ("x\n```\na|b", Block, "x\na|b"),
            ("```\n|\n```", Block, "|"),
        ] {
            assert_eq!(does(from, f), to, "{from} {f:?}");
        }
    }

    #[test]
    fn buttons_show_what_is() {
        use Format::*;
        for (s, f, on) in [
            ("a **b|** c", Bold, true), ("a **b** |c", Bold, false), ("***|b***", Italic, true), ("***|b***", Bold, true), ("**<a** b>", Bold, false),
            ("# a|", Heading(1), true), ("# a|", Heading(2), false), ("<- a\n\n- b>", Bullet, true), ("<- a\nb>", Bullet, false), ("```\n|a\n```", Block, true),
            ("- [ ] |", Box, true), ("|", Bold, false), ("|", Bullet, false),
        ] {
            let (t, a, b) = case(s);
            assert_eq!(active(&t, a, b, f), on, "{s} {f:?}");
        }
    }

    /// Whatever is selected and pressed: no panic, whole characters, and nothing but marks changes.
    #[test]
    fn any_selection_survives() {
        use Format::*;
        let bare = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>();
        for t in ["***ä*** [ü](https://a.de) `x**` **ö", "# a\n  - [ ] *b\n```\nc*\n\n1. d ~~é~~\n> f", "\n\n**\n![](a.png)\n---\n```", "👩‍👩‍👧 **a**b _c_"] {
            let at: Vec<usize> = t.char_indices().map(|c| c.0).chain([t.len()]).collect();
            for (i, &a) in at.iter().enumerate() {
                for &b in &at[i..] {
                    for f in [Bold, Italic, Struck, Code, Link, Heading(3), Bullet, Number, Box, Quote, Block] {
                        active(t, a, b, f);
                        let Some((s, x, y)) = apply(t, a, b, f) else { continue };
                        assert!(x <= y && s.is_char_boundary(x) && s.is_char_boundary(y), "{t:?} {a}..{b} {f:?}: {s:?} {x}..{y}");
                        if !matches!(f, Link | Number) {
                            let (s, t) = (bare(&s), bare(t));
                            assert!(s == t || s.replace("httpsade", "").replace('1', "") == t.replace("httpsade", "").replace('1', ""), "{t:?} {f:?}: {s:?}");
                        }
                    }
                }
            }
        }
    }
}
