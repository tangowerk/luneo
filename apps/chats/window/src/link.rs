//! The line to luneo-wa: JSON lines over its socket. A thread reads and hands every line to the app;
//! when luneo-wa goes away (update, restart) it connects again by itself.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::Cx;
use serde_json::{Value, json};

use crate::Chats;

type Answer = Box<dyn FnOnce(&mut Chats, &mut Cx<Chats>, Value)>;

const RETRY: Duration = Duration::from_millis(700);

#[derive(Default)]
pub struct Wa {
    out: Option<UnixStream>,
    next: u64,
    waiting: HashMap<u64, Answer>,
}

impl Wa {
    pub fn up(&self) -> bool {
        self.out.is_some()
    }

    /// Sends a command; `done` gets the answer (with `ok: false` too, also when the line is down).
    pub fn ask(&mut self, mut v: Value, done: impl FnOnce(&mut Chats, &mut Cx<Chats>, Value) + 'static) -> bool {
        let Some(out) = &mut self.out else { return false };
        self.next += 1;
        v["req"] = json!(self.next);
        if writeln!(out, "{v}").is_err() {
            return false;
        }
        self.waiting.insert(self.next, Box::new(done));
        true
    }

    pub fn tell(&mut self, v: Value) -> bool {
        self.ask(v, |_, _, _| {})
    }
}

/// Keeps the connection up for as long as the window is open.
pub fn start(cx: &Cx<Chats>) {
    let tx = cx.sender();
    let _ = std::thread::Builder::new().name("luneo-wa-link".into()).spawn(move || {
        let mut tries = 0u32;
        loop {
            let s = luneo_proto::apps::socket("luneo-wa").and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            if let Ok(s) = s
                && let Ok(w) = s.try_clone()
            {
                let mut r = BufReader::new(s);
                let mut line = String::new();
                // A refused connection ends before its first line.
                let mut up = Some(w);
                loop {
                    line.clear();
                    if !r.read_line(&mut line).is_ok_and(|n| n > 0) {
                        break;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    let w = up.take();
                    let job = move |a: &mut Chats, cx: &mut Cx<Chats>| {
                        if let Some(w) = w {
                            a.wa.out = Some(w);
                            a.connected(cx);
                        }
                        incoming(a, cx, v);
                    };
                    if tx.send(Box::new(job)).is_err() {
                        return;
                    }
                }
                if up.is_none() && tx.send(Box::new(lost)).is_err() {
                    return;
                }
            }
            // luneod keeps the service up; without luneod this window does.
            if tries % 20 == 3
                && let Err(e) = luneo_proto::apps::start("luneo-wa", true)
            {
                eprintln!("luneo-chats: {e}");
            }
            tries += 1;
            std::thread::sleep(RETRY);
        }
    });
}

fn incoming(a: &mut Chats, cx: &mut Cx<Chats>, v: Value) {
    if v["ev"] == "reply" {
        if let Some(f) = v["req"].as_u64().and_then(|r| a.wa.waiting.remove(&r)) {
            f(a, cx, v);
        }
    } else {
        a.event(cx, v);
    }
    cx.redraw();
}

fn lost(a: &mut Chats, cx: &mut Cx<Chats>) {
    a.wa.out = None;
    for (_, f) in std::mem::take(&mut a.wa.waiting) {
        f(a, cx, json!({ "ok": false, "error": "the connection was lost" }));
    }
    a.lost(cx);
    cx.redraw();
}
