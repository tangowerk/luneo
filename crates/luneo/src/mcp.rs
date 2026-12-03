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

const INSTRUCTIONS: &str = "luneo controls the user's Linux desktop (Hyprland): audio, brightness, windows, \
workspaces, apps, the info panel and luneo's settings. Reversible actions can be undone by the user \
(`luneo undo`); irreversible ones wait for the user's confirmation on screen. desktop_state reads the current state; \
screen_capture, screen_zoom and screen_ocr look at the screen; mouse_click, mouse_move, mouse_drag, mouse_scroll, \
key_press, type_text and wait act like a person at the desk (the user allows seeing and controlling once per \
connection and can stop it any time). Mouse coordinates are pixels of the newest screenshot unless stated otherwise. \
Take a screenshot after acting (screenshot: true) to check the result. While the user is using mouse or keyboard \
themselves, input is refused for a few seconds: look again before retrying.";

struct Server {
    conn: Option<Conn>,
    session: Option<u64>,
    agent: Option<String>,
}

impl Server {
    /// Calls luneod; reconnects once if it was restarted.
    fn call(&mut self, m: &str, params: Json) -> Result<Json, String> {
        for attempt in 0..2 {
            if self.conn.is_none() {
                self.conn = Some(Conn::open()?);
            }
            match self.conn.as_mut().expect("set").call(m, params.clone()) {
                Ok(r) if r.ok => return Ok(r.result.unwrap_or(Json::Null)),
                Ok(r) => {
                    return Err(r.error.map_or_else(|| "luneod failed".into(), |e| e.message));
                }
                Err(e) => {
                    self.conn = None;
                    if attempt == 1 {
                        return Err(e);
                    }
                }
            }
        }
        unreachable!()
    }

    /// The reply's result, or Err((code, message)).
    fn handle(&mut self, m: &str, params: &Json) -> Result<Json, (i64, String)> {
        match m {
            "initialize" => {
                self.agent = params["clientInfo"]["name"].as_str().map(str::to_string);
                Ok(json!({
                    "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "luneo", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => {
                let tools = self.call(method::MCP_TOOLS, Json::Null).map_err(|e| (-32603, e))?;
                Ok(json!({ "tools": tools }))
            }
            "tools/call" => {
                let Some(name) = params["name"].as_str() else {
                    return Err((-32602, "tools/call: name missing".into()));
                };
                let p =
                    json!({ "tool": name, "args": params["arguments"], "session": self.session, "agent": self.agent });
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

pub fn serve() -> ExitCode {
    let session = std::env::var("LUNEO_SESSION").ok().and_then(|s| s.parse().ok());
    let mut srv = Server { conn: None, session, agent: None };
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Json>(&line) {
            Err(e) => {
                Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }))
            }
            Ok(v) => {
                let id = v.get("id").cloned();
                let m = v["method"].as_str().unwrap_or("");
                // Notifications (initialized, cancelled …) and stray responses get no reply.
                id.map(|id| match srv.handle(m, &v["params"]) {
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
