//! The MCP tool surface (M13a): a few grouped tools with an `op` field instead of one tool per
//! action.
//!
//! Internally every op still is one of the old per-action tools (`audio_volume`, `screen_capture`
//! …); [`resolve`] maps a grouped call back to it, so grants, undo and confirmations stay where
//! they were. The grouped schema is generated from the ops' own schemas: shared parameters are
//! merged, the op list with each op's parameters goes into the description.
//!
//! Profiles: `full` (default, external agents) and `core` (the panel's own AI: clicks, keys and
//! accessibility since B-040, but no held input, test or panel-driving tools).

use std::collections::BTreeMap;

use serde_json::{Value as Json, json};

/// One grouped tool: its name, a short intro and its ops (op name, internal tool name).
pub struct Group {
    pub name: &'static str,
    pub intro: &'static str,
    pub ops: &'static [(&'static str, &'static str)],
}

/// Internal tools deliberately not offered, with the reason (a test checks that every other one is in
/// a group: a new action must be placed or listed here).
#[cfg(test)]
pub const NOT_OFFERED: &[(&str, &str)] = &[
    ("window_kill", "force quit is the person's: agents ask apps to close"),
    ("notify_list", "the same as notify:list (internal `notifications`, which hides texts without the grant)"),
    ("monitor_mirror_toggle", "the key bind's toggle; display:mirror says what to mirror"),
    ("access_forget", "the user's row in Setup: what an agent was remembered with"),
    ("session_new", "the user starts agent sessions; agents don't start other agents"),
    ("session_jump", "the user's way into a session; window:focus does the same for agents"),
    ("session_view", "the view opens over the terminal by itself, else the user opens it"),
    ("session_mirror", "the user watches a session's test monitor; agents use screen tools"),
    ("browser_open", "the http/https link handler's (`luneo url`); agents open pages with app:open"),
    ("monitor_beam", "the flicker filter of a TV set is a matter of the user's eyes (Setup > Monitors)"),
    ("panel_ask", "the user's Super+I; panel:show opens the same panel, panel:ask asks about the screen"),
];

/// Internal tools besides the actions that only read.
const READ_ONLY: &[&str] = &[
    "desktop_state", "notifications", "find_apps", "ai_wait", "window_wait", "screen_capture", "screen_zoom",
    "screen_ocr", "screen_wait", "screen_contact_sheet", "window_tree", "window_find", "clipboard_read",
    "debug_process", "debug_journal", "debug_coredumps", "debug_health", "debug_output", "wait", "event_wait",
];

/// Whether an internal tool only reads (MCP `readOnlyHint`: a group is read-only when all its ops are; the
/// access `read`): an action by its class.
pub fn reads(tool: &str) -> bool {
    let of = |name: &str, class| class == luneo_proto::Class::ReadOnly && super::tool_name(name) == tool;
    READ_ONLY.contains(&tool)
        || crate::actions::all().any(|d| of(d.name, d.class))
        || crate::optional::defs().iter().any(|(d, _, _)| of(d.name, d.class))
}

/// Internal tools that may destroy something besides the actions without undo (MCP `destructiveHint`).
const DESTRUCTIVE: &[&str] = &["exec", "app_run"];

/// Groups that reach beyond this computer (MCP `openWorldHint`): programs, web search, networks.
const OPEN_WORLD: &[&str] = &["app", "media", "network", "bluetooth", "printer"];

/// MCP tool annotations of a tool made of these internal tools (`group`: its name).
fn annotations(group: &str, ops: &[&str]) -> Json {
    let actions = crate::actions::list();
    let destructive = |t: &&str| {
        DESTRUCTIVE.contains(t)
            || actions.iter().any(|a| {
                super::tool_name(&a.name) == *t
                    && (a.class == luneo_proto::Class::Irreversible || super::mcp::POWER.contains(&a.name.as_str()))
            })
    };
    let read_only = ops.iter().all(|t| reads(t));
    let mut a = json!({ "readOnlyHint": read_only, "openWorldHint": OPEN_WORLD.contains(&group) });
    if !read_only {
        a["destructiveHint"] = json!(ops.iter().any(destructive));
    }
    a
}

/// Tools that keep their own name (no op).
pub const SINGLE: &[&str] = &["desktop_state", "test_monitor", "sequence"];

pub const GROUPS: &[Group] = &[
    Group {
        name: "audio",
        intro: "Sound: volume and mute of outputs, inputs and apps, default devices, moving an app's sound.",
        ops: &[
            ("volume", "audio_volume"),
            ("mute", "audio_mute"),
            ("output", "audio_output"),
            ("input", "audio_input"),
            ("move", "audio_move"),
        ],
    },
    Group {
        name: "display",
        intro: "Screens: brightness, keyboard backlight, night light, scale, mirroring and monitor settings.",
        ops: &[
            ("brightness", "monitor_brightness"),
            ("kbd_backlight", "keyboard_backlight"),
            ("nightlight", "monitor_nightlight"),
            ("scale", "monitor_scale"),
            ("mirror", "monitor_mirror"),
            ("monitor", "monitor_set"),
            ("network_test", "monitor_network_test"),
        ],
    },
    Group {
        name: "window",
        intro: "Windows (by address from desktop_state; default the active one): focus, float or fullscreen, close, wait for one, a terminal's project folder. Dialogs float over their app.",
        ops: &[
            ("focus", "window_focus"),
            ("set", "window_set"),
            ("close", "window_close"),
            ("close_all", "window_close_all"),
            ("wait", "window_wait"),
            ("folder", "app_folder"),
            ("pip", "app_pip"),
        ],
    },
    Group {
        name: "app",
        intro: "Apps: each main window is an app with a fixed place in one list (Super+1–9); a monitor shows one app or two side by side (dual view). Also notes on apps, programs and files.",
        ops: &[
            ("list", "app_list"),
            ("show", "app_show"),
            ("dual", "app_dual"),
            ("ratio", "app_ratio"),
            ("swap", "app_swap"),
            ("place", "app_place"),
            ("monitor", "app_monitor"),
            ("notes", "app_notes"),
            ("note", "app_note"),
            ("unnote", "app_unnote"),
            ("checklist", "app_checklist"),
            ("find", "find_apps"),
            ("launch", "app_launch"),
            ("run", "app_run"),
            ("exec", "exec"),
            ("open", "file_open"),
        ],
    },
    Group {
        name: "desktop",
        intro: "Desktop behaviour: zoom, universal copy/paste keys, key binds, undo, the coding-agent sessions (list) and what agents did, dictation.",
        ops: &[
            ("zoom", "system_zoom"),
            ("key", "clipboard_key"),
            ("keys", "keyboard_binds"),
            ("undo", "system_undo"),
            ("agents", "session_list"),
            ("latency", "system_latency"),
            ("dictate", "dictation_start"),
            ("dictate_stop", "dictation_stop"),
            ("dictate_cancel", "dictation_cancel"),
            ("dictate_last", "dictation_last"),
            ("dictate_undo", "dictation_undo"),
        ],
    },
    Group {
        name: "system",
        intro: "Session and power: lock, screensaver, suspend, hibernate, log out, reboot, shut down, restart luneo-wm, stay awake, eject drives.",
        ops: &[
            ("lock", "system_lock"),
            ("screensaver", "system_screensaver"),
            ("suspend", "system_suspend"),
            ("hibernate", "system_hibernate"),
            ("logout", "system_logout"),
            ("reboot", "system_reboot"),
            ("shutdown", "system_shutdown"),
            ("restart_wm", "system_restart_wm"),
            ("stay_awake", "system_stay_awake"),
            ("eject", "drive_eject"),
        ],
    },
    Group {
        name: "printer",
        intro: "Printers through CUPS: list, options, default printer, add or remove, test page, cancel a job.",
        ops: &[
            ("list", "printers_list"),
            ("options", "printers_options"),
            ("set", "printers_set"),
            ("test_page", "printers_test_page"),
            ("cancel", "printers_cancel"),
        ],
    },
    Group {
        name: "notify",
        intro: "Notifications and the panel's items.",
        ops: &[
            ("list", "notifications"),
            ("send", "notify_send"),
            ("dismiss", "notify_dismiss"),
            ("invoke", "notify_invoke"),
            ("reply", "notify_reply"),
            ("dnd", "notify_dnd"),
            ("mute", "notify_mute"),
            ("summarize", "notify_summarize"),
        ],
    },
    Group {
        name: "media",
        intro: "Media players (MPRIS) and luneo's music player (YouTube search, mpv).",
        ops: &[
            ("control", "media_control"),
            ("seek", "media_seek"),
            ("volume", "media_volume"),
            ("search", "music_search"),
            ("play", "music_play"),
            ("stop", "music_stop"),
            ("jump", "music_jump"),
            ("remove", "music_remove"),
        ],
    },
    Group {
        name: "network",
        intro: "NetworkManager: Wi-Fi, connections; Tailscale.",
        ops: &[
            ("wifi", "network_wifi"),
            ("scan", "network_scan"),
            ("connect", "network_connect"),
            ("disconnect", "network_disconnect"),
            ("forget", "network_forget"),
            ("autoconnect", "network_autoconnect"),
            ("reset_adapter", "network_reset_adapter"),
            ("tailscale", "network_tailscale"),
        ],
    },
    Group {
        name: "bluetooth",
        intro: "Bluetooth devices (by address from desktop_state).",
        ops: &[
            ("power", "bluetooth_power"),
            ("discover", "bluetooth_discover"),
            ("connect", "bluetooth_connect"),
            ("disconnect", "bluetooth_disconnect"),
            ("pair", "bluetooth_pair"),
            ("trust", "bluetooth_trust"),
            ("forget", "bluetooth_forget"),
        ],
    },
    Group {
        name: "config",
        intro: "luneo's settings (luneo.toml, live, undoable), keyboard layouts, default apps.",
        ops: &[
            ("set", "config_set"),
            ("unset", "config_unset"),
            ("autostart", "autostart_set"),
            ("wm_rules", "window_rules"),
            ("bind", "keyboard_bind"),
            ("claude_limits", "agent_limits"),
            ("keyboard_layout", "keyboard_layout"),
            ("default_app", "app_default"),
        ],
    },
    Group {
        name: "panel",
        intro: "luneo's own UI: the panel and its AI, OSD, panel items.",
        ops: &[
            ("show", "panel_show"),
            ("rows", "panel_rows"),
            ("hide", "panel_hide"),
            ("toggle", "panel_toggle"),
            ("snapshot", "panel_snapshot"),
            ("ask", "capture_ask"),
            ("ai_wait", "ai_wait"),
            ("osd", "osd_show"),
            ("osd_hide", "osd_hide"),
            ("item_add", "notify_add"),
            ("item_remove", "notify_remove"),
            ("item_clear", "notify_clear"),
        ],
    },
    Group {
        name: "screen",
        intro: "Look at the screen (only reads): screenshots, zoom, OCR, waiting for changes, watching over time.",
        ops: &[
            ("capture", "screen_capture"),
            ("zoom", "screen_zoom"),
            ("ocr", "screen_ocr"),
            ("wait", "screen_wait"),
            ("contact_sheet", "screen_contact_sheet"),
        ],
    },
    Group {
        name: "screen_file",
        intro: "Screen pictures and videos as files: save a screenshot as PNG, compare with a reference, annotate, record.",
        ops: &[
            ("save", "screen_save"),
            ("compare", "screen_compare"),
            ("record", "screen_record"),
            ("annotate", "image_annotate"),
        ],
    },
    Group {
        name: "mouse",
        intro: "The real mouse pointer, like a person at the desk.",
        ops: &[
            ("click", "mouse_click"),
            ("move", "mouse_move"),
            ("drag", "mouse_drag"),
            ("scroll", "mouse_scroll"),
            ("down", "mouse_down"),
            ("up", "mouse_up"),
        ],
    },
    Group {
        name: "keyboard",
        intro: "The keyboard, like a person at the desk; wait pauses between steps.",
        ops: &[("press", "key_press"), ("type", "type_text"), ("down", "key_down"), ("up", "key_up"), ("wait", "wait")],
    },
    Group {
        name: "ui",
        intro: "App content through accessibility (AT-SPI), only reading: element trees and search.",
        ops: &[("tree", "window_tree"), ("find", "window_find")],
    },
    Group {
        name: "ui_edit",
        intro: "Act on app content through accessibility (AT-SPI): press, focus, fill in, select elements by ref.",
        ops: &[("act", "window_act")],
    },
    Group {
        name: "event",
        intro: "Wait for desktop events instead of polling: a notification, a window, a process ending, a state condition.",
        ops: &[("wait", "event_wait")],
    },
    Group {
        name: "view",
        intro: "Ask the user something in a small luneo window (free, coding agents only): better than text when they should choose by sight, tick from many, or answer several things at once.",
        ops: &[("ask", "view_ask"), ("answer", "view_answer"), ("withdraw", "view_withdraw")],
    },
    Group {
        name: "access",
        intro: "Your access to this desktop: ask the user for a different one (read only, your test monitor, one app or window, the whole desktop).",
        ops: &[("request", "access_request")],
    },
    Group {
        name: "debug",
        intro: "Diagnosis for developers: process figures, the journal, core dumps, system health, output of programs started with app:exec. Only reads.",
        ops: &[
            ("process", "debug_process"),
            ("journal", "debug_journal"),
            ("coredumps", "debug_coredumps"),
            ("health", "debug_health"),
            ("output", "debug_output"),
        ],
    },
    Group {
        name: "clipboard",
        intro: "The clipboard.",
        ops: &[("set", "clipboard_set"), ("read", "clipboard_read"), ("clear", "clipboard_clear")],
    },
];

/// Which tools a client sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// Everything (external agents).
    Full,
    /// The panel's own AI: reading, desktop actions, clicks and keys; no test/panel tools.
    Core,
}

impl Profile {
    pub fn parse(s: Option<&str>) -> Result<Profile, String> {
        match s.unwrap_or("full") {
            "" | "full" | "default" => Ok(Profile::Full),
            "core" => Ok(Profile::Core),
            other => Err(format!("unknown profile {other:?} (full or core)")),
        }
    }

    /// Is `op` of `group` offered?
    pub fn has(self, group: &str, op: &str) -> bool {
        match self {
            Profile::Full => true,
            Profile::Core => match group {
                "audio" | "notify" | "network" | "bluetooth" | "system" => true,
                // The queue and the player's own volume stay with external agents (tool list size).
                "media" => !matches!(op, "jump" | "remove" | "volume"),
                "display" => op != "network_test",
                // Dictation needs the user's voice: the user starts it, not the panel's AI.
                "desktop" => !op.starts_with("dictate"),
                "window" => op != "wait",
                // The stage's everyday moves; notes, places and the divider stay with external agents.
                "app" => matches!(op, "list" | "show" | "dual" | "monitor" | "find" | "launch" | "run" | "open"),
                "config" => matches!(op, "set" | "unset"),
                "screen" => op != "contact_sheet",
                // B-040: the panel's AI may click and type too (it steps the panel aside); holding
                // buttons or keys stays with external agents.
                "mouse" => matches!(op, "click" | "move" | "drag" | "scroll"),
                "keyboard" => matches!(op, "press" | "type" | "wait"),
                "ui" | "ui_edit" | "access" => true,
                "debug" => matches!(op, "process" | "health" | "coredumps"),
                _ => false,
            },
        }
    }

    fn has_single(self, name: &str) -> bool {
        self == Profile::Full || name == "desktop_state"
    }
}

/// `group:op` for an internal tool name (references in descriptions and replies).
pub fn public_name(internal: &str) -> Option<String> {
    GROUPS.iter().find_map(|g| g.ops.iter().find(|(_, t)| *t == internal).map(|(op, _)| format!("{}:{op}", g.name)))
}

/// Rewrites the old per-action tool names in a text to `group:op`.
pub fn rename_refs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        // Only names with an underscore: single words (exec, wait, lock) are plain English too.
        match word.contains('_').then(|| public_name(word)).flatten() {
            Some(p) => out.push_str(&p),
            None => out.push_str(word),
        }
        word.clear();
    };
    let mut prev = ' ';
    for c in text.chars() {
        if c.is_ascii_lowercase() || c == '_' || (c.is_ascii_digit() && !word.is_empty()) {
            // A dotted path (osd.volume_step) is not a tool name.
            if word.is_empty() && prev == '.' {
                out.push(c);
                prev = c;
                continue;
            }
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
        prev = c;
    }
    flush(&mut word, &mut out);
    out
}

/// Parameter names of a schema, required ones marked with `*`.
fn param_names(schema: &Json) -> Vec<String> {
    let req: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
    schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, _)| if req.contains(&k.as_str()) { format!("{k}*") } else { k.clone() })
        .collect()
}

/// A smaller, equivalent schema: nullable types become plain (an optional parameter may just be
/// left out), `oneOf` string constants become an `enum`, rustdoc line breaks become spaces, `default:
/// null` and `additionalProperties: false` go (luneod checks the parameters itself), and a choice
/// between objects of one key each becomes one object whose keys are the choices.
pub fn lean(v: &Json) -> Json {
    match v {
        Json::Object(m) => {
            let mut out = serde_json::Map::new();
            for (k, x) in m {
                if (k == "default" && x.is_null()) || (k == "additionalProperties" && *x == json!(false)) {
                    continue;
                }
                let x = match (k.as_str(), x) {
                    ("type", Json::Array(ts)) => {
                        let ts: Vec<&Json> = ts.iter().filter(|t| *t != "null").collect();
                        if ts.len() == 1 { ts[0].clone() } else { Json::Array(ts.into_iter().cloned().collect()) }
                    }
                    ("description", Json::String(d)) => json!(d.split_whitespace().collect::<Vec<_>>().join(" ")),
                    _ => lean(x),
                };
                out.insert(k.clone(), x);
            }
            // [{type:null}] left over from Option<…> refs
            for key in ["anyOf", "oneOf"] {
                let Some(Json::Array(vs)) = out.get(key) else { continue };
                let vs: Vec<Json> = vs.iter().filter(|x| **x != json!({ "type": "null" })).cloned().collect();
                let consts: Option<Vec<Json>> = vs
                    .iter()
                    .map(|x| x.get("const").cloned().or_else(|| x["enum"].as_array().filter(|e| e.len() == 1).map(|e| e[0].clone())))
                    .collect();
                let notes: Vec<String> = vs
                    .iter()
                    .filter_map(|x| {
                        let c = x.get("const").or_else(|| x["enum"].get(0))?;
                        Some(format!("{}: {}", c.as_str()?, x["description"].as_str()?.trim_end_matches('.')))
                    })
                    .collect();
                out.remove(key);
                // {a: …} | {b: …} | …: one object, "exactly one of" its keys.
                let single: Option<Vec<(&String, &Json, Option<&str>)>> = vs
                    .iter()
                    .map(|x| {
                        let p = x["properties"].as_object().filter(|p| p.len() == 1 && x["type"] == "object")?;
                        let (k, s) = p.iter().next()?;
                        Some((k, s, x["description"].as_str()))
                    })
                    .collect();
                if let Some(single) = single.filter(|s| s.len() > 1) {
                    let mut props = serde_json::Map::new();
                    let mut notes = Vec::new();
                    for (k, s, d) in single {
                        props.insert(k.clone(), s.clone());
                        notes.push(match d {
                            Some(d) => format!("{k}: {}", d.trim_end_matches('.')),
                            None => k.clone(),
                        });
                    }
                    out.insert("type".into(), json!("object"));
                    out.insert("properties".into(), Json::Object(props));
                    let d = format!("exactly one key: {}", notes.join("; "));
                    let d = match out.get("description").and_then(Json::as_str) {
                        Some(o) => format!("{o} ({d})"),
                        None => d,
                    };
                    out.insert("description".into(), json!(d));
                    continue;
                }
                match consts {
                    Some(cs) if !cs.is_empty() => {
                        out.insert("type".into(), json!("string"));
                        out.insert("enum".into(), Json::Array(cs));
                        if !notes.is_empty() && out.get("description").is_none() {
                            out.insert("description".into(), json!(notes.join("; ")));
                        }
                    }
                    _ if vs.len() == 1 => {
                        if let Json::Object(inner) = &vs[0] {
                            for (k, x) in inner {
                                out.entry(k.clone()).or_insert_with(|| x.clone());
                            }
                        }
                    }
                    _ => {
                        out.insert(key.into(), Json::Array(vs));
                    }
                }
            }
            Json::Object(out)
        }
        Json::Array(a) => Json::Array(a.iter().map(lean).collect()),
        other => other.clone(),
    }
}

/// Description sentences that every reversible op would repeat.
fn trim_op_text(d: &str) -> String {
    d.replace("The user can undo it.", "").replace(" The user can undo it", "")
}

fn strip_description(v: &Json) -> Json {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("description");
    }
    v
}

/// Sentences (ending in ". ") of at least 40 characters that occur in two or more texts.
fn shared_sentences(texts: &[String]) -> Vec<String> {
    let mut seen: Vec<(String, usize)> = Vec::new();
    for t in texts {
        let mut mine: Vec<&str> = Vec::new();
        for s in t.split_inclusive(". ") {
            let s = s.trim();
            if s.len() >= 40 && s.ends_with('.') && !mine.contains(&s) {
                mine.push(s);
            }
        }
        // A text's last sentence ends without the space.
        for s in mine {
            match seen.iter_mut().find(|(x, _)| x == s) {
                Some((_, n)) => *n += 1,
                None => seen.push((s.to_string(), 1)),
            }
        }
    }
    seen.into_iter().filter(|(_, n)| *n >= 2).map(|(s, _)| s).collect()
}

/// One grouped tool from its ops' tools (`internal`: name → tool JSON).
fn grouped(g: &Group, ops: &[(&str, &Json)]) -> Json {
    // Sentences several ops repeat (the mouse ops' coordinate rules …) go once into the intro.
    let texts: Vec<String> =
        ops.iter().map(|(_, t)| trim_op_text(&rename_refs(t["description"].as_str().unwrap_or("")))).collect();
    let shared = shared_sentences(&texts);
    let mut desc = g.intro.to_string();
    for s in &shared {
        desc.push(' ');
        desc.push_str(s);
    }
    // Parameters every op takes (the mouse ops' coordinates …) are named once.
    let names: Vec<Vec<String>> = ops.iter().map(|(_, t)| param_names(&t["inputSchema"])).collect();
    let common: Vec<String> = match names.split_first() {
        Some((first, rest)) if !rest.is_empty() => {
            first.iter().filter(|n| rest.iter().all(|r| r.contains(n))).cloned().collect()
        }
        _ => Vec::new(),
    };
    let common = if common.len() >= 3 { common } else { Vec::new() };
    if !common.is_empty() {
        desc.push_str(&format!(" Every op takes [{}].", common.join(", ")));
    }
    desc.push_str(" op:");
    // property → (op, schema) in op order
    let mut props: BTreeMap<String, Vec<(&str, Json)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for ((op, tool), text) in ops.iter().zip(&texts) {
        let schema = &tool["inputSchema"];
        let mut d = text.clone();
        for s in &shared {
            d = d.replace(s.as_str(), "");
        }
        let d = d.split_whitespace().collect::<Vec<_>>().join(" ");
        let d = d.trim_end_matches('.');
        let params: Vec<String> = param_names(schema).into_iter().filter(|n| !common.contains(n)).collect();
        let params = params.join(", ");
        if params.is_empty() {
            desc.push_str(&format!("\n- {op}: {d}."));
        } else {
            desc.push_str(&format!("\n- {op}: {d}. [{params}]"));
        }
        for (k, v) in schema["properties"].as_object().into_iter().flatten() {
            if !props.contains_key(k) {
                order.push(k.clone());
            }
            let mut v = lean(v);
            if let Some(s) = v["description"].as_str().map(rename_refs) {
                v["description"] = json!(s);
            }
            props.entry(k.clone()).or_default().push((op, v));
        }
    }
    let mut out = serde_json::Map::new();
    let names: Vec<&str> = ops.iter().map(|(op, _)| *op).collect();
    out.insert("op".into(), json!({ "type": "string", "enum": names }));
    for k in order {
        let variants = &props[&k];
        let first = &variants[0].1;
        // Which ops take a parameter is in the description's op lines ([…]): not repeated here.
        let merged = if variants.iter().all(|(_, v)| v == first) {
            first.clone()
        } else {
            // Same parameter name, different meaning per op: one schema per distinct shape,
            // descriptions joined with the op that means it.
            let mut shapes: Vec<Json> = Vec::new();
            for (_, v) in variants {
                let s = strip_description(v);
                if !shapes.contains(&s) {
                    shapes.push(s);
                }
            }
            let mut descs: Vec<String> = Vec::new();
            for (op, v) in variants {
                if let Some(d) = v["description"].as_str().map(|d| d.trim_end_matches('.')) {
                    let line = format!("{op}: {d}");
                    if !descs.iter().any(|x| x.ends_with(d)) {
                        descs.push(line);
                    }
                }
            }
            // String enums of several ops become one enum.
            let enums: Option<Vec<&Vec<Json>>> =
                shapes.iter().map(|x| x["enum"].as_array().filter(|_| x["type"] == "string")).collect();
            if let Some(enums) = enums.filter(|e| e.len() > 1) {
                let mut all: Vec<Json> = Vec::new();
                for e in enums {
                    for v in e {
                        if !all.contains(v) {
                            all.push(v.clone());
                        }
                    }
                }
                shapes = vec![json!({ "type": "string", "enum": all })];
            }
            let mut m = if shapes.len() == 1 { shapes.remove(0) } else { json!({ "anyOf": shapes }) };
            if !descs.is_empty() {
                m["description"] = json!(descs.join("; "));
            }
            m
        };
        out.insert(k, merged);
    }
    json!({
        "name": g.name,
        "description": desc,
        "inputSchema": { "type": "object", "properties": out, "required": ["op"] },
    })
}

/// The tool list for a profile, built from the per-action tools.
pub fn tools(internal: &[Json], profile: Profile) -> Vec<Json> {
    let by_name: BTreeMap<&str, &Json> =
        internal.iter().filter_map(|t| t["name"].as_str().map(|n| (n, t))).collect();
    let mut v = Vec::new();
    for name in SINGLE {
        if let Some(t) = by_name.get(name).filter(|_| profile.has_single(name)) {
            let mut t = (*t).clone();
            t["inputSchema"] = lean(&t["inputSchema"]);
            if let Some(d) = t["description"].as_str().map(rename_refs) {
                t["description"] = json!(d);
            }
            t["annotations"] = annotations(name, &[name]);
            v.push(t);
        }
    }
    for g in GROUPS {
        let ops: Vec<(&str, &Json)> = g
            .ops
            .iter()
            .filter(|(op, _)| profile.has(g.name, op))
            .filter_map(|(op, t)| by_name.get(t).map(|j| (*op, *j)))
            .collect();
        if !ops.is_empty() {
            let mut t = grouped(g, &ops);
            let internal: Vec<&str> =
                g.ops.iter().filter(|(op, _)| profile.has(g.name, op)).map(|(_, t)| *t).collect();
            t["annotations"] = annotations(g.name, &internal);
            v.push(t);
        }
    }
    v
}

/// Ops that moved to another group (B-186): the old `group:op` still works, unlisted.
const MOVED: &[(&str, &str, &str)] = &[
    ("screen", "save", "screen_file"),
    ("screen", "compare", "screen_file"),
    ("screen", "record", "screen_file"),
    ("screen", "annotate", "screen_file"),
    ("ui", "act", "ui_edit"),
];

/// Maps a grouped call to its internal tool and arguments (without `op`).
pub fn resolve(tool: &str, args: Json, profile: Profile) -> Result<(String, Json), String> {
    let op = args.get("op").and_then(Json::as_str);
    let tool = MOVED.iter().find(|(g, o, _)| *g == tool && Some(*o) == op).map_or(tool, |(_, _, to)| *to);
    resolve_in(tool, args, profile)
}

fn resolve_in(tool: &str, mut args: Json, profile: Profile) -> Result<(String, Json), String> {
    if SINGLE.contains(&tool) {
        if !profile.has_single(tool) {
            return Err(format!("{tool} is not offered here"));
        }
        return Ok((tool.to_string(), args));
    }
    let Some(g) = GROUPS.iter().find(|g| g.name == tool) else {
        let groups: Vec<&str> = GROUPS.iter().map(|g| g.name).collect();
        return Err(format!("unknown tool {tool} (tools: desktop_state, test_monitor, {})", groups.join(", ")));
    };
    let ops = || g.ops.iter().filter(|(o, _)| profile.has(g.name, o)).map(|(o, _)| *o).collect::<Vec<_>>().join(", ");
    let op = args.as_object_mut().and_then(|m| m.remove("op"));
    let Some(op) = op.as_ref().and_then(Json::as_str) else {
        return Err(format!("{tool}: op missing (one of {})", ops()));
    };
    match g.ops.iter().find(|(o, _)| *o == op && profile.has(g.name, o)) {
        Some((_, internal)) => Ok((internal.to_string(), args)),
        None => Err(format!("{tool}: unknown op {op:?} (one of {})", ops())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Byte budgets of the tool lists (JSON as sent), see `tool_list_budget`.
    const FULL_BUDGET: usize = 67_200; // +event:wait (B-191), +access project/reason (B-215)
    const CORE_BUDGET: usize = 37_400; // +access (B-187), +window:pip (PiP step 2), +access project/reason (B-215)

    #[test]
    fn every_internal_tool_is_offered_or_excluded() {
        let grouped: Vec<&str> = GROUPS.iter().flat_map(|g| g.ops.iter().map(|(_, t)| *t)).collect();
        let mut missing = Vec::new();
        for t in crate::ai::mcp::internal_tools() {
            let name = t["name"].as_str().unwrap().to_string();
            if !SINGLE.contains(&name.as_str())
                && !grouped.contains(&name.as_str())
                && !NOT_OFFERED.iter().any(|(n, _)| *n == name)
            {
                missing.push(name);
            }
        }
        assert!(missing.is_empty(), "internal tools in no group and not in NOT_OFFERED: {missing:?}");
        let internal: Vec<String> =
            crate::ai::mcp::internal_tools().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        // Those of the features are only listed while the app is on.
        let of_apps: Vec<String> = crate::optional::defs().iter().map(|d| crate::ai::tool_name(d.0.name)).collect();
        for t in &grouped {
            assert!(internal.iter().chain(&of_apps).any(|n| n == t), "group op points to unknown tool {t}");
        }
    }

    /// The tool list is in every agent's context (or loaded per tool by clients with tool search): it
    /// may not grow unnoticed. Raise a budget only on purpose, after trimming what can go.
    #[test]
    fn tool_list_budget() {
        let internal = crate::ai::mcp::internal_tools();
        for (profile, budget) in [(Profile::Full, FULL_BUDGET), (Profile::Core, CORE_BUDGET)] {
            let tools = tools(&internal, profile);
            let mut sizes: Vec<(usize, String)> =
                tools.iter().map(|t| (t.to_string().len(), t["name"].as_str().unwrap().to_string())).collect();
            sizes.sort_unstable_by(|a, b| b.cmp(a));
            let total = serde_json::to_string(&tools).unwrap().len();
            if let Some(dir) = std::env::var_os("LUNEO_DUMP_TOOLS") {
                std::fs::write(std::path::Path::new(&dir).join(format!("{profile:?}.json")), serde_json::to_string_pretty(&tools).unwrap()).unwrap();
            }
            eprintln!("{profile:?}: {} tools, {total} bytes; largest {:?}", tools.len(), &sizes[..5]);
            assert!(total <= budget, "{profile:?} tool list is {total} bytes, budget {budget}");
        }
    }

    #[test]
    fn renames_references() {
        assert_eq!(rename_refs("image id for screen_zoom / screen_ocr"), "image id for screen:zoom / screen:ocr");
        assert_eq!(rename_refs("osd.volume_step and wait"), "osd.volume_step and wait");
        assert_eq!(rename_refs("from window_tree."), "from ui:tree.");
        assert_eq!(rename_refs("desktop_state audio.outputs"), "desktop_state audio.outputs");
    }

    #[test]
    fn ops_are_unique_and_resolve() {
        let mut seen = std::collections::HashSet::new();
        for g in GROUPS {
            for (op, t) in g.ops {
                assert!(seen.insert(*t), "{t} twice");
                let (name, args) = resolve(g.name, json!({ "op": op, "x": 1 }), Profile::Full).unwrap();
                assert_eq!(name, *t);
                assert_eq!(args, json!({ "x": 1 }));
            }
        }
        assert!(resolve("mouse", json!({ "op": "click" }), Profile::Core).is_ok());
        assert!(resolve("mouse", json!({ "op": "down" }), Profile::Core).is_err());
        assert!(resolve("test_monitor", json!({}), Profile::Core).is_err());
        assert!(resolve("audio", json!({}), Profile::Full).is_err());
        // B-186: moved ops keep their old name.
        assert_eq!(resolve("screen", json!({ "op": "record" }), Profile::Full).unwrap().0, "screen_record");
        assert_eq!(resolve("ui", json!({ "op": "act", "ref": "e1" }), Profile::Core).unwrap().0, "window_act");
    }

    #[test]
    fn leans_schemas() {
        let v = json!({ "type": ["integer", "null"], "description": "a\nb" });
        assert_eq!(lean(&v), json!({ "type": "integer", "description": "a b" }));
        let v = json!({ "oneOf": [{ "const": "x", "type": "string", "description": "X." }, { "const": "y", "type": "string" }] });
        assert_eq!(lean(&v), json!({ "type": "string", "enum": ["x", "y"], "description": "x: X" }));
        let v = json!({ "anyOf": [{ "type": "object", "properties": {} }, { "type": "null" }], "description": "d" });
        assert_eq!(lean(&v), json!({ "type": "object", "properties": {}, "description": "d" }));
    }

    #[test]
    fn merges_shared_params() {
        let a = json!({ "name": "a_x", "description": "Do x.", "inputSchema": { "type": "object",
            "properties": { "v": { "type": "integer", "description": "level" }, "w": { "type": "string" } }, "required": ["v"] } });
        let b = json!({ "name": "a_y", "description": "Do y", "inputSchema": { "type": "object",
            "properties": { "v": { "type": "string", "description": "name" }, "w": { "type": "string" } } } });
        let g = Group { name: "a", intro: "A.", ops: &[("x", "a_x"), ("y", "a_y")] };
        let t = grouped(&g, &[("x", &a), ("y", &b)]);
        assert_eq!(t["inputSchema"]["properties"]["w"], json!({ "type": "string" }));
        assert_eq!(t["inputSchema"]["properties"]["v"]["description"], "x: level; y: name");
        assert!(t["inputSchema"]["properties"]["v"]["anyOf"].is_array());
        assert!(t["description"].as_str().unwrap().contains("- x: Do x. [v*, w]"));
    }
}
