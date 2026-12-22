//! IPC types shared by `luneod` and the `luneo` CLI.
//!
//! One JSON object per line over `$XDG_RUNTIME_DIR/luneo-$WAYLAND_DISPLAY.sock`:
//! request `{"id":1,"method":"action.run","params":{…}}`, reply
//! `{"id":1,"ok":true,"result":…}` or `{"id":1,"ok":false,"error":{"code":…,"message":…}}`.
//! After `subscribe` the connection additionally receives `{"event":…,"data":…}` lines.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Longest accepted request line; longer ones close the connection.
pub const MAX_LINE: usize = 64 * 1024;

/// Methods besides the actions themselves.
pub mod claude;
pub mod cond;
pub mod devonly;
pub mod doctor;
pub mod session;
pub mod spawn;

pub mod method {
    /// `{"name","params"?,"dry_run"?,"confirm"?}` → [`super::RunResult`]
    pub const RUN: &str = "action.run";
    /// → list of [`super::ActionInfo`]
    pub const ACTIONS: &str = "action.list";
    /// `{"dry_run"?}` → [`super::RunResult`] of the inverse that was run
    pub const UNDO: &str = "undo";
    /// → curated state (schema `state/1`: agents, notify, capture, dictation); events
    /// `state.<area>` carry an area again after it changed (subscribe to `state.`)
    pub const STATE: &str = "state";
    /// `{"limit"?}` → recent journal entries, newest last
    pub const JOURNAL: &str = "journal";
    /// → surfaces, state, config path, actions
    pub const INTROSPECT: &str = "introspect";
    /// `{"events"?: [names]}`: from now on events arrive on this connection
    pub const SUBSCRIBE: &str = "subscribe";
    /// → `{"version"}`
    pub const PING: &str = "ping";
    /// A message of luneo's browser extension, relayed by `luneo` as its Native Messaging host
    /// (B-199 step 4); luneod answers with `browser.cmd` events.
    pub const BROWSER_EVENT: &str = "browser.event";
    /// Re-reads the config file now (it is also watched).
    pub const RELOAD: &str = "config.reload";
    /// → MCP tool list `[{"name","description","inputSchema"}]` (for `luneo mcp`)
    pub const MCP_TOOLS: &str = "mcp.tools";
    /// `{"tool","args"?,"session"?,"agent"?}` → `{"text","is_error"}`; the reply may wait for
    /// the user's confirmation in the palette.
    pub const MCP_CALL: &str = "mcp.call";
    /// The MCP client cancelled a deferred `mcp.call` of this connection (`id`: that request's id).
    pub const MCP_CANCEL: &str = "mcp.cancel";
    /// Claude Code's PermissionRequest hook (`luneo claude-permission`, M14c): `{"session_id",
    /// "tool_name","tool_input","cwd"}` → `{"behavior": "allow"|"deny"|null, "message"?}`; the
    /// reply waits until the user answers in the panel (null: answered elsewhere or gone).
    pub const AGENT_PERMISSION: &str = "agent.permission";
    /// luneo-wm's virtual test outputs (`luneo test-output`, B-11): `{"action":"create","name",
    /// "width","height","scale"?,"app_id"?,"pids"?,"claim_self"?}` → `{"output",…}` once it exists;
    /// it lasts as long as the connection; pids only the caller and its children. `{"action":"shot","name"}`: a PNG of a
    /// test output a script holds → `{"png" (base64),"width","height"}`.
    pub const TEST_OUTPUT: &str = "test_output";
}

/// Error codes in replies.
pub mod code {
    pub const PARSE: &str = "parse";
    pub const UNKNOWN_METHOD: &str = "unknown_method";
    pub const UNKNOWN_ACTION: &str = "unknown_action";
    pub const INVALID_PARAMS: &str = "invalid_params";
    /// An irreversible action was called without `confirm: true`.
    pub const NEEDS_CONFIRMATION: &str = "needs_confirmation";
    pub const NOTHING_TO_UNDO: &str = "nothing_to_undo";
    /// The action ran into an error of the system it drives.
    pub const FAILED: &str = "failed";
    pub const UNAVAILABLE: &str = "unavailable";
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    #[serde(default)]
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Error {
    pub code: String,
    pub message: String,
}

impl Error {
    pub fn new(code: &str, message: impl Into<String>) -> Error {
        Error { code: code.into(), message: message.into() }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Response {
        Response { id, ok: true, result: Some(result), error: None }
    }
    pub fn err(id: u64, e: Error) -> Response {
        Response { id, ok: false, result: None, error: Some(e) }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Event {
    pub event: String,
    pub data: Value,
}

/// How an action may be run and undone.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Changes nothing (queries, showing UI).
    ReadOnly,
    /// Returns its inverse, which goes to the journal.
    Reversible,
    /// Needs `confirm: true`.
    Irreversible,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ActionInfo {
    pub name: String,
    pub class: Class,
    pub summary: String,
    /// JSON schema of the params object.
    pub params: Value,
}

/// Name + params of an action, as stored for inverses and in the journal.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RunResult {
    /// The action that ran (or would run).
    pub action: Call,
    pub dry_run: bool,
    /// Human-readable effect, e.g. "volume 40 → 45".
    pub effect: String,
    /// What `undo` would run; None for read-only and irreversible actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inverse: Option<Call>,
    /// Short observation of the new state (saves the caller a second query).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub state: Value,
}

/// Socket path for the current session (one per Wayland display).
pub fn socket_path() -> Result<PathBuf, String> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let display = display.rsplit('/').next().unwrap_or("wayland-0").to_string();
    Ok(PathBuf::from(dir).join(format!("luneo-{display}.sock")))
}

/// The XDG data dirs, the user's own first.
pub fn data_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) => v.push(PathBuf::from(d)),
        None => {
            if let Some(h) = std::env::var_os("HOME") {
                v.push(PathBuf::from(h).join(".local/share"));
            }
        }
    }
    let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    v.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    v
}

/// luneo-wa's socket (luneod and the Chats window connect to it). A guest has one of its own, for its demo chats.
pub fn wa_socket() -> Result<PathBuf, String> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    if std::env::var_os("LUNEO_GUEST").is_none_or(|v| v.is_empty() || v == "0") {
        return Ok(dir.join("luneo-wa.sock"));
    }
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "guest".into());
    Ok(dir.join(format!("luneo-wa-{}.sock", display.rsplit('/').next().unwrap_or("guest"))))
}

/// luneo-pod's socket (the Podcasts window and luneod connect to it). A guest has one of its own.
pub fn pod_socket() -> Result<PathBuf, String> {
    Ok(wa_socket()?.with_file_name(match guest_display() {
        Some(d) => format!("luneo-pod-{d}.sock"),
        None => "luneo-pod.sock".into(),
    }))
}

/// Where the podcasts live: database, covers, downloads, and `index.json` (what the search shows of them).
pub fn pod_dir() -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let state = state.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    state.join("luneo/podcasts")
}

/// The guest's display name; None outside a guest.
fn guest_display() -> Option<String> {
    std::env::var_os("LUNEO_GUEST").filter(|v| !v.is_empty() && v != "0")?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "guest".into());
    Some(display.rsplit('/').next().unwrap_or("guest").to_string())
}

/// Starts luneo-pod, the podcast service, as a transient user service: it outlives the window and luneod and
/// ends by itself when nothing plays. Does nothing when it runs already.
pub fn pod_start() -> Result<(), String> {
    let bin = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo-pod"))).filter(|p| p.exists());
    let guest = guest_display();
    let mut c = spawn::command("systemd-run");
    c.args(["--user", "--quiet", "--collect", "--description=luneo podcasts"]);
    c.arg(match &guest {
        Some(d) => format!("--unit=luneo-pod-{d}"),
        None => "--unit=luneo-pod".into(),
    });
    // The user manager's environment isn't the guest's.
    for k in ["LUNEO_GUEST", "WAYLAND_DISPLAY", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "PULSE_SINK", "LUNEO_POD_AO", "LUNEO_POD_DIRECTORY", "LANG"] {
        if let Some(v) = std::env::var_os(k) {
            let mut a = std::ffi::OsString::from(format!("--setenv={k}="));
            a.push(v);
            c.arg(a);
        }
    }
    let out = c.arg("--").arg(bin.unwrap_or_else(|| "luneo-pod".into())).stdin(std::process::Stdio::null()).output().map_err(|e| format!("systemd-run: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr);
    if out.status.success() || err.contains("already") { Ok(()) } else { Err(err.trim().to_string()) }
}

/// Where root helpers live: the package's dir first, then the manual install's (scripts/).
pub const HELPER_DIRS: [&str; 2] = ["/usr/lib/luneo", "/usr/local/lib/luneo"];

/// Path of root helper `name`: the first one installed, else where the package puts it.
pub fn helper(name: &str) -> PathBuf {
    HELPER_DIRS.iter().map(|d| PathBuf::from(d).join(name)).find(|p| p.is_file()).unwrap_or_else(|| PathBuf::from(HELPER_DIRS[0]).join(name))
}

/// The polkit action file of `id` (`/usr/share/polkit-1/actions/<id>.policy`), if installed.
pub fn polkit_action(id: &str) -> Option<PathBuf> {
    let p = PathBuf::from(format!("/usr/share/polkit-1/actions/{id}.policy"));
    p.is_file().then_some(p)
}

// ---------------------------------------------------------------------------------------------
// Shortcut argument parsing, shared by the CLI and the palette.

/// JSON when it parses, else a string.
pub fn value(v: &str) -> Value {
    serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.into()))
}

/// `key=value` arguments → JSON object.
pub fn kv(args: &[String]) -> Result<Value, String> {
    let mut m = serde_json::Map::new();
    for a in args {
        let (k, v) = a.split_once('=').ok_or_else(|| format!("expected key=value, got {a:?}"))?;
        m.insert(k.into(), value(v));
    }
    Ok(Value::Object(m))
}

/// Action + params for volume/mic (`target` set) or brightness from `+`, `-`, `+N`, `-N`, `N`
/// and the mute words.
pub fn level(target: Option<&str>, arg: &str) -> Result<(&'static str, Value), String> {
    let mut p = serde_json::Map::new();
    if let Some(t) = target {
        p.insert("target".into(), json!(t));
    }
    let (k, v) = match arg {
        "mute" | "unmute" | "toggle" if target.is_some() => {
            if arg != "toggle" {
                p.insert("mute".into(), json!(arg == "mute"));
            }
            return Ok(("audio.mute", Value::Object(p)));
        }
        "max" => ("value", json!(100)),
        "min" if target.is_none() => ("value", json!(1)),
        "min" => ("value", json!(0)),
        "+" => ("step", json!(1)),
        "-" => ("step", json!(-1)),
        a if a.starts_with('+') || a.starts_with('-') => ("delta", json!(a.parse::<i32>().map_err(|_| format!("not a number: {a}"))?)),
        a => ("value", json!(a.parse::<u8>().map_err(|_| format!("expected +, -, +N, -N or N, got {a}"))?)),
    };
    p.insert(k.into(), v);
    Ok((if target.is_some() { "audio.volume" } else { "display.brightness" }, Value::Object(p)))
}
