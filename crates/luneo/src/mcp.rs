//! `luneo mcp`: MCP server (JSON-RPC 2.0, one message per line on stdin/stdout).
//!
//! A thin proxy: `tools/list` and `tools/call` go to luneod (`mcp.tools`, `mcp.call`), which
//! decides everything (undo journal, confirmations in the palette). `LUNEO_SESSION` is set when
//! luneod's claude-code provider started this server for a palette request.

use std::io::{BufRead, Write};
use std::process::ExitCode;

use luneo_proto::method;
use serde_json::{Value as Json, json};

use crate::Conn;

/// Protocol version answered when the client doesn't name one.
const PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "luneo controls the user's Linux desktop (Hyprland). Tools are grouped: each takes `op` \
plus that op's parameters (listed in the tool description; `group:op` names one op). desktop_state reads windows \
(address, geometry, pid), workspaces, monitors, audio, network, luneo's panel and its AI. Reversible changes can be \
undone by the user (`luneo undo`). Reading is free; anything that changes the desktop needs the user's grant once per \
connection (asked on screen; logout, reboot and shutdown ask each time), and the user can stop it any time. \
screen looks (capture, zoom, ocr, wait, record), mouse and keyboard act like a person at the desk (coordinates are \
pixels of the newest screenshot unless stated otherwise; pass screenshot: true to see the result), ui reads and \
drives app content through accessibility, app:exec starts programs and window:wait returns their windows. \
test_monitor creates a virtual monitor the user doesn't see: app:exec with its workspace starts programs there. \
sequence runs several calls with pauses inside luneo (no model round trip between them: smooth flows and demos). \
While the user is using mouse or keyboard, input on their screens is refused for a few seconds: look again before retrying. Input on your test monitor isn't paused by the user's work.";

/// MCP resources (read-only views a client can attach as context).
struct Resource {
    uri: &'static str,
    name: &'static str,
    description: &'static str,
    /// The (grouped) tool and its JSON arguments that produce it.
    tool: &'static str,
    args: &'static str,
}

const RESOURCES: &[Resource] = &[
    Resource {
        uri: "luneo://desktop",
        name: "Desktop state",
        description: "Windows, workspaces, monitors, audio, network, luneo's UI and its AI (as desktop_state)",
        tool: "desktop_state",
        args: "{}",
    },
    Resource {
        uri: "luneo://notifications",
        name: "Notifications",
        description: "Desktop notifications and the panel's items, newest first",
        tool: "notify",
        args: r#"{"op":"list"}"#,
    },
    Resource {
        uri: "luneo://health",
        name: "System health",
        description: "Load, pressure, memory, temperatures, battery, disks, failed units",
        tool: "debug",
        args: r#"{"op":"health"}"#,
    },
    Resource {
        uri: "luneo://journal",
        name: "luneod journal",
        description: "The last 200 lines of luneod's own log",
        tool: "debug",
        args: r#"{"op":"journal","unit":"luneod","lines":200}"#,
    },
    Resource {
        uri: "luneo://config",
        name: "luneo.toml",
        description: "luneo's settings file (only what differs from the defaults)",
        tool: "",
        args: "{}",
    },
    Resource {
        uri: "luneo://hyprland",
        name: "Generated Hyprland config",
        description: "The Lua config luneo generates for Hyprland from luneo.toml and its defaults",
        tool: "config",
        args: r#"{"op":"preview"}"#,
    },
];

struct Server {
    /// Talks to the guest luneod of scripts/guest.sh instead of the session's.
    guest: bool,
    conn: Option<Conn>,
    /// `LUNEO_SESSION` (set for the panel AI's proxy): a hint; luneod recognises that proxy by its process.
    session: Option<String>,
    agent: Option<String>,
    profile: Option<String>,
}

impl Server {
    /// Calls luneod. A connection luneod closed (a restart) is replaced once, but only while the request
    /// can't have reached it (connect or write failed): once written, an error is the answer, so a
    /// changing call never runs twice. The next call reconnects.
    fn call(&mut self, m: &str, params: Json) -> Result<Json, String> {
        for attempt in 0..2 {
            let conn = match self.conn.take() {
                Some(c) => c,
                None => if self.guest { Conn::open_at(guest_socket()?)? } else { Conn::open()? },
            };
            let conn = self.conn.insert(conn);
            match conn.send(m, params.clone()) {
                Ok(_) => break,
                Err(e) => {
                    self.conn = None;
                    if attempt == 1 {
                        return Err(e);
                    }
                }
            }
        }
        match self.conn.as_mut().expect("sent").response() {
            Ok(r) if r.ok => Ok(r.result.unwrap_or(Json::Null)),
            Ok(r) => Err(r.error.map_or_else(|| "luneod failed".into(), |e| e.message)),
            Err(e) => {
                self.conn = None;
                Err(e)
            }
        }
    }

    /// A resource's text: a read-only tool's reply, or a file luneod names.
    fn read_resource(&mut self, r: &Resource) -> Result<String, String> {
        if r.uri == "luneo://config" {
            let info = self.call(method::INTROSPECT, Json::Null)?;
            let path = info["config"]["path"].as_str().ok_or("no config path")?.to_string();
            return std::fs::read_to_string(&path).or_else(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Ok(format!("# {path} does not exist: all defaults\n")),
                _ => Err(format!("{path}: {e}")),
            });
        }
        let args: Json = serde_json::from_str(r.args).map_err(|e| e.to_string())?;
        let p = json!({ "tool": r.tool, "args": args, "session": self.session, "agent": self.agent, "profile": self.profile });
        let v = self.call(method::MCP_CALL, p)?;
        let text = v["text"].as_str().unwrap_or("").to_string();
        if v["is_error"].as_bool() == Some(true) {
            return Err(text);
        }
        // config:preview answers "N lines" plus JSON with the Lua text: give the Lua itself.
        if let Some((_, rest)) = text.split_once('\n')
            && let Ok(j) = serde_json::from_str::<Json>(rest)
            && let Some(lua) = j["lua"].as_str()
        {
            return Ok(lua.to_string());
        }
        Ok(text)
    }

    /// The reply's result, or Err((code, message)).
    fn handle(&mut self, m: &str, params: &Json) -> Result<Json, (i64, String)> {
        match m {
            "initialize" => {
                self.agent = params["clientInfo"]["name"].as_str().map(str::to_string);
                Ok(json!({
                    "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                    "capabilities": { "tools": {}, "resources": {} },
                    "serverInfo": { "name": if self.guest { "luneo-guest" } else { "luneo" }, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": if self.guest { format!("{GUEST_NOTE}{INSTRUCTIONS}") } else { INSTRUCTIONS.to_string() },
                }))
            }
            "ping" => Ok(json!({})),
            "resources/list" => Ok(json!({ "resources": RESOURCES.iter().map(|r| json!({
                "uri": r.uri, "name": r.name, "description": r.description, "mimeType": "text/plain",
            })).collect::<Vec<_>>() })),
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or("");
                let Some(r) = RESOURCES.iter().find(|r| r.uri == uri) else {
                    return Err((-32002, format!("resource not found: {uri}")));
                };
                let text = self.read_resource(r).map_err(|e| (-32603, e))?;
                Ok(json!({ "contents": [{ "uri": r.uri, "mimeType": "text/plain", "text": text }] }))
            }
            "tools/list" => {
                let tools = self.call(method::MCP_TOOLS, json!({ "profile": self.profile })).map_err(|e| (-32603, e))?;
                Ok(json!({ "tools": tools }))
            }
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Err((-32602, "tools/call: name missing".into()));
                };
                let p =
                    json!({ "tool": name, "args": params["arguments"], "session": self.session, "agent": self.agent,
                        "profile": self.profile });
                Ok(match self.call(method::MCP_CALL, p) {
                    Ok(r) => {
                        let mut content = vec![json!({ "type": "text", "text": r["text"].as_str().unwrap_or("") })];
                        for img in r["images"].as_array().into_iter().flatten() {
                            if let Some(data) = img.as_str() {
                                content.push(json!({ "type": "image", "data": data, "mimeType": "image/jpeg" }));
                            }
                        }
                        json!({ "content": content, "isError": r["is_error"].as_bool().unwrap_or(false) })
                    }
                    Err(e) => {
                        json!({ "content": [{ "type": "text", "text": e }], "isError": true })
                    }
                })
            }
            other => Err((-32601, format!("method not found: {other}"))),
        }
    }
}

/// The guest luneod's socket, looked up on every connect (the guest may be restarted between calls). The
/// guest scripts write the display name into `wd`: scripts/guest.sh (nested Hyprland) first, else
/// scripts/wm-guest.sh (luneo-wm). `LUNEO_GUEST_NAME` picks a named instance (one per worktree).
fn guest_socket() -> Result<std::path::PathBuf, String> {
    let dir = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?);
    let name = std::env::var("LUNEO_GUEST_NAME").unwrap_or_default();
    let sfx = if name.is_empty() { String::new() } else { format!("-{name}") };
    let wd = ["luneo-guest", "luneo-wm-guest"]
        .iter()
        .find_map(|d| std::fs::read_to_string(dir.join(format!("{d}{sfx}/wd"))).ok())
        .ok_or_else(|| {
            let which = if name.is_empty() { String::new() } else { format!(" named '{name}'") };
            format!("no guest desktop{which} is running (start it with scripts/guest.sh start or scripts/wm-guest.sh start)")
        })?;
    let sock = dir.join(format!("luneo-{}.sock", wd.trim()));
    if !sock.exists() {
        return Err("the guest desktop has no luneod (scripts/guest.sh restart)".into());
    }
    Ok(sock)
}

/// Prepended to the instructions of `luneo mcp --guest`.
const GUEST_NOTE: &str = "GUEST DESKTOP: these tools act on an isolated nested desktop (Hyprland via scripts/guest.sh or luneo-wm via scripts/wm-guest.sh) with its own luneod, not on the user's screen. Its keyboard, pointer and focus are its own: input here never reaches the user, and access needs no grant. Actions that would reach the real system (audio, Bluetooth, network, drives, media, music, power and session, lock, brightness, dictation, WhatsApp, default apps, the user's agent sessions) are refused, and so are commands naming pkexec, sudo or a systemctl/loginctl power verb. Recordings get no desktop sound, microphone or webcam. It is not a sandbox: programs started here (app:exec) run as the user, with the user's files and network. ";

/// How long requests the client sent before closing stdin may still run.
const GRACE: std::time::Duration = std::time::Duration::from_secs(2);

pub fn serve(profile: Option<String>, guest: bool) -> ExitCode {
    let session = std::env::var("LUNEO_SESSION").ok().filter(|s| !s.is_empty());
    let mut srv = Server { guest, conn: None, session, agent: None, profile };
    // stdin on its own thread: the end of the client is noticed while a call waits in luneod (a grant or a
    // confirmation question). After a short grace the process exits; that closes the luneod connection, and
    // luneod ends the grant and drops the questions this client left.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                return;
            }
        }
        drop(tx);
        std::thread::sleep(GRACE);
        std::process::exit(0);
    });
    let mut out = std::io::stdout().lock();
    for line in rx {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Json>(&line) {
            Err(e) => {
                Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }))
            }
            Ok(v) => {
                let id = v.get("id").cloned();
                // Notifications (initialized, cancelled …: no id) and the client's responses to us (no method)
                // get no reply.
                v["method"].as_str().zip(id).map(|(m, id)| match srv.handle(m, &v["params"]) {
                    Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                    Err((code, message)) => {
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
                    }
                })
            }
        };
        if let Some(r) = reply
            && (writeln!(out, "{r}").is_err() || out.flush().is_err())
        {
            break;
        }
    }
    ExitCode::SUCCESS
}
