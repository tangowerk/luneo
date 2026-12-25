//! The line to luneo-pod (started when it isn't there).

use luneo_kit::Cx;
use luneo_kit::link::{self, Said, Service};
use serde_json::Value;

use crate::Podcasts;

pub type Pod = link::Link<Podcasts>;

/// Sends a command; only an error is shown.
pub fn tell(pod: &mut Pod, v: Value) {
    pod.ask(v, |a, _, r| {
        if r["ok"] != true {
            a.note = r["error"].as_str().map(crate::sentence);
        }
    });
}

/// Keeps the connection up for as long as the window is open.
pub fn start(cx: &Cx<Podcasts>) {
    let said = |a: &mut Podcasts, cx: &mut Cx<Podcasts>, s| match s {
        Said::Up => a.connected(cx),
        Said::Event(v) => a.event(cx, v),
        Said::Down => {}
        Said::Failed(e) => a.note = Some(format!("The podcast service doesn't start: {e}")),
    };
    link::start(cx, Service { name: "luneo-pod", keep: false, greets: false, lost: "the podcast service ended", link: |a| &mut a.pod, said });
}
