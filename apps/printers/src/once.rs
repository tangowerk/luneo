//! `--do COMMAND`: one command with its parameters as JSON on stdin and one JSON line as the answer (docs/apps.md,
//! `answers`). luneod runs it for `luneo run printers.…`, agents and undo; the window makes its changes the same way.

use std::io::Read;

use serde_json::{Value, json};

use crate::cups::{self, Change, Cups, Opt};

pub fn run(cmd: &str) {
    let mut s = String::new();
    let read = std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string());
    let v = read.and_then(|_| if s.trim().is_empty() { Ok(json!({})) } else { serde_json::from_str(&s).map_err(|e| e.to_string()) });
    let answer = v.and_then(|v| command(cmd, &v)).unwrap_or_else(|e| json!({ "ok": false, "error": e }));
    println!("{answer}");
}

fn opts_json(o: &[Opt]) -> Value {
    o.iter().map(|o| json!({ "key": o.key, "current": o.current, "choices": o.choices })).collect()
}

fn command(cmd: &str, p: &Value) -> Result<Value, String> {
    let text = |k: &str| p[k].as_str().filter(|s| !s.is_empty()).map(String::from).ok_or_else(|| format!("{k} is missing"));
    let done = |c: &Cups, ch: Change| c.change(&ch).map(|e| json!({ "ok": true, "effect": e }));
    match cmd {
        "list" => {
            let c = cups::read();
            Ok(json!({ "ok": true, "effect": format!("{} printers", c.printers.len()), "state": c.state() }))
        }
        "options" => {
            let n = text("name")?;
            let o = cups::options(&n)?;
            Ok(json!({ "ok": true, "effect": format!("options of {n}"), "state": { "printer": n, "options": opts_json(&o) } }))
        }
        "set" => set(p, text("name")?),
        "test_page" => done(&cups::read(), Change::TestPage(text("name")?)),
        "cancel" => done(&cups::read(), Change::Cancel(text("job")?)),
        _ => Err(format!("unknown command {cmd}")),
    }
}

fn set(p: &Value, n: String) -> Result<Value, String> {
    let (c, change, undo) = match (p["default"].as_bool(), p["added"].as_bool(), p["option"].as_str(), p["value"].as_str()) {
        (Some(true), None, None, None) => {
            let c = cups::read();
            let old = c.printers.iter().find(|x| x.default && x.name != n).map(|x| json!({ "name": x.name, "default": true }));
            (c, Change::Default(n), old)
        }
        (None, Some(true), None, None) => {
            let c = cups::read();
            // One that is added already: nothing to take back.
            let undo = (!c.printer(&n)?.added).then(|| json!({ "name": n, "added": false }));
            (c, Change::Add(n), undo)
        }
        (None, Some(false), None, None) => {
            let undo = json!({ "name": n, "added": true });
            (cups::read(), Change::Remove(n), Some(undo))
        }
        (None, None, Some(k), Some(v)) => {
            let was = match p["was"].as_str() {
                Some(w) => w.to_string(),
                None => {
                    let all = cups::options(&n)?;
                    let o = all.iter().find(|o| o.key == k).ok_or_else(|| format!("{n} has no option {k}"))?;
                    if !o.choices.iter().any(|c| c == v) {
                        return Err(format!("{k} takes {}", o.choices.join(", ")));
                    }
                    o.current.clone()
                }
            };
            let undo = json!({ "name": n, "option": k, "value": was, "was": v });
            (Cups::default(), Change::Option(n, k.into(), v.into()), Some(undo))
        }
        _ => return Err("give exactly one of: default: true, added: true|false, option + value".into()),
    };
    // Each kind of change is its own step to undo; stepping through one option is one.
    let key = match &change {
        Change::Option(n, k, _) => format!("option:{n}:{k}"),
        Change::Add(n) | Change::Remove(n) => format!("added:{n}"),
        _ => "default".into(),
    };
    let effect = c.change(&change)?;
    let undo = undo.map(|u| json!({ "action": "set", "params": u, "key": key }));
    Ok(json!({ "ok": true, "effect": effect, "undo": undo }))
}
