//! Clipboard for agents (M9b): `clipboard_set` under the agent grant, `clipboard_read` with
//! its own per-connection permission (asked in the palette on first use). Only the current
//! text is handed out, never password-manager entries, never the history.

use serde_json::{Value as Json, json};

use super::agent::Reply;
use crate::app::App;

pub const SET: &str = "clipboard_set";
pub const READ: &str = "clipboard_read";

/// Longest text an agent may put on the clipboard.
const MAX_SET: usize = 100_000;

pub fn is_tool(name: &str) -> bool {
    matches!(name, SET | READ)
}

pub fn tools() -> Vec<Json> {
    vec![
        json!({
            "name": SET,
            "description": "Put text on the clipboard (as if copied), e.g. to test pasting into an app with key_press ctrl+v.",
            "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] }
        }),
        json!({
            "name": READ,
            "description": "Read the text on the clipboard, e.g. after copying in an app. The user allows it once per connection (asked on the first call); password-manager entries are never given out.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

pub fn call(app: &mut App, tool: &str, args: Json, reply: Reply) {
    match tool {
        SET => {
            let Some(text) = args["text"].as_str() else { return reply(app, Err("text missing".into())) };
            if text.len() > MAX_SET {
                return reply(app, Err(format!("text too long (≤ {MAX_SET} bytes)")));
            }
            let n = text.chars().count();
            let r = crate::clipboard::copy_text(app, text).map(|_| (format!("{n} characters on the clipboard"), Vec::new()));
            reply(app, r)
        }
        READ => crate::clipboard::read_for_agent(
            app,
            Box::new(move |app: &mut App, r: Result<String, String>| {
                reply(app, r.map(|t| (format!("clipboard text ({} characters):\n{t}", t.chars().count()), Vec::new())))
            }),
        ),
        _ => reply(app, Err(format!("unknown tool {tool}"))),
    }
}
