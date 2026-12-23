//! luneo's own AI (`apps/ai`) and what external agents get over MCP, luneod's part of it: the desktop as a text, the tools and
//! their checks, the user's confirmations and the undo. Talking to the providers, the conversations and a request's rounds are
//! the app's service, luneo-mind ([`mind`]: its pipe); the window is luneo-ai ([`window`]).
//!
//! Reversible calls run at once inside one journal group (one undo reverts the whole request); logging out, rebooting,
//! commands and messages wait until the user confirms them ([`crate::approve`]). The CLI (`luneo ask`) runs headless
//! requests: nobody is there to confirm, so such calls are declined.

mod look;
pub mod mcp;
mod mind;
pub mod remember;
pub mod scope;
pub mod seq;
pub mod surface;
pub mod window;

use luneo_proto::Class;
use serde::Serialize;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::{actions, palette};
pub use look::{View, desktop_state, desktop_state_view, notifications, snapshot, snapshot_detail};
pub use mind::*;

/// A tool as the service gives it to a model.
#[derive(Clone, Debug, Serialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Json,
}

/// Registry actions the model may call.
const AI_ACTIONS: &[&str] = &[
    "audio.volume",
    "desktop.agents",
    "audio.mute",
    "display.brightness",
    "config.set",
    "config.unset",
    "window.focus",
    "window.set",
    "window.close",
    "app.list",
    "app.show",
    "app.dual",
    "app.monitor",
    "display.kbd_backlight",
    "app.launch",
    "item.clear",
];

const READ_STATE: &str = "desktop_state";
const READ_APPS: &str = "find_apps";
pub(crate) const READ_NOTES: &str = "notifications";
const CANNOT: &str = "cannot_do";

/// Image tools of the own tool loop when the provider sees images (B-041): the same screen tools
/// external agents get over MCP; their JPEGs go back to the model inside the tool result.
const IMAGE_TOOLS: &[&str] = &["screen_capture", "screen_zoom"];

/// The image tools as the service offers them to a model that sees images.
fn image_tools() -> Vec<Tool> {
    let all = crate::capture::agent::tools();
    let ours = all.iter().filter(|t| t["name"].as_str().is_some_and(|n| IMAGE_TOOLS.contains(&n)));
    ours.map(|t| Tool { name: t["name"].as_str().unwrap_or("").into(), description: t["description"].as_str().unwrap_or("").into(), schema: portable(&t["inputSchema"]) }).collect()
}

pub(crate) fn tool_name(action: &str) -> String {
    action.replace('.', "_")
}

/// Inlines `$ref`s to `$defs`, drops `format` and `true` schemas (portable across providers).
/// A recursive type stops after a few levels as an open object (a recursive schema once
/// overflowed the stack at start).
fn portable(schema: &Json) -> Json {
    fn walk(v: &Json, defs: &Json, depth: u32) -> Json {
        if depth > 24 {
            return json!({ "type": "object" });
        }
        match v {
            Json::Bool(true) => json!({}),
            Json::Object(m) => {
                if let Some(r) = m.get("$ref").and_then(Json::as_str)
                    && let Some(name) = r.strip_prefix("#/$defs/")
                {
                    let mut inner = walk(&defs[name], defs, depth + 4);
                    if let (Some(d), Some(o)) = (m.get("description"), inner.as_object_mut()) {
                        o.insert("description".into(), d.clone());
                    }
                    return inner;
                }
                let mut out = serde_json::Map::new();
                for (k, x) in m {
                    if k == "$defs" || k == "format" || k == "$schema" {
                        continue;
                    }
                    out.insert(k.clone(), walk(x, defs, depth + 1));
                }
                Json::Object(out)
            }
            Json::Array(a) => Json::Array(a.iter().map(|x| walk(x, defs, depth + 1)).collect()),
            other => other.clone(),
        }
    }
    let defs = schema.get("$defs").cloned().unwrap_or(Json::Null);
    let mut s = walk(schema, &defs, 0);
    if s.get("type").is_none() {
        s["type"] = json!("object");
    }
    if s.get("properties").is_none() {
        s["properties"] = json!({});
    }
    s
}

pub(crate) const NOTES_DOC: &str = "Read the desktop notifications and the info panel's items (app, title, text, urgency, age, actions; items that need attention such as low battery), newest first.";

pub fn tools() -> Vec<Tool> {
    let mut v: Vec<Tool> = actions::list()
        .into_iter()
        .filter(|a| AI_ACTIONS.contains(&a.name.as_str()))
        .map(|a| {
            let mut description = a.summary.clone();
            if a.name == "app.launch" {
                description.push_str(". id may also be the app's name (\"Firefox\").");
            }
            if mcp::POWER.contains(&a.name.as_str()) || a.name == "app.run" || (a.class == Class::Irreversible && a.name != "window.close") {
                description.push_str(". The user confirms it before it runs.");
            } else if a.class == Class::Irreversible {
                description.push_str(". Can't be undone.");
            }
            Tool { name: tool_name(&a.name), description, schema: portable(&a.params) }
        })
        .collect();
    v.push(Tool {
        name: READ_STATE.into(),
        description: "Read the current desktop state again (windows with addresses, workspaces, audio, brightness, battery, network, settings).".into(),
        schema: json!({ "type": "object", "properties": {} }),
    });
    v.push(Tool {
        name: READ_NOTES.into(),
        description: NOTES_DOC.into(),
        schema: json!({ "type": "object", "properties": {} }),
    });
    v.push(Tool {
        name: CANNOT.into(),
        description: "Call this instead of any other tool when no tool does exactly what the user asked (arranging several windows into layouts, files, the web, other programs' internals …). reason: one short sentence in the user's language.".into(),
        schema: json!({ "type": "object", "properties": { "reason": { "type": "string" } }, "required": ["reason"] }),
    });
    v.push(Tool {
        name: READ_APPS.into(),
        description: "Search the installed applications by name, purpose or keyword; returns names, desktop ids and their extra actions.".into(),
        schema: json!({ "type": "object", "properties": { "query": { "type": "string" } }, "required": ["query"] }),
    });
    v
}

fn settings_doc() -> String {
    let mut out = String::new();
    if let Json::Object(top) = json!(crate::config::Config::default()) {
        for (sec, v) in top {
            let Json::Object(m) = v else { continue };
            for (k, v) in m {
                if matches!(v, Json::Bool(_) | Json::Number(_) | Json::String(_)) {
                    let note = match (sec.as_str(), k.as_str()) {
                        ("theme", "name") => " (ember, lunar, glass or wopr)",
                        ("ai", "mode") => " (auto or plan)",
                        _ => "",
                    };
                    out.push_str(&format!("- {sec}.{k} (default {v}){note}\n"));
                }
            }
        }
    }
    out
}

/// The window manager as the prompts name it.
pub(crate) const WM_NAME: &str = "luneo-wm, luneo's own compositor";

fn find_apps(app: &mut App, query: &str) -> String {
    app.ui.pal_apps_refresh();
    let q = query.to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    let mut hits: Vec<String> = palette::app_list(app)
        .into_iter()
        .filter(|a| {
            let hay = format!("{} {} {} {} {}", a.name, a.generic, a.comment, a.keywords, a.id).to_lowercase();
            words.iter().all(|w| hay.contains(w))
        })
        .take(15)
        .map(|a| {
            let acts: Vec<String> = a.actions.iter().map(|(id, n)| format!("{id} ({n})")).collect();
            let acts = if acts.is_empty() { String::new() } else { format!("; actions: {}", acts.join(", ")) };
            format!(
                "- {} — id {}{}{acts}",
                a.name,
                a.id,
                if a.generic.is_empty() { String::new() } else { format!(" — {}", a.generic) }
            )
        })
        .collect();
    if hits.is_empty() {
        hits.push(format!("no installed application matches {query:?}"));
    }
    hits.join("\n")
}

/// `app.launch` with a name instead of a desktop id: the best matching app.
fn resolve_app(app: &mut App, args: &mut Json) {
    let Some(id) = args["id"].as_str().map(str::to_string) else { return };
    app.ui.pal_apps_refresh();
    if app.ui.pal_app(&id).is_some() {
        return;
    }
    let want = id.trim_end_matches(".desktop").to_lowercase();
    let list = palette::app_list(app);
    let best = list
        .iter()
        .find(|a| a.name.to_lowercase() == want || a.id.trim_end_matches(".desktop").to_lowercase() == want)
        .or_else(|| list.iter().find(|a| a.id.to_lowercase().contains(&want) || a.name.to_lowercase().contains(&want)));
    if let Some(a) = best {
        args["id"] = json!(a.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luneo_wm_settings_are_listed() {
        let d = settings_doc();
        assert!(d.contains("- look.gap (default 0)\n"), "{d}");
        assert!(d.contains("- input.kb_layout (default \"\")\n"), "{d}");
        assert!(!d.contains("luneo-wm session only"), "{d}");
    }

    #[test]
    fn recursive_schemas_stop() {
        let s = json!({ "$ref": "#/$defs/T", "$defs": { "T": { "type": "object", "properties": { "next": { "$ref": "#/$defs/T" } } } } });
        let p = portable(&s);
        assert_eq!(p["properties"]["next"]["type"], "object");
    }

    #[test]
    fn tool_schemas_are_portable() {
        let ts = tools();
        assert!(ts.iter().any(|t| t.name == "audio_volume"));
        for t in &ts {
            let s = t.schema.to_string();
            assert!(!s.contains("$ref") && !s.contains("$defs") && !s.contains("\"format\""), "{}: {s}", t.name);
            assert_eq!(t.schema["type"], "object", "{}", t.name);
        }
        let vol = ts.iter().find(|t| t.name == "audio_volume").unwrap();
        assert!(vol.schema["properties"]["target"].is_object());
        let set = ts.iter().find(|t| t.name == "config_set").unwrap();
        assert!(set.schema["properties"]["value"].is_object());
    }

}
