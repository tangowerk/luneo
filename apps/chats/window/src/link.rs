//! The line to luneo-wa, which connects again by itself when luneo-wa went away (update, restart).

use luneo_kit::Cx;
use luneo_kit::link::{self, Said, Service};
use serde_json::Value;

use crate::Chats;

pub type Wa = link::Link<Chats>;

/// Sends a command whose answer doesn't matter.
pub fn tell(wa: &mut Wa, v: Value) -> bool {
    wa.ask(v, |_, _, _| {})
}

/// Keeps the connection up for as long as the window is open.
pub fn start(cx: &Cx<Chats>) {
    let said = |a: &mut Chats, cx: &mut Cx<Chats>, s| match s {
        Said::Up => a.connected(cx),
        Said::Event(v) => a.event(cx, v),
        Said::Down => a.lost(cx),
        Said::Failed(_) => {}
    };
    // luneod keeps the service up; without luneod this window does.
    link::start(cx, Service { name: "luneo-wa", keep: true, greets: true, lost: "the connection was lost", link: |a| &mut a.wa, said });
}
