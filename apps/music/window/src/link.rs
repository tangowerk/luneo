//! The lines to luneo-tunes (search, queue; started when it isn't there) and to luneod (what plays, whatever player).

use std::time::Duration;

use luneo_kit::desk::{self, News};
use luneo_kit::link::{self, Said, Service};
use luneo_kit::Cx;
use serde_json::{Value, json};

use crate::Music;

type C = Cx<Music>;
pub type Tunes = link::Link<Music>;

/// Sends a command; only an error is shown.
pub fn tell(tunes: &mut Tunes, v: Value) {
    tunes.ask(v, |a, _, r| {
        if r["ok"] != true {
            a.note = r["error"].as_str().map(String::from);
        }
    });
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
pub fn start(cx: &mut C) {
    let said = |a: &mut Music, cx: &mut C, s| match s {
        Said::Up => {
            tell(&mut a.tunes, json!({ "cmd": "hello" }));
            a.connected(cx);
        }
        Said::Event(v) => event(a, cx, &v),
        Said::Down => a.state(&Value::Null),
        Said::Failed(e) => a.note = Some(format!("the music service doesn't start: {e}")),
    };
    link::start(cx, Service { name: "luneo-tunes", keep: false, greets: false, lost: "the music service ended", link: |a| &mut a.tunes, said });
    cx.follow("media", |a, cx, n| match n {
        News::Up => {}
        News::Said(v) => a.media(cx, v),
        News::Down => a.media(cx, Value::Null),
    });
}

fn event(a: &mut Music, cx: &mut C, v: &Value) {
    match v["ev"].as_str().unwrap_or("") {
        "state" => a.state(v),
        "show" => {
            if let Some(q) = v["query"].as_str() {
                a.look_for(cx, q);
            }
        }
        "settings" => a.settings(&v["settings"]),
        "note" => a.note = v["text"].as_str().map(String::from),
        _ => {}
    }
}
