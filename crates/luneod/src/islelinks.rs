//! Lines between windows on an island (B-131, KC 2026-12-13): they show real relations, nothing
//! decorative.
//!
//! - Origin: a window opened from another one (its process descends from that window's process,
//!   or an agent started it through luneo) is linked to it, and it joins its origin's island.
//! - Work: while an agent acts on a window (clicks, keys, typing in it), a bright line runs from
//!   the agent's terminal to that window; it fades out `WORK_SHOW` after the last action.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::Value as Json;

use crate::app::App;
use crate::hypr::Client;

/// How long a work line stays after the agent's last action there.
pub const WORK_SHOW: Duration = Duration::from_secs(8);
/// A window an agent starts through luneo counts as the agent's if it opens within this time.
const EXEC_WINDOW: Duration = Duration::from_secs(15);
/// Process generations walked up from a new window to find its origin.
const DEPTH: usize = 16;

#[derive(Default)]
pub struct Links {
    /// child window address → the window it came from.
    origin: HashMap<String, String>,
    /// agent window → (window it acts on, when it last did).
    work: HashMap<String, (String, Instant)>,
    /// An agent started a program: (agent window, when).
    exec: Option<(String, Instant)>,
}

impl Links {
    /// For introspect: origins (child → parent) and agents at work (agent → window, seconds ago).
    pub fn state(&self) -> Json {
        serde_json::json!({
            "origin": self.origin,
            "work": self.work.iter().map(|(k, (v, at))| (k.clone(), serde_json::json!({ "window": v, "ago_s": at.elapsed().as_secs() }))).collect::<serde_json::Map<_, _>>(),
        })
    }
}

/// A line to draw: from, to, live (an agent at work) or origin.
#[derive(Clone, Debug, PartialEq, Hash)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub work: bool,
}

fn ppid(pid: i64) -> Option<i64> {
    let st = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    st.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok().filter(|&p: &i64| p > 1)
}

/// The window whose process `pid` descends from (itself included when `include_self`).
fn window_above(clients: &[Client], pid: i64, include_self: bool) -> Option<String> {
    let mut p = if include_self { Some(pid) } else { ppid(pid) };
    for _ in 0..DEPTH {
        let cur = p?;
        if let Some(c) = clients.iter().find(|c| c.pid == cur && c.pid > 0) {
            return Some(c.address.clone());
        }
        p = ppid(cur);
    }
    None
}

/// A window opened (after it settled): finds where it came from. Returns that window.
pub fn opened(app: &mut App, clients: &[Client], addr: &str) -> Option<String> {
    let c = clients.iter().find(|c| c.address == addr)?;
    let mut from = (c.pid > 0).then(|| window_above(clients, c.pid, false)).flatten().filter(|a| a != addr);
    let links = &mut app.ui.canvas.links;
    if from.is_none()
        && let Some((agent, at)) = links.exec.take()
        && at.elapsed() < EXEC_WINDOW
        && agent != addr
    {
        from = Some(agent);
    }
    let from = from?;
    links.origin.insert(addr.to_string(), from.clone());
    Some(from)
}

/// An agent (IPC `client`) is about to run `tool`: remembers what it acts on.
pub fn acting(app: &mut App, client: u64, tool: &str, args: &Json) {
    use crate::capture::control as ctl;
    let Some(pid) = crate::ipc::peer_pid(app, client) else { return };
    let Some(h) = app.core.hypr.as_ref() else { return };
    let Ok(clients) = h.clients() else { return };
    let Some(agent) = window_above(&clients, pid as i64, true) else { return };
    match tool {
        crate::capture::launch::EXEC | "app_launch" | "app_run" => {
            app.ui.canvas.links.exec = Some((agent, Instant::now()));
        }
        ctl::CLICK | ctl::DRAG | ctl::SCROLL | ctl::KEY | ctl::KEY_DOWN | ctl::TYPE | ctl::MOUSE_DOWN => {
            let named = args["window"].as_str().filter(|a| clients.iter().any(|c| c.address == *a)).map(str::to_string);
            match named {
                Some(w) => work(app, agent, w),
                // No window named: the one focused right after the action (a click focuses it).
                None => {
                    let t = calloop::timer::Timer::from_duration(Duration::from_millis(350));
                    let _ = app.handle().insert_source(t, move |_, _, app: &mut App| {
                        let w = app.core.hypr.as_ref().and_then(|h| h.clients().ok()).and_then(|cs| cs.into_iter().find(|c| c.focus_history == 0).map(|c| c.address));
                        if let Some(w) = w {
                            work(app, agent.clone(), w);
                        }
                        calloop::timer::TimeoutAction::Drop
                    });
                }
            }
        }
        _ => {}
    }
}

fn work(app: &mut App, agent: String, target: String) {
    if agent == target {
        return;
    }
    let fresh = !app.ui.canvas.links.work.get(&agent).is_some_and(|(t, at)| *t == target && at.elapsed() < WORK_SHOW);
    app.ui.canvas.links.work.insert(agent, (target, Instant::now()));
    if fresh {
        crate::islecanvas::changed(app);
    }
    // Gone again after the last action.
    crate::islecanvas::changed_in(app, WORK_SHOW + Duration::from_millis(100));
}

/// The links among `addrs` (one island's windows); forgets windows that are gone.
pub fn among(app: &mut App, all: &[Client], addrs: &[&str]) -> Vec<Link> {
    let links = &mut app.ui.canvas.links;
    let alive = |a: &String| all.iter().any(|c| &c.address == a);
    links.origin.retain(|k, v| alive(k) && alive(v));
    links.work.retain(|k, (v, at)| alive(k) && alive(v) && at.elapsed() < WORK_SHOW);
    let here = |a: &String| addrs.contains(&a.as_str());
    let mut out: Vec<Link> = links
        .origin
        .iter()
        .filter(|(k, v)| here(k) && here(v))
        .map(|(k, v)| Link { from: v.clone(), to: k.clone(), work: false })
        .collect();
    out.extend(links.work.iter().filter(|(k, (v, _))| here(k) && here(v)).map(|(k, (v, _))| Link { from: k.clone(), to: v.clone(), work: true }));
    out.sort_by(|a, b| (&a.from, &a.to, a.work).cmp(&(&b.from, &b.to, b.work)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process_has_no_window_above() {
        assert_eq!(window_above(&[], std::process::id() as i64, true), None);
    }
}
