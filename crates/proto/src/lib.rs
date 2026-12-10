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
pub mod doctor;

pub mod method {
    /// `{"name","params"?,"dry_run"?,"confirm"?,"origin"?}` → [`super::RunResult`]; `origin`
    /// names who caused it in the journal (e.g. `companion:tablet`)
    pub const RUN: &str = "action.run";
    /// → list of [`super::ActionInfo`]
    pub const ACTIONS: &str = "action.list";
    /// `{"dry_run"?, "origin"?}` → [`super::RunResult`] of the inverse that was run; with
    /// `origin` only when the newest step is that origin's
    pub const UNDO: &str = "undo";
    /// `{"limit"?}` → recent journal entries, newest last
    pub const JOURNAL: &str = "journal";
    /// → surfaces, state, config path, actions
    pub const INTROSPECT: &str = "introspect";
    /// `{"events"?: [names]}`: from now on events arrive on this connection
    pub const SUBSCRIBE: &str = "subscribe";
    /// → `{"version"}`
    pub const PING: &str = "ping";
    /// Re-reads the config file now (it is also watched).
    pub const RELOAD: &str = "config.reload";
    /// → MCP tool list `[{"name","description","inputSchema"}]` (for `luneo mcp`)
    pub const MCP_TOOLS: &str = "mcp.tools";
    /// `{"tool","args"?,"session"?,"agent"?}` → `{"text","is_error"}`; the reply may wait for
    /// the user's confirmation in the palette.
    pub const MCP_CALL: &str = "mcp.call";
    /// Claude Code's PermissionRequest hook (`luneo claude-permission`, M14c): `{"session_id",
    /// "tool_name","tool_input","cwd"}` → `{"behavior": "allow"|"deny"|null, "message"?}`; the
    /// reply waits until the user answers in the panel (null: answered elsewhere or gone).
    pub const AGENT_PERMISSION: &str = "agent.permission";
    /// → curated desktop state, schema [`super::STATE_SCHEMA`] (B-115); events `state.<area>`
    /// carry one area after a change.
    pub const STATE: &str = "state";
    /// `{"art_id"}` → `{"art_id","mime","width","height","data"}`: a media cover (≤ 512 px,
    /// JPEG as base64) from `state.media.art_id`.
    pub const MEDIA_ART: &str = "media.art";
    /// `{"device","name","addr"?}`: this connection carries a paired companion device
    /// (`luneo-bridge`); its actions are journaled as `companion:<device>`, and it shows in
    /// introspect until the connection ends.
    pub const COMPANION_ATTACH: &str = "companion.attach";
}

/// Schema of [`method::STATE`] and its events.
pub const STATE_SCHEMA: &str = "state/1";
/// Protocol between a companion app and `luneo-bridge` (`companion.hello`).
pub const COMPANION_PROTOCOL: &str = "companion/1";
/// Journal origin of a companion device's actions.
pub fn companion_origin(device: &str) -> String {
    format!("companion:{device}")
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
    /// Not allowed for this client (set by `luneo-bridge` for actions outside a device's scopes).
    pub const FORBIDDEN: &str = "forbidden";
    /// No valid `companion.hello` yet, unknown token or wrong pairing code (`luneo-bridge`).
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// Pairing code expired, used, or locked after too many wrong tries (`luneo-bridge`).
    pub const EXPIRED: &str = "expired";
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
