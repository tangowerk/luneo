//! The lines to luneod: the sessions as they change, actions, the picture of a test monitor.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use luneo_kit::{Cx, desk};
use serde_json::{Value, json};

use crate::Agents;

type C = Cx<Agents>;

/// Runs an action of luneod off the loop; only an error is shown.
pub fn act(cx: &C, name: &'static str, params: Value) {
    // `app.…` is a request of its own, no action.
    let (method, params) = if name.starts_with("app.") { (name, params) } else { ("action.run", json!({ "name": name, "params": params })) };
    let run = move || desk::luneod(method, params, Some(Duration::from_secs(5)));
    cx.spawn(run, |a: &mut Agents, cx, r| {
        a.note = r.err();
        cx.redraw();
    });
}

/// The picture of test monitor `mon`, at most `w` × `h`: its size and pixels.
pub fn picture(mon: &str, w: u32, h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let v = desk::luneod("app.picture", json!({ "app": "agents", "monitor": mon, "w": w, "h": h }), Some(Duration::from_secs(4)))?;
    let path = v["path"].as_str().ok_or("no picture")?;
    let px = std::fs::read(path).map_err(|e| format!("{path}: {e}"));
    let _ = std::fs::remove_file(path);
    let (px, w, h) = (px?, v["w"].as_u64().unwrap_or(0) as u32, v["h"].as_u64().unwrap_or(0) as u32);
    if w == 0 || px.len() != w as usize * h as usize * 4 { Err("a broken picture".into()) } else { Ok((w, h, px)) }
}

/// Follows luneod's `agents` event for as long as the window is open.
pub fn start(cx: &C) {
    let tx = cx.sender();
    std::thread::spawn(move || {
        loop {
            let s = luneo_proto::socket_path().and_then(|p| UnixStream::connect(p).map_err(|e| e.to_string()));
            if let Ok(mut s) = s
                && writeln!(s, "{}", json!({ "id": 1, "method": "subscribe", "params": { "events": ["agents"] } })).is_ok()
            {
                for l in BufReader::new(s).lines().map_while(Result::ok) {
                    let Ok(mut v) = serde_json::from_str::<Value>(&l) else { continue };
                    if v["event"] != "agents" {
                        continue;
                    }
                    let d = v["data"].take();
                    if tx.send(Box::new(move |a: &mut Agents, cx: &mut C| a.told(cx, Some(d)))).is_err() {
                        return;
                    }
                }
            }
            // luneod restarts: what it said doesn't count until it is back.
            if tx.send(Box::new(|a: &mut Agents, cx: &mut C| a.told(cx, None))).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}
