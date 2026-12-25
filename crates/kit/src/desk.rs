//! luneod for a window: its methods, its theme and its events.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use calloop::channel::Sender;
use serde_json::{Value, json};

use crate::{App, Cx, Job, ThemeArgs};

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

/// What [`Cx::follow`] hears of a luneod event.
pub enum News {
    /// luneod is there (again): what it said before may be old.
    Up,
    Said(Value),
    /// luneod is gone (a restart): what it said doesn't count until it is back.
    Down,
}

/// Follows an event of luneod.
pub(crate) type Follower<A> = (&'static str, fn(&mut A, &mut Cx<A>, News));

/// Follows luneod for a window: one connection for `on` and, with `themes`, its theme. Ends with the window; sleeps
/// while nothing changes and waits for a luneod that restarts.
pub(crate) fn follow<A: App>(tx: &Sender<Job<A>>, on: &[Follower<A>], themes: bool) {
    let mut events: Vec<&str> = on.iter().map(|f| f.0).collect();
    if themes {
        events.push("theme");
    }
    let subscribe = json!({ "id": 1, "method": "subscribe", "params": { "events": events } });
    let to_theme = |t: ThemeArgs| -> Job<A> {
        let t = t.theme();
        Box::new(move |a, cx| {
            cx.theme = t;
            a.themed(cx);
            cx.redraw();
        })
    };
    let all = |n: fn() -> News| on.iter().all(|&(_, f)| tx.send(Box::new(move |a, cx| f(a, cx, n()))).is_ok());
    // None: the first try.
    let mut there = None;
    loop {
        if let Some(s) = luneo_proto::socket_path().ok().and_then(|p| UnixStream::connect(p).ok())
            && writeln!(&s, "{subscribe}").is_ok()
        {
            // Its theme may be another one now.
            let new = (themes && there.is_some()).then(theme).flatten();
            if new.is_some_and(|t| tx.send(to_theme(t)).is_err()) || !all(|| News::Up) {
                return;
            }
            there = Some(true);
            for l in BufReader::new(s).lines().map_while(Result::ok) {
                let mut v: Value = serde_json::from_str(&l).unwrap_or_default();
                let d = v["data"].take();
                let sent = if let Some(&(_, f)) = on.iter().find(|f| v["event"] == f.0) {
                    tx.send(Box::new(move |a, cx| f(a, cx, News::Said(d))))
                } else if v["event"] == "theme"
                    && let Some(t) = of(&d)
                {
                    tx.send(to_theme(t))
                } else {
                    continue;
                };
                if sent.is_err() {
                    return;
                }
            }
        }
        if there != Some(false) && !all(|| News::Down) {
            return;
        }
        there = Some(false);
        std::thread::sleep(Duration::from_secs(1));
    }
}
