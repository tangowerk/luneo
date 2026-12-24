//! `luneo view`: views (B-222) for agents and scripts without MCP. The same as the MCP group `view`; luneod decides by the
//! calling process whose view it is, so it only works under a coding agent luneo knows.

use std::io::Read;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use luneo_proto::method;
use serde_json::{Value as Json, json};

use crate::Conn;

const USAGE: &str = "usage: luneo view FILE|- [--no-wait] | answer N [--timeout SECONDS | --wait] | withdraw N";

/// Exit codes: 0 answered (or done), 1 an error, 2 usage, 4 dismissed or withdrawn, 5 not answered yet.
pub fn run(args: &[String]) -> ExitCode {
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let number = |s: &str| s.parse::<u64>().ok();
    let r = match a[..] {
        ["answer", n] if number(n).is_some() => call("answer", json!({ "view": number(n) })),
        ["answer", n, "--timeout", t] if number(n).is_some() && t.parse::<f64>().is_ok() => {
            call("answer", json!({ "view": number(n), "timeout": t.parse::<f64>().ok() }))
        }
        ["answer", n, "--wait"] if number(n).is_some() => wait(json!({ "view": number(n) })),
        ["withdraw", n] if number(n).is_some() => return done(call("withdraw", json!({ "view": number(n) }))),
        ["answer" | "withdraw", ..] => return usage(),
        [file] if !file.starts_with("--") => read(file).and_then(|v| call("ask", v)).and_then(wait),
        [file, "--no-wait"] => return done(read(file).and_then(|v| call("ask", v))),
        _ => return usage(),
    };
    match r {
        Ok(v) => {
            println!("{v}");
            ExitCode::from(match v["state"].as_str() {
                Some("answered") => 0,
                Some("open") => 5,
                _ => 4,
            })
        }
        Err(e) => failed(e),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn failed(e: String) -> ExitCode {
    eprintln!("luneo: {e}");
    ExitCode::FAILURE
}

fn done(r: Result<Json, String>) -> ExitCode {
    match r {
        Ok(v) => {
            println!("{v}");
            ExitCode::SUCCESS
        }
        Err(e) => failed(e),
    }
}

fn read(file: &str) -> Result<Json, String> {
    let mut s = String::new();
    match file {
        "-" => std::io::stdin().read_to_string(&mut s).map(|_| ()),
        f => std::fs::read_to_string(f).map(|t| s = t),
    }
    .map_err(|e| format!("{file}: {e}"))?;
    serde_json::from_str(&s).map_err(|e| format!("{file}: {e}"))
}

/// Until it is answered, however long that takes; a restart of luneod doesn't end it.
fn wait(asked: Json) -> Result<Json, String> {
    let mut gone: Option<Instant> = None;
    loop {
        match ask("answer", json!({ "view": asked["view"], "timeout": 86400 })) {
            Ok(v) if v["state"] != "open" => return Ok(v),
            Ok(_) => gone = None,
            Err(Failed::Said(e)) => return Err(e),
            // Counted from when it was gone, not from the start of the wait.
            Err(Failed::Away(e)) => {
                if gone.get_or_insert_with(Instant::now).elapsed() > BACK {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// How long luneod may be away while an answer is waited for.
const BACK: Duration = Duration::from_secs(180);

enum Failed {
    /// luneod isn't there, or went away.
    Away(String),
    Said(String),
}

fn call(op: &str, args: Json) -> Result<Json, String> {
    ask(op, args).map_err(|e| match e {
        Failed::Away(e) | Failed::Said(e) => e,
    })
}

fn ask(op: &str, mut args: Json) -> Result<Json, Failed> {
    if !args.is_object() {
        return Err(Failed::Said("a JSON object with title and blocks, please".into()));
    }
    args["op"] = json!(op);
    let r = Conn::open().and_then(|mut c| c.call(method::MCP_CALL, json!({ "tool": "view", "args": args }))).map_err(Failed::Away)?;
    let v = r.result.ok_or_else(|| Failed::Said(r.error.map_or("no answer".into(), |e| e.message)))?;
    let text = v["text"].as_str().unwrap_or_default();
    if v["is_error"] == true {
        return Err(Failed::Said(text.trim_start_matches("error: ").to_string()));
    }
    serde_json::from_str(text).map_err(|e| Failed::Said(format!("{e}: {text}")))
}
