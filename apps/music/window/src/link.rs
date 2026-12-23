//! The lines to luneo-tunes (search, queue; started when it isn't there) and to luneod (what plays, whatever player).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::{Cx, desk};
use serde_json::{Value, json};

use crate::Music;

const SERVICE: &str = "luneo-tunes";

type C = Cx<Music>;
type Answer = Box<dyn FnOnce(&mut Music, &mut C, Value)>;

#[derive(Default)]
pub struct Tunes {
    out: Option<UnixStream>,
    next: u64,
    waiting: HashMap<u64, Answer>,
}

impl Tunes {
    /// Sends a command; `done` gets the answer (`ok`: false with an `error`, also when the line is down).
    pub fn ask(&mut self, mut v: Value, done: impl FnOnce(&mut Music, &mut C, Value) + 'static) -> bool {
        let Some(out) = &mut self.out else { return false };
        self.next += 1;
        v["req"] = json!(self.next);
        let sent = writeln!(out, "{v}").is_ok();
        if sent {
            self.waiting.insert(self.next, Box::new(done));
        }
        sent
    }

    /// Sends a command; only an error is shown.
    pub fn tell(&mut self, v: Value) {
        self.ask(v, |a, _, r| {
            if r["ok"] != true {
                a.note = r["error"].as_str().map(String::from);
            }
        });
    }
}

/// Runs an action of luneod off the loop; only an error is shown.
pub fn act(cx: &C, name: &'static str, params: Value) {
    let run = move || desk::luneod("action.run", json!({ "name": name, "params": params }), Some(Duration::from_secs(5)));
    cx.spawn(run, |a: &mut Music, cx, r| {
        a.note = r.err();
        cx.redraw();
    });
}

/// Keeps both lines up for as long as the window is open.
pub fn start(cx: &C) {
    let tx = cx.sender();
    std::thread::spawn(move || {
        let mut tries = 0;
        loop {
            let s = luneo_proto::apps::socket(SERVICE).and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            let Ok(s) = s else {
                // Every few seconds, should it fail to come up.
                if tries % 100 == 0
                    && let Err(e) = luneo_proto::apps::start(SERVICE, false)
                {
                    eprintln!("luneo-music: {e}");
                    let say = move |a: &mut Music, cx: &mut C| {
                        a.note = Some(format!("the music service doesn't start: {e}"));
                        cx.redraw();
                    };
                    if tx.send(Box::new(say)).is_err() {
                        return;
                    }
                }
                tries += 1;
                std::thread::sleep(Duration::from_millis(30));
                continue;
            };
            tries = 0;
            let Ok(w) = s.try_clone() else { continue };
            let up = move |a: &mut Music, cx: &mut C| {
                a.tunes.out = Some(w);
                a.tunes.tell(json!({ "cmd": "hello" }));
                a.connected(cx);
            };
            if tx.send(Box::new(up)).is_err() {
                return;
            }
            for l in BufReader::new(s).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                if tx.send(Box::new(move |a: &mut Music, cx: &mut C| incoming(a, cx, v))).is_err() {
                    return;
                }
            }
            let lost = |a: &mut Music, cx: &mut C| {
                a.tunes.out = None;
                a.state(&Value::Null);
                for (_, f) in std::mem::take(&mut a.tunes.waiting) {
                    f(a, cx, json!({ "ok": false, "error": "the music service ended" }));
                }
                cx.redraw();
            };
            if tx.send(Box::new(lost)).is_err() {
                return;
            }
        }
    });
    let tx = cx.sender();
    std::thread::spawn(move || {
        loop {
            let s = luneo_proto::socket_path().and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            if let Ok(mut s) = s
                && writeln!(s, "{}", json!({ "id": 1, "method": "subscribe", "params": { "events": ["media"] } })).is_ok()
            {
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    let Ok(mut v) = serde_json::from_str::<Value>(&l) else { continue };
                    if v["event"] != "media" {
                        continue;
                    }
                    let d = v["data"].take();
                    if tx.send(Box::new(move |a: &mut Music, cx: &mut C| a.media(cx, d))).is_err() {
                        return;
                    }
                }
            }
            // luneod restarts: what it said doesn't count until it is back.
            if tx.send(Box::new(|a: &mut Music, cx: &mut C| a.media(cx, Value::Null))).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

fn incoming(a: &mut Music, cx: &mut C, v: Value) {
    match v["ev"].as_str().unwrap_or("") {
        "reply" => {
            if let Some(f) = v["req"].as_u64().and_then(|r| a.tunes.waiting.remove(&r)) {
                f(a, cx, v);
            }
        }
        "state" => a.state(&v),
        "show" => {
            if let Some(q) = v["query"].as_str() {
                a.look_for(cx, q);
            }
        }
        "settings" => a.settings(&v["settings"]),
        "note" => a.note = v["text"].as_str().map(String::from),
        _ => {}
    }
    cx.redraw();
}
