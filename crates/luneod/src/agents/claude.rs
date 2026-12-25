//! luneo's traces in Claude Code's own settings: the status line command that feeds the Agents window's subscription limits (B-096),
//! and a permission hook of old versions that is taken out.

use serde_json::{Value as Json, json};

fn claude_settings_path() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    std::env::var_os("CLAUDE_CONFIG_DIR").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".claude")).join("settings.json")
}

fn read_json(p: &std::path::Path) -> Result<Json, String> {
    match std::fs::read_to_string(p) {
        Ok(t) if t.trim().is_empty() => Ok(json!({})),
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("{}: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

fn write_json(p: &std::path::Path, v: &Json) -> Result<(), String> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("json.luneo-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap_or_default() + "\n").map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

/// luneo's command is Claude Code's status line.
pub fn statusline_on() -> bool {
    read_json(&claude_settings_path()).ok().and_then(|v| v.pointer("/statusLine/command").and_then(Json::as_str).map(str::to_string)).is_some_and(|c| {
        c.ends_with(luneo_proto::claude::COMMAND_SUFFIX)
    })
}

/// Puts luneo's status line command into Claude Code's settings (the user's own one is kept and
/// still shown through luneo's), or takes it out again and gives the user's own one back.
pub fn set_statusline(on: bool, dry: bool) -> Result<String, String> {
    let path = claude_settings_path();
    let chain = luneo_proto::claude::chain_path();
    if on == statusline_on() {
        return Ok(format!("Claude Code status line already {}", if on { "luneo's" } else { "the user's" }));
    }
    let effect = if on { "Claude Code's status line now tells luneo the subscription limits" } else { "Claude Code's status line given back" }.to_string();
    if dry {
        return Ok(effect);
    }
    let mut v = read_json(&path)?;
    let obj = v.as_object_mut().ok_or_else(|| format!("{}: not a JSON object", path.display()))?;
    if on {
        if let Some(prev) = obj.get("statusLine").cloned() {
            write_json(&chain, &json!({ "statusLine": prev }))?;
        } else {
            let _ = std::fs::remove_file(&chain);
        }
        let cmd = format!("{}{}", crate::binds::luneo_bin(), luneo_proto::claude::COMMAND_SUFFIX);
        obj.insert("statusLine".into(), json!({ "type": "command", "command": cmd }));
    } else {
        match read_json(&chain).ok().and_then(|c| c.get("statusLine").cloned()) {
            Some(prev) => {
                obj.insert("statusLine".into(), prev);
            }
            None => {
                obj.remove("statusLine");
            }
        }
        let _ = std::fs::remove_file(&chain);
        let _ = std::fs::remove_file(luneo_proto::claude::limits_path());
    }
    write_json(&path, &v)?;
    Ok(effect)
}

// ---------------------------------------------------------------------------------------------
// Claude Code's PermissionRequest hook (M14c) is gone since B-189 (luneo accompanies, it doesn't
// answer): luneod takes luneo's entry out of Claude Code's user settings once at start.

fn is_ours(h: &Json) -> bool {
    h["hooks"].as_array().is_some_and(|hs| {
        hs.iter().any(|x| x["command"].as_str().is_some_and(|c| c.ends_with(luneo_proto::claude::PERMISSION_SUFFIX)))
    })
}

/// Removes luneo's old PermissionRequest hook from Claude Code's user settings (other hooks stay).
pub fn drop_permission_hook() {
    let path = claude_settings_path();
    let Ok(mut v) = read_json(&path) else { return };
    let Some(arr) = v.pointer_mut("/hooks/PermissionRequest").and_then(Json::as_array_mut) else { return };
    let n = arr.len();
    arr.retain(|h| !is_ours(h));
    if arr.len() == n {
        return;
    }
    let empty = arr.is_empty();
    if let Some(hooks) = v.get_mut("hooks").and_then(Json::as_object_mut) {
        if empty {
            hooks.remove("PermissionRequest");
        }
        if hooks.is_empty()
            && let Some(o) = v.as_object_mut()
        {
            o.remove("hooks");
        }
    }
    match write_json(&path, &v) {
        Ok(()) => eprintln!("luneod: agents: removed luneo's old permission hook from Claude Code's settings"),
        Err(e) => eprintln!("luneod: agents: can't remove the old permission hook: {e}"),
    }
}
