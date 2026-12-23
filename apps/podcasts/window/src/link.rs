//! The lines to luneo-pod (started when it isn't there) and, for the theme and the file dialog, to luneod.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::Cx;
pub use luneo_kit::desk::{luneod, theme};
use serde_json::{Value, json};

use crate::Podcasts;

type Answer = Box<dyn FnOnce(&mut Podcasts, &mut Cx<Podcasts>, Value)>;

#[derive(Default)]
pub struct Pod {
    out: Option<UnixStream>,
    next: u64,
    waiting: HashMap<u64, Answer>,
}

impl Pod {
    /// Sends a command; `done` gets the answer (`ok`: false with an `error`, also when the line is down).
    pub fn ask(&mut self, mut v: Value, done: impl FnOnce(&mut Podcasts, &mut Cx<Podcasts>, Value) + 'static) {
        let Some(out) = &mut self.out else { return };
        self.next += 1;
        v["req"] = json!(self.next);
        if writeln!(out, "{v}").is_ok() {
            self.waiting.insert(self.next, Box::new(done));
        }
    }

    /// Sends a command; only an error is shown.
    pub fn tell(&mut self, v: Value) {
        self.ask(v, |a, _, r| {
            if r["ok"] != true {
                a.note = r["error"].as_str().map(crate::sentence);
            }
        });
    }
}

/// Keeps the connection up for as long as the window is open.
pub fn start(cx: &Cx<Podcasts>) {
    let tx = cx.sender();
    let _ = std::thread::Builder::new().name("luneo-pod-link".into()).spawn(move || {
        let mut tries = 0;
        loop {
            let s = luneo_proto::apps::socket("luneo-pod").and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            let Ok(s) = s else {
                // Every few seconds, should it fail to come up.
                if tries % 100 == 0
                    && let Err(e) = luneo_proto::apps::start("luneo-pod", false)
                {
                    eprintln!("luneo-podcasts: {e}");
                    let say = move |a: &mut Podcasts, cx: &mut Cx<Podcasts>| {
                        a.note = Some(format!("The podcast service doesn't start: {e}"));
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
            let up = move |a: &mut Podcasts, cx: &mut Cx<Podcasts>| {
                a.pod.out = Some(w);
                a.connected(cx);
            };
            if tx.send(Box::new(up)).is_err() {
                return;
            }
            for l in BufReader::new(s).lines().map_while(Result::ok) {
                let Ok(v) = serde_json::from_str::<Value>(&l) else { continue };
                if tx.send(Box::new(move |a: &mut Podcasts, cx: &mut Cx<Podcasts>| incoming(a, cx, v))).is_err() {
                    return;
                }
            }
            let lost = |a: &mut Podcasts, cx: &mut Cx<Podcasts>| {
                a.pod.out = None;
                for (_, f) in std::mem::take(&mut a.pod.waiting) {
                    f(a, cx, json!({ "ok": false, "error": "the podcast service ended" }));
                }
                cx.redraw();
            };
            if tx.send(Box::new(lost)).is_err() {
                return;
            }
        }
    });
}

fn incoming(a: &mut Podcasts, cx: &mut Cx<Podcasts>, v: Value) {
    if v["ev"] == "reply" {
        if let Some(f) = v["req"].as_u64().and_then(|r| a.pod.waiting.remove(&r)) {
            f(a, cx, v);
        }
    } else {
        a.event(cx, v);
    }
    cx.redraw();
}
