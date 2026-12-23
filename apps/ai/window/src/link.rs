//! The lines to luneod: the conversation as it changes (the `ai` event) and what the window asks for (`app.chat`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::{Cx, desk};
use serde_json::{Value, json};

use crate::Ai;

type C = Cx<Ai>;

/// Asks luneod off the loop; `then` gets the answer.
pub fn chat(cx: &C, mut p: Value, then: impl FnOnce(&mut Ai, &mut C, Result<Value, String>) + Send + 'static) {
    p["app"] = json!("ai");
    // A question with context waits for a picture and its text.
    let run = move || desk::luneod("app.chat", p, Some(Duration::from_secs(40)));
    cx.spawn(run, move |a: &mut Ai, cx, r| {
        then(a, cx, r);
        cx.redraw();
    });
}

/// The same when only an error is worth saying.
pub fn tell(cx: &C, p: Value) {
    chat(cx, p, |a, _, r| {
        if let Err(e) = r {
            a.note = Some((e, true));
        }
    });
}

/// Follows luneod's `ai` event for as long as the window is open.
pub fn start(cx: &C) {
    let tx = cx.sender();
    std::thread::spawn(move || {
        loop {
            let s = luneo_proto::socket_path().and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            if let Ok(mut s) = s
                && writeln!(s, "{}", json!({ "id": 1, "method": "subscribe", "params": { "events": ["ai"] } })).is_ok()
            {
                // The whole of it once; then what changes.
                if tx.send(Box::new(|a: &mut Ai, cx: &mut C| a.load(cx))).is_err() {
                    return;
                }
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    let Ok(mut v) = serde_json::from_str::<Value>(&l) else { continue };
                    if v["event"] != "ai" {
                        continue;
                    }
                    let d = v["data"].take();
                    if tx.send(Box::new(move |a: &mut Ai, cx: &mut C| a.told(cx, d))).is_err() {
                        return;
                    }
                }
            }
            // luneod restarts, or the AI was switched off.
            if tx.send(Box::new(|a: &mut Ai, cx: &mut C| a.lost(cx))).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}
