//! Conditions on luneod's introspect state, for `luneo wait` and the MCP test session: wait for a
//! state instead of sleeping.
//!
//! `PATH [OP VALUE] [&& …]`: PATH is dotted (`ui.search.query`, array index `results.0.title`);
//! without OP the value must be truthy (not null/false/0/""/[]). OP: `==` `!=` (VALUE is JSON,
//! else a plain string), `~=` (a string contains VALUE, or an array has an element equal to it or a
//! string element containing it), `>` `>=` `<` `<=` (numbers; arrays and strings compare their
//! length).

use serde_json::Value as Json;

#[derive(Clone, Debug, PartialEq)]
enum Op {
    Truthy,
    Eq,
    Ne,
    Contains,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Clone, Debug, PartialEq)]
struct Term {
    path: Vec<String>,
    op: Op,
    value: Json,
}

/// A parsed condition.
#[derive(Clone, Debug, PartialEq)]
pub struct Cond(Vec<Term>);

const OPS: [(&str, Op); 7] =
    [("==", Op::Eq), ("!=", Op::Ne), ("~=", Op::Contains), (">=", Op::Ge), ("<=", Op::Le), (">", Op::Gt), ("<", Op::Lt)];

impl Cond {
    pub fn parse(expr: &str) -> Result<Cond, String> {
        let mut terms = Vec::new();
        for part in expr.split("&&") {
            let part = part.trim();
            if part.is_empty() {
                return Err(format!("empty condition in {expr:?}"));
            }
            // The first operator outside the path (paths have no spaces or operator characters).
            let found = OPS.iter().filter_map(|(s, op)| part.find(s).map(|i| (i, *s, op.clone()))).min_by_key(|(i, s, _)| (*i, usize::MAX - s.len()));
            let (path, op, value) = match found {
                Some((i, s, op)) => {
                    let v = part[i + s.len()..].trim();
                    let value = serde_json::from_str(v).unwrap_or_else(|_| Json::String(v.to_string()));
                    (part[..i].trim(), op, value)
                }
                None => (part, Op::Truthy, Json::Null),
            };
            if path.is_empty() || path.contains(' ') {
                return Err(format!("bad path in {part:?} (dotted, like ui.search.query)"));
            }
            terms.push(Term { path: path.split('.').map(str::to_string).collect(), op, value });
        }
        Ok(Cond(terms))
    }

    /// Whether `state` meets every term; with the value at the first term's path (for messages).
    pub fn eval(&self, state: &Json) -> (bool, Json) {
        let mut shown = None;
        let mut ok = true;
        for t in &self.0 {
            let v = lookup(state, &t.path);
            if shown.is_none() {
                shown = Some(v.clone());
            }
            if !t.holds(&v) {
                ok = false;
                shown = Some(v);
                break;
            }
        }
        (ok, shown.unwrap_or(Json::Null))
    }

    /// The paths, for messages.
    pub fn paths(&self) -> Vec<String> {
        self.0.iter().map(|t| t.path.join(".")).collect()
    }
}

impl Term {
    fn holds(&self, v: &Json) -> bool {
        match self.op {
            Op::Truthy => truthy(v),
            Op::Eq => same(v, &self.value),
            Op::Ne => !same(v, &self.value),
            Op::Contains => match v {
                Json::String(s) => s.contains(&*text(&self.value)),
                Json::Array(a) => a.iter().any(|e| same(e, &self.value) || e.as_str().is_some_and(|s| s.contains(&*text(&self.value)))),
                _ => false,
            },
            Op::Gt | Op::Ge | Op::Lt | Op::Le => {
                let (Some(a), Some(b)) = (number(v), number(&self.value)) else { return false };
                match self.op {
                    Op::Gt => a > b,
                    Op::Ge => a >= b,
                    Op::Lt => a < b,
                    _ => a <= b,
                }
            }
        }
    }
}

fn lookup(state: &Json, path: &[String]) -> Json {
    let mut v = state;
    for seg in path {
        v = match v {
            Json::Object(m) => match m.get(seg) {
                Some(x) => x,
                None => return Json::Null,
            },
            Json::Array(a) => match seg.parse::<usize>().ok().and_then(|i| a.get(i)) {
                Some(x) => x,
                None => return Json::Null,
            },
            _ => return Json::Null,
        };
    }
    v.clone()
}

fn truthy(v: &Json) -> bool {
    match v {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Json::String(s) => !s.is_empty(),
        Json::Array(a) => !a.is_empty(),
        Json::Object(o) => !o.is_empty(),
    }
}

/// Equal, with numbers compared by value (1 == 1.0) and a string VALUE matching a number's text.
fn same(v: &Json, want: &Json) -> bool {
    match (v, want) {
        (Json::Number(a), Json::Number(b)) => a.as_f64() == b.as_f64(),
        (Json::Number(a), Json::String(b)) => a.to_string() == *b,
        _ => v == want,
    }
}

fn text(v: &Json) -> String {
    match v {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn number(v: &Json) -> Option<f64> {
    match v {
        Json::Number(n) => n.as_f64(),
        Json::Array(a) => Some(a.len() as f64),
        Json::String(s) => s.parse().ok().or(Some(s.chars().count() as f64)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn conditions() {
        let s = json!({ "ui": { "search": { "query": "network", "count": 3, "open": true,
            "results": [{ "title": "Daumen hoch" }, { "title": "x" }], "sub": null } } });
        let t = |e: &str| Cond::parse(e).unwrap().eval(&s).0;
        assert!(t("ui.search.query == network"));
        assert!(t("ui.search.query == \"network\""));
        assert!(t("ui.search.open"));
        assert!(!t("ui.search.sub"));
        assert!(t("ui.search.results.0.title == Daumen hoch"));
        assert!(t("ui.search.query ~= net"));
        assert!(t("ui.search.count >= 3 && ui.search.count < 4"));
        assert!(!t("ui.search.count > 3"));
        assert!(t("ui.search.results > 1"));
        assert!(t("ui.search.count == 3"));
        assert!(t("ui.search.missing == null"));
        assert!(t("ui.search.query != wifi"));
        assert!(Cond::parse("").is_err());
        assert!(Cond::parse("a b == 1").is_err());
        // The value reported is the one that failed.
        assert_eq!(Cond::parse("ui.search.open && ui.search.count > 5").unwrap().eval(&s).1, json!(3));
    }
}
