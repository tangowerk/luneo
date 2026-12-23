//! Asking luneod: its methods and its theme.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{Value, json};

use crate::ThemeArgs;

/// One question to luneod; blocks until it answers (`wait`: at most that long).
pub fn luneod(method: &str, params: Value, wait: Option<Duration>) -> Result<Value, String> {
    let e = |e: std::io::Error| e.to_string();
    let mut s = UnixStream::connect(luneo_proto::socket_path()?).map_err(|_| "luneo isn't running")?;
    s.set_read_timeout(wait).map_err(e)?;
    writeln!(s, "{}", json!({ "id": 1, "method": method, "params": params })).map_err(e)?;
    let mut l = String::new();
    BufReader::new(s).read_line(&mut l).map_err(e)?;
    let v: Value = serde_json::from_str(&l).map_err(|e| e.to_string())?;
    if v["ok"] == true { Ok(v["result"].clone()) } else { Err(v["error"]["message"].as_str().unwrap_or("no answer").into()) }
}

/// luneod's theme; None when it doesn't answer at once.
pub fn theme() -> Option<ThemeArgs> {
    of(&luneod("app.hello", Value::Null, Some(Duration::from_millis(200))).ok()?)
}

fn of(v: &Value) -> Option<ThemeArgs> {
    let mut t = ThemeArgs::default();
    let mut it = v["theme"].as_array()?.iter().filter_map(Value::as_str).map(String::from);
    while let Some(a) = it.next() {
        if let Err(e) = t.take(&a, || it.next()) {
            eprintln!("theme: {e}");
        }
    }
    Some(t)
}

/// Calls `f` with each theme luneod changes to, until `f` says no. Blocks; sleeps while nothing changes, and
/// waits for a luneod that restarts (its theme may be another one then).
pub fn follow_theme(mut f: impl FnMut(ThemeArgs) -> bool) {
    let mut again = false;
    loop {
        if let Some(s) = luneo_proto::socket_path().ok().and_then(|p| UnixStream::connect(p).ok())
            && writeln!(&s, "{}", json!({ "id": 1, "method": "subscribe", "params": { "events": ["theme"] } })).is_ok()
        {
            if again && theme().is_some_and(|t| !f(t)) {
                return;
            }
            for l in BufReader::new(s).lines().map_while(Result::ok) {
                let v: Value = serde_json::from_str(&l).unwrap_or_default();
                if v["event"] == "theme" && of(&v["data"]).is_some_and(|t| !f(t)) {
                    return;
                }
            }
        }
        again = true;
        std::thread::sleep(Duration::from_secs(2));
    }
}
