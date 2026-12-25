//! The lines to luneod: the conversation as it changes (the `ai` event) and what the window asks for (`app.chat`).

use std::time::Duration;

use luneo_kit::desk::{self, News};
use luneo_kit::Cx;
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
pub fn start(cx: &mut C) {
    cx.follow("ai", |a, cx, n| match n {
        // The whole of it once; then what changes.
        News::Up => a.load(cx),
        News::Said(v) => a.told(cx, v),
        // luneod restarts, or the AI was switched off.
        News::Down => a.lost(cx),
    });
}
