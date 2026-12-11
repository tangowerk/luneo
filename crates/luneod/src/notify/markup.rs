//! The body markup subset of the notification spec: `<b> <i> <u> <a href> <br>`, entities;
//! every other tag is dropped (its text stays), `<img>` becomes its alt text. Lenient: a `<`
//! that does not start a tag is text.

use serde::Serialize;

#[derive(Serialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Span {
    pub text: String,
    #[serde(skip_serializing_if = "is_false")]
    pub b: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub i: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub u: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !b
}

impl Span {
    fn same_style(&self, o: &Span) -> bool {
        self.b == o.b && self.i == o.i && self.u == o.u && self.link == o.link
    }
}

/// Decodes `&amp;`-style entities (named basics and numeric).
pub fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        // `;` is ASCII: search bytes, a cut at 12 bytes may fall inside a character.
        let end = rest.as_bytes()[..rest.len().min(12)].iter().position(|&b| b == b';');
        let decoded = end.and_then(|e| {
            let name = &rest[1..e];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|h| u32::from_str_radix(h, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                    .and_then(char::from_u32),
            };
            c.map(|c| (c, e))
        });
        match decoded {
            Some((c, e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Escapes text for a markup body.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Value of attribute `name` in a tag's inner text (`a href="x"`).
fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(p) = lower[from..].find(name) {
        let at = from + p;
        from = at + name.len();
        let before_ok = at == 0 || lower.as_bytes()[at - 1].is_ascii_whitespace();
        let after = lower[from..].trim_start();
        if !before_ok || !after.starts_with('=') {
            continue;
        }
        let vstart = tag.len() - after.len() + 1;
        let v = tag[vstart..].trim_start();
        let (q, body) = match v.chars().next() {
            Some(q @ ('"' | '\'')) => (Some(q), &v[1..]),
            _ => (None, v),
        };
        let end = match q {
            Some(q) => body.find(q).unwrap_or(body.len()),
            None => body.find(|c: char| c.is_whitespace() || c == '/').unwrap_or(body.len()),
        };
        return Some(decode_entities(&body[..end]));
    }
    None
}

/// Parses `body` into styled spans (adjacent spans of the same style merged) and the plain
/// text (what search, MCP and the plain fallback use).
pub fn parse(body: &str) -> (Vec<Span>, String) {
    let mut spans: Vec<Span> = Vec::new();
    let (mut b, mut i, mut u) = (0u32, 0u32, 0u32);
    let mut link: Option<String> = None;
    let mut push = |text: &str, b: u32, i: u32, u: u32, link: &Option<String>| {
        if text.is_empty() {
            return;
        }
        let s = Span { text: text.to_string(), b: b > 0, i: i > 0, u: u > 0, link: link.clone() };
        match spans.last_mut() {
            Some(l) if l.same_style(&s) => l.text.push_str(&s.text),
            _ => spans.push(s),
        }
    };
    let mut rest = body;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            push(&decode_entities(rest), b, i, u, &link);
            break;
        };
        push(&decode_entities(&rest[..lt]), b, i, u, &link);
        rest = &rest[lt..];
        let after = &rest[1..];
        let is_tag = after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let gt = after.find('>');
        let (true, Some(gt)) = (is_tag, gt) else {
            push("<", b, i, u, &link);
            rest = after;
            continue;
        };
        let inner = after[..gt].trim();
        rest = &after[gt + 1..];
        let closing = inner.starts_with('/');
        let inner = inner.trim_start_matches('/').trim_end_matches('/').trim();
        let name: String = inner.chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        let dec = |n: &mut u32| *n = n.saturating_sub(1);
        match (name.as_str(), closing) {
            ("b" | "strong", false) => b += 1,
            ("b" | "strong", true) => dec(&mut b),
            ("i" | "em", false) => i += 1,
            ("i" | "em", true) => dec(&mut i),
            ("u", false) => u += 1,
            ("u", true) => dec(&mut u),
            // Only web and mail links: a sender must not make a click open a local file or program
            // (file://, custom schemes handled by some app).
            ("a", false) => {
                link = attr(inner, "href").filter(|h| {
                    let l = h.trim_start().to_ascii_lowercase();
                    l.starts_with("https://") || l.starts_with("http://") || l.starts_with("mailto:")
                })
            }
            ("a", true) => link = None,
            ("br", _) => push("\n", b, i, u, &link),
            ("img", false) => {
                if let Some(alt) = attr(inner, "alt") {
                    push(&alt, b, i, u, &link);
                }
            }
            _ => {}
        }
    }
    let plain = spans.iter().map(|s| s.text.as_str()).collect();
    (spans, plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> Span {
        Span { text: text.into(), ..Default::default() }
    }

    #[test]
    fn plain_text_and_entities() {
        let (sp, plain) = parse("a &amp; b &lt;c&gt; &#65;&#x42; &bogus; 5 < 6");
        assert_eq!(plain, "a & b <c> AB &bogus; 5 < 6");
        assert_eq!(sp, vec![s("a & b <c> AB &bogus; 5 < 6")]);
    }

    #[test]
    fn styles_nest_and_merge() {
        let (sp, plain) = parse("x <b>bold <i>both</i></b><b> more</b> <u>u</u>");
        assert_eq!(plain, "x bold both more u");
        assert_eq!(sp[1], Span { text: "bold ".into(), b: true, ..Default::default() });
        assert_eq!(sp[2], Span { text: "both".into(), b: true, i: true, ..Default::default() });
        assert_eq!(sp[3], Span { text: " more".into(), b: true, ..Default::default() });
        assert!(sp[5].u);
    }

    #[test]
    fn links_images_breaks_unknown_tags() {
        let (sp, plain) = parse(r#"see <a href="https://x.org/?a=1&amp;b=2">here</a><br/><img src="p.png" alt="pic"/> <span foo='1'>t</span>"#);
        assert_eq!(plain, "see here\npic t");
        assert_eq!(sp[1].link.as_deref(), Some("https://x.org/?a=1&b=2"));
        assert_eq!(sp[1].text, "here");
        assert_eq!(sp[2].link, None);
    }

    #[test]
    fn unbalanced_is_harmless() {
        let (_, plain) = parse("</b>a<b>b<i>c");
        assert_eq!(plain, "abc");
        let (_, plain) = parse("a <b");
        assert_eq!(plain, "a <b");
    }
}
