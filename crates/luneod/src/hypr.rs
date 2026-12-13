//! Hyprland event bus: socket2 on the main loop, a small model of monitors, workspaces and
//! the active window, and dispatch as Lua (`hl.dsp.*`, Hyprland ≥ 0.55).
//!
//! Triage (after Genoma): focus, title and urgency events patch the model in place;
//! structural events mark it dirty and one coalesced re-query (`j/monitors`, `j/workspaces`,
//! `j/activewindow`) runs 30 ms after the first of them. socket2 EOF reconnects with backoff.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::App;
use crate::ipc;

const QUERY_TIMEOUT: Duration = Duration::from_millis(1000);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Structural events within this window cause one re-query.
const REQUERY_DELAY: Duration = Duration::from_millis(30);

#[derive(Serialize, Debug, Clone, Default)]
pub struct Model {
    pub monitors: Vec<Monitor>,
    pub focused_monitor: Option<String>,
    pub workspaces: Vec<Workspace>,
    pub active_window: Option<Window>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Monitor {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub x: i64,
    #[serde(default)]
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub scale: f64,
    #[serde(rename(deserialize = "refreshRate"), default)]
    pub refresh: f64,
    /// Output this one mirrors ("none": none).
    #[serde(rename(deserialize = "mirrorOf"), default)]
    pub mirror_of: String,
    #[serde(rename(deserialize = "activeWorkspace"))]
    pub active_workspace: WsRef,
    /// The special workspace shown over this monitor (name empty: none).
    #[serde(rename(deserialize = "specialWorkspace"), default)]
    pub special_workspace: SpecialRef,
    pub focused: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct SpecialRef {
    #[serde(default)]
    pub name: String,
}


/// Hyprland 0.57 sends no `id` for special workspaces (older versions a negative one): read a
/// missing id as negative, which the rest of luneod already treats as special.
fn special_id() -> i64 {
    -99
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WsRef {
    #[serde(default = "special_id")]
    pub id: i64,
    pub name: String,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Workspace {
    #[serde(default = "special_id")]
    pub id: i64,
    pub name: String,
    pub monitor: String,
    pub windows: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Window {
    pub address: String,
    pub class: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
}

/// One window from `j/clients`.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Client {
    pub address: String,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    pub workspace: WsRef,
    #[serde(default)]
    pub mapped: bool,
    /// 0 = focused, 1 = before that …
    #[serde(rename(deserialize = "focusHistoryID"), default)]
    pub focus_history: i64,
    #[serde(default)]
    pub pid: i64,
    /// Global logical position and size.
    #[serde(default)]
    pub at: (i64, i64),
    #[serde(default)]
    pub size: (i64, i64),
    #[serde(default)]
    pub floating: bool,
    /// Pinned floating windows are drawn above the others on every workspace.
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub fullscreen: i64,
    /// Monitor id.
    #[serde(default)]
    pub monitor: i64,
    /// Matches the ext-foreign-toplevel identifier.
    #[serde(rename(deserialize = "stableId"), default)]
    pub stable_id: String,
}

pub struct Hypr {
    dir: PathBuf,
    pub model: Model,
    buf: Vec<u8>,
    dirty: bool,
    requery_scheduled: bool,
    backoff: Duration,
    /// `activewindow>>class,title` arrives just before `activewindowv2>>addr`.
    pending_window: Option<(String, String)>,
    pub connected: bool,
    /// Monitors changed or the config reloaded since the last requery (wsmap reconciles); the
    /// first requery after connecting counts as one.
    layout: Option<bool>,
    /// A workspace moved to another monitor (or was renamed): per-monitor workspaces re-check
    /// which block it belongs to.
    ws_moved: bool,
}

impl Hypr {
    /// Sends one request on the command socket and returns the reply.
    pub fn request(&self, cmd: &str) -> Result<String, String> {
        let mut s = UnixStream::connect(self.dir.join(".socket.sock")).map_err(|e| format!("hyprland socket: {e}"))?;
        s.set_read_timeout(Some(QUERY_TIMEOUT)).ok();
        s.set_write_timeout(Some(QUERY_TIMEOUT)).ok();
        s.write_all(cmd.as_bytes()).map_err(|e| format!("hyprland socket: {e}"))?;
        let mut out = String::new();
        s.read_to_string(&mut out).map_err(|e| format!("hyprland socket: {e}"))?;
        Ok(out)
    }

    /// Runs a Lua dispatcher expression, e.g. `hl.dsp.focus({ workspace = "3" })`.
    pub fn dispatch(&self, lua: &str) -> Result<(), String> {
        let r = self.request(&format!("dispatch {lua}"))?;
        if r.trim() == "ok" { Ok(()) } else { Err(format!("hyprland: {}", r.trim())) }
    }

    /// Runs a dispatcher on a thread: the reply can take tens of ms (a workspace switch), which
    /// would stall an animation frame.
    pub fn dispatch_bg(&self, lua: String) {
        let path = self.dir.join(".socket.sock");
        std::thread::spawn(move || {
            let run = || -> std::io::Result<String> {
                let mut s = UnixStream::connect(&path)?;
                s.set_read_timeout(Some(QUERY_TIMEOUT)).ok();
                s.write_all(format!("dispatch {lua}").as_bytes())?;
                let mut out = String::new();
                s.read_to_string(&mut out)?;
                Ok(out)
            };
            match run() {
                Ok(r) if r.trim() == "ok" => {}
                Ok(r) => eprintln!("luneod: hyprland: {}", r.trim()),
                Err(e) => eprintln!("luneod: hyprland socket: {e}"),
            }
        });
    }

    pub(crate) fn query<T: for<'de> Deserialize<'de>>(&self, what: &str) -> Result<T, String> {
        let r = self.request(&format!("j/{what}"))?;
        serde_json::from_str(&r).map_err(|e| format!("hyprland j/{what}: {e}"))
    }

    /// All windows (queried, not kept in the model).
    pub fn clients(&self) -> Result<Vec<Client>, String> {
        self.query("clients")
    }

    pub fn active_workspace(&self) -> Option<i64> {
        let name = self.model.focused_monitor.as_ref()?;
        self.model.monitors.iter().find(|m| &m.name == name).map(|m| m.active_workspace.id)
    }
}

/// Lua string literal.
pub fn lua_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Connects to the Hyprland instance of this session (none: Hyprland features stay off).
pub fn start(app: &mut App) {
    if std::env::var_os("LUNEO_WM").is_some() {
        eprintln!("luneod: running on luneo-wm, Hyprland features off");
        return;
    }
    let (Some(sig), Some(rt)) = (std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE"), std::env::var_os("XDG_RUNTIME_DIR"))
    else {
        eprintln!("luneod: HYPRLAND_INSTANCE_SIGNATURE not set, Hyprland features off");
        return;
    };
    app.core.hypr = Some(Hypr {
        dir: PathBuf::from(rt).join("hypr").join(sig),
        model: Model::default(),
        buf: Vec::new(),
        dirty: false,
        requery_scheduled: false,
        backoff: Duration::from_secs(1),
        pending_window: None,
        connected: false,
        layout: Some(false),
        ws_moved: false,
    });
    connect(app);
}

fn connect(app: &mut App) {
    let Some(h) = &mut app.core.hypr else { return };
    match UnixStream::connect(h.dir.join(".socket2.sock")).and_then(|s| s.set_nonblocking(true).map(|_| s)) {
        Ok(stream) => {
            h.buf.clear();
            h.connected = true;
            // A (re)connect may follow a Hyprland restart: rules are gone.
            h.layout = Some(true);
            h.backoff = Duration::from_secs(1);
            let res = app.handle().insert_source(Generic::new(stream, Interest::READ, Mode::Level), |_, s, app: &mut App| {
                Ok(read_events(app, s))
            });
            if let Err(e) = res {
                eprintln!("luneod: hyprland source: {e}");
            }
            requery(app);
        }
        Err(e) => {
            let delay = h.backoff;
            h.backoff = (h.backoff * 2).min(BACKOFF_MAX);
            eprintln!("luneod: hyprland socket2: {e}, retry in {}s", delay.as_secs());
            reconnect_later(app, delay);
        }
    }
}

fn reconnect_later(app: &mut App, delay: Duration) {
    let _ = app.handle().insert_source(Timer::from_duration(delay), |_, _, app: &mut App| {
        connect(app);
        TimeoutAction::Drop
    });
}

fn read_events(app: &mut App, s: &UnixStream) -> PostAction {
    let mut chunk = [0u8; 8192];
    let mut eof = false;
    loop {
        match (&*s).read(&mut chunk) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => app.core.hypr.as_mut().expect("hypr").buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                eof = true;
                break;
            }
        }
    }
    loop {
        let h = app.core.hypr.as_mut().expect("hypr");
        let Some(nl) = h.buf.iter().position(|&b| b == b'\n') else { break };
        let line: Vec<u8> = h.buf.drain(..=nl).collect();
        let line = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
        if let Some((ev, data)) = line.split_once(">>") {
            handle_event(app, ev, data);
        }
    }
    let h = app.core.hypr.as_mut().expect("hypr");
    let schedule = h.dirty && !h.requery_scheduled;
    h.requery_scheduled |= schedule;
    if eof {
        h.connected = false;
    }
    if schedule {
        // A short window catches bursts spread over several socket reads.
        let _ = app.handle().insert_source(Timer::from_duration(REQUERY_DELAY), |_, _, app: &mut App| {
            if let Some(h) = &mut app.core.hypr {
                h.requery_scheduled = false;
            }
            requery(app);
            TimeoutAction::Drop
        });
    }
    if eof {
        eprintln!("luneod: hyprland socket2 closed, reconnecting");
        reconnect_later(app, Duration::from_secs(1));
        return PostAction::Remove;
    }
    PostAction::Continue
}

fn addr(raw: &str) -> String {
    if raw.starts_with("0x") { raw.to_string() } else { format!("0x{raw}") }
}

fn handle_event(app: &mut App, ev: &str, data: &str) {
    let h = app.core.hypr.as_mut().expect("hypr");
    match ev {
        "focusedmonv2" => {
            let (mon, ws) = data.split_once(',').unwrap_or((data, ""));
            if h.model.focused_monitor.as_deref() == Some(mon) {
                return;
            }
            h.model.focused_monitor = Some(mon.to_string());
            for m in &mut h.model.monitors {
                m.focused = m.name == mon;
            }
            let ws: i64 = ws.parse().unwrap_or(0);
            set_osd_output(app);
            crate::ui::hypr_changed(app, false);
            ipc::broadcast(app, "hypr.focus", json!({ "monitor": mon, "workspace": ws }));
        }
        "workspacev2" => {
            let (id, name) = data.split_once(',').unwrap_or((data, data));
            let id: i64 = id.parse().unwrap_or(0);
            if let Some(m) = h.model.monitors.iter_mut().find(|m| Some(&m.name) == h.model.focused_monitor.as_ref()) {
                m.active_workspace = WsRef { id, name: name.to_string() };
            }
            crate::ui::hypr_changed(app, false);
            ipc::broadcast(app, "hypr.workspace", json!({ "id": id, "name": name }));
        }
        "activewindow" => {
            let (class, title) = data.split_once(',').unwrap_or((data, ""));
            h.pending_window = Some((class.to_string(), title.to_string()));
        }
        "activewindowv2" => {
            let pending = h.pending_window.take();
            let w = if data.is_empty() || data == "," {
                None
            } else {
                let (class, title) = pending.unwrap_or_default();
                Some(Window { address: addr(data), class, title, urgent: None })
            };
            if h.model.active_window == w {
                return;
            }
            let moved = h.model.active_window.as_ref().map(|a| &a.address) != w.as_ref().map(|a| &a.address);
            let old = h.model.active_window.as_ref().map(|a| a.address.clone());
            h.model.active_window = w.clone();
            if moved && let Some(old) = old {
                crate::islemap::focus_left(app, old);
            }
            if moved {
                crate::islecanvas::focus_changed(app);
            }
            ipc::broadcast(app, "hypr.window", json!(w));
            match &w {
                Some(w) if moved => crate::winpill::focused(app, &w.address),
                // Hyprland repeats activewindowv2 on every title change of the focused window (a
                // terminal's spinner: several a second): only a pill showing it needs the new title.
                Some(w) => crate::winpill::title_changed(app, &w.address),
                None => crate::winpill::changed(app),
            }
            if moved && let Some(w) = &w {
                crate::focusfx::focused(app, &w.address);
            }
        }
        "windowtitlev2" => {
            let (a, title) = data.split_once(',').unwrap_or((data, ""));
            if let Some(w) = &mut h.model.active_window
                && w.address == addr(a)
                && w.title != title
            {
                w.title = title.to_string();
                let w = w.clone();
                ipc::broadcast(app, "hypr.window", json!(w));
            }
            // Any window's title: background pills show it too.
            crate::winpill::title_changed(app, &addr(a));
        }
        "changefloatingmode" | "pin" => crate::winpill::changed(app),
        "urgent" => {
            ipc::broadcast(app, "hypr.urgent", json!({ "address": addr(data) }));
        }
        "monitoraddedv2" | "monitorremovedv2" => {
            h.layout = Some(h.layout.unwrap_or(false));
            h.dirty = true;
        }
        "configreloaded" => {
            h.layout = Some(true);
            h.dirty = true;
        }
        "movewindowv2" => {
            h.dirty = true;
            let d = data.to_string();
            crate::desktop::window_moved(app, &d);
        }
        "moveworkspacev2" => {
            h.dirty = true;
            h.ws_moved = true;
        }
        "openwindow" => {
            h.dirty = true;
            let d = data.to_string();
            crate::islands::window_opened(app, &d);
        }
        "closewindow" => {
            h.dirty = true;
            crate::islemap::window_closed(app, &addr(data));
        }
        "createworkspacev2" | "destroyworkspacev2" | "renameworkspace" | "fullscreen" => h.dirty = true,
        // v1 duplicates of v2 events and everything else: ignored. Layer events
        // (openlayer/closelayer) come in bursts from other shells and change nothing in the
        // model yet; they matter once surfaces need reserved zones.
        _ => {}
    }
}

/// Re-reads the model shortly: after changes Hyprland sends no event for (workspace.change_id).
pub fn requery_later(app: &mut App) {
    let Some(h) = &mut app.core.hypr else { return };
    if h.requery_scheduled {
        return;
    }
    h.requery_scheduled = true;
    let _ = app.handle().insert_source(Timer::from_duration(REQUERY_DELAY), |_, _, app: &mut App| {
        if let Some(h) = &mut app.core.hypr {
            h.requery_scheduled = false;
        }
        requery(app);
        TimeoutAction::Drop
    });
}

/// Re-reads monitors, workspaces and the active window (startup and structural events).
fn requery(app: &mut App) {
    let Some(h) = &mut app.core.hypr else { return };
    h.dirty = false;
    let monitors: Result<Vec<Monitor>, _> = h.query("monitors");
    let workspaces: Result<Vec<Workspace>, _> = h.query("workspaces");
    let active: Result<serde_json::Value, _> = h.query("activewindow");
    match (monitors, workspaces) {
        (Ok(m), Ok(w)) => {
            h.model.focused_monitor = m.iter().find(|m| m.focused).map(|m| m.name.clone());
            h.model.monitors = m;
            h.model.workspaces = w;
        }
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("luneod: {e}");
            return;
        }
    }
    if let Ok(a) = active {
        h.model.active_window = serde_json::from_value::<Window>(a).ok().filter(|w| !w.address.is_empty());
    }
    set_osd_output(app);
    crate::ui::hypr_changed(app, true);
    crate::islecanvas::changed(app);
    crate::system::monitors_changed(app);
    crate::capture::testmon::monitors_changed(app);
    crate::monitors::changed(app);
    crate::bluetooth::outputs_changed(app);
    if let Some(reloaded) = app.core.hypr.as_mut().and_then(|h| h.layout.take()) {
        // A wl_output counts once Hyprland lists it (App::user_output_names).
        crate::background::sync(app);
        crate::desktop::layout_changed(app);
        if let Some(h) = app.core.hypr.as_mut() {
            h.ws_moved = false;
        }
        crate::wsmap::reconcile(app, reloaded);
        crate::islands::send_size(app, reloaded);
        if reloaded {
            crate::desktop::reloaded(app);
        }
    } else if app.core.hypr.as_mut().is_some_and(|h| std::mem::take(&mut h.ws_moved)) {
        crate::wsmap::moved(app);
    }
    let model = app.core.hypr.as_ref().map(|h| h.model.clone());
    ipc::broadcast(app, "hypr.changed", json!(model));
}

/// The OSD follows the focused monitor.
fn set_osd_output(app: &mut App) {
    if let Some(h) = &app.core.hypr {
        app.output = h.model.focused_monitor.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lua_strings_are_escaped() {
        assert_eq!(lua_str(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(lua_str("x\ny"), "\"x\\ny\"");
    }
}
