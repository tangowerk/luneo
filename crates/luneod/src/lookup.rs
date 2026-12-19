//! Lookup section of the panel's side column (M10): every described key bind, grouped,
//! plus palette prefixes and capture overlay keys. Typing filters; Enter on a bind replays its
//! key combination through the virtual keyboard once the panel has let go of the keyboard.

use serde::Deserialize;

/// One row: a name and the key chips, plus the combination to replay (None: not runnable).
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub keys: Vec<String>,
    pub combo: Option<String>,
    /// Launch-or-focus bind (shown with a marker).
    pub focus: bool,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub name: &'static str,
    pub rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Bind {
    #[serde(default)]
    modmask: u32,
    #[serde(default)]
    key: String,
    /// xkb key code of a `code:N` bind (its `key` is empty).
    #[serde(default)]
    keycode: u32,
    #[serde(default)]
    description: String,
    #[serde(default)]
    has_description: bool,
    #[serde(default)]
    submap: String,
    #[serde(default)]
    mouse: bool,
}

/// Group order in the list.
const GROUPS: &[&str] = &["Apps", "luneo", "Windows", "Workspaces", "Capture", "Media and hardware", "Other"];

/// Group of a bind by its description and key (binds carry no group).
fn group_of(desc: &str, key: &str) -> &'static str {
    let d = desc.to_lowercase();
    let k = key.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| d.contains(w));
    if k.contains("print") || has(&["screenshot", "record", "capture", "colour pick", "color pick"]) {
        "Capture"
    } else if k.starts_with("xf86") || has(&["volume", "brightness", "mute", "track", "play /", "backlight", "eject"]) {
        "Media and hardware"
    } else if has(&["workspace", "monitor", "scratchpad", "quake"]) {
        "Workspaces"
    } else if has(&[
        "window", "focus on", "full screen", "full width", "split", "pseudo", "group", "minimi", "swap", "close", "reveal",
    ]) {
        "Windows"
    } else if has(&["palette", "panel", "picker", "menu", "lock", "undo", "clipboard", "emoji", "agents", "zoom"]) {
        "luneo"
    } else if has(&["copy", "paste", "cut", "select all", "superwhisper"]) {
        "Other"
    } else {
        "Apps"
    }
}

/// Modifier chips in display order (mask bit, chip, combo name).
const MODS: &[(u32, &str, &str)] = &[(64, "Super", "super"), (1, "Shift", "shift"), (4, "Ctrl", "ctrl"), (8, "Alt", "alt")];

/// Display form of a key name (Hyprland's names, which `[[bind]]` keeps).
pub fn key_chip(key: &str) -> String {
    let named = match key.to_ascii_lowercase().as_str() {
        "return" => "Return",
        "space" => "Space",
        "escape" => "Esc",
        "tab" => "Tab",
        "left" => "←",
        "right" => "→",
        "up" => "↑",
        "down" => "↓",
        "grave" => "`",
        "slash" => "/",
        "minus" => "-",
        "equal" => "=",
        "comma" => ",",
        "period" => ".",
        "semicolon" => ";",
        "print" => "Print",
        "mouse:272" => "Drag L",
        "mouse:273" => "Drag R",
        "mouse_down" => "Wheel ↓",
        "mouse_up" => "Wheel ↑",
        "super_l" => "tap",
        "xf86audioraisevolume" => "Vol +",
        "xf86audiolowervolume" => "Vol −",
        "xf86audiomute" => "Mute",
        "xf86audiomicmute" => "Mic mute",
        "xf86monbrightnessup" => "Bright +",
        "xf86monbrightnessdown" => "Bright −",
        "xf86kbdbrightnessup" => "Kbd +",
        "xf86kbdbrightnessdown" => "Kbd −",
        "xf86audioplay" | "xf86audiopause" => "Play",
        "xf86audionext" => "Next",
        "xf86audioprev" => "Prev",
        "xf86poweroff" => "Power",
        "xf86calculator" => "Calc",
        "xf86eject" => "Eject",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    let mut cs = key.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) => c.to_uppercase().collect(),
        _ => key.strip_prefix("XF86").unwrap_or(key).to_string(),
    }
}

/// "Switch to workspace 4" → ("Switch to workspace", 4).
fn numbered(desc: &str) -> Option<(&str, u32)> {
    let (head, n) = desc.rsplit_once(' ')?;
    Some((head, n.parse().ok()?))
}

/// `j/binds`-shaped JSON from luneo's own bind list (`[[bind]]` + defaults), for luneo-wm
/// where there is no Hyprland to ask. Binds without `desc` are kept (`has_description: false`).
pub fn binds_json(binds: &[toml::Table]) -> String {
    let mut out = Vec::new();
    for b in binds {
        let Some(keys) = b.get("keys").and_then(toml::Value::as_str) else { continue };
        let mut parts: Vec<&str> = keys.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
        let Some(key) = parts.pop() else { continue };
        let mut mask = 0u32;
        let mut ok = true;
        for m in parts {
            mask |= match m.to_uppercase().as_str() {
                "SUPER" | "MOD4" | "WIN" | "LOGO" => 64,
                "SHIFT" => 1,
                "CTRL" | "CONTROL" => 4,
                "ALT" | "MOD1" => 8,
                _ => {
                    ok = false;
                    0
                }
            };
        }
        if !ok {
            continue;
        }
        let desc = b.get("desc").and_then(toml::Value::as_str).unwrap_or_default();
        let mouse = b.get("mouse").and_then(toml::Value::as_bool) == Some(true);
        let (key, keycode) = match key.strip_prefix("code:").map(str::parse::<u32>) {
            Some(Ok(c)) => ("", c),
            Some(Err(_)) => continue,
            None => (key, 0),
        };
        out.push(serde_json::json!({
            "modmask": mask, "key": key, "keycode": keycode, "description": desc,
            "has_description": !desc.is_empty(), "submap": "", "mouse": mouse,
        }));
    }
    serde_json::Value::Array(out).to_string()
}

/// luneo-wm's own keys (`luneo_wmconf::BUILTIN_BINDS`, test-bed keys left out) as a group of the
/// cheat sheet: they are not luneo.toml binds, so the bind list doesn't have them. The numbered
/// workspace keys are one row. Not runnable from the list (replayed keys don't reach luneo-wm).
pub fn builtin_group(layout: Option<&crate::keymap::Layout>) -> Group {
    let chips = |keys: &str| -> Vec<String> {
        keys.split('+')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| match p.to_lowercase().as_str() {
                "super" => "Super".to_string(),
                "shift" => "Shift".to_string(),
                "ctrl" => "Ctrl".to_string(),
                "alt" => "Alt".to_string(),
                _ if p.starts_with("code:") => crate::keymap::key_label(layout, p),
                _ => key_chip(p),
            })
            .collect()
    };
    let mut rows = Vec::new();
    for b in luneo_wmconf::BUILTIN_BINDS.iter().filter(|b| !b.test_bed) {
        let digit = |p: &str| b.action.strip_prefix(p).is_some_and(|n| n.len() == 1 && n.chars().all(|c| c.is_ascii_digit()));
        if digit("go-") {
            if b.action == "go-1" {
                rows.push(Row { name: "App in place 1–9".into(), keys: vec!["Super".into(), "1…9".into()], combo: None, focus: false });
            }
            continue;
        }
        if digit("beside-") {
            if b.action == "beside-1" {
                let keys = vec!["Super".into(), "Shift".into(), "1…9".into()];
                rows.push(Row { name: "App in place 1–9 beside the focused one".into(), keys, combo: None, focus: false });
            }
            continue;
        }
        rows.push(Row { name: b.desc.to_string(), keys: chips(b.keys), combo: None, focus: false });
    }
    Group { name: "luneo-wm", rows }
}

/// Builds the groups from `j/binds` JSON (`focus`: descriptions of launch-or-focus binds;
/// `layout` labels `code:N` keys, B-072).
pub fn from_binds(json: &str, focus: &[String], layout: Option<&crate::keymap::Layout>, code_combo: bool) -> Vec<Group> {
    let mut binds: Vec<Bind> = serde_json::from_str(json).unwrap_or_default();
    // `code:N` binds report an empty key and their key code: name the key by the layout's
    // symbol (numbered ones like "Switch to workspace 3" are merged into one row below).
    for b in &mut binds {
        if b.key.is_empty()
            && b.keycode > 0
            && numbered(&b.description).is_none()
            && let Some(sym) = layout.and_then(|l| l.sym(b.keycode))
        {
            b.key = xkbcommon::xkb::keysym_get_name(sym);
        }
    }
    let mut groups: Vec<Group> = GROUPS.iter().map(|g| Group { name: g, rows: Vec::new() }).collect();
    // Numbered binds whose key Hyprland lost (`code:N` keys report an empty key): one row per
    // description head and modifiers.
    let mut merged: Vec<(String, u32, Vec<u32>)> = Vec::new();
    let mut seen: Vec<(u32, String)> = Vec::new();
    for b in &binds {
        if !b.has_description || b.description.is_empty() || !b.submap.is_empty() || b.key.starts_with("switch:") {
            continue;
        }
        if b.key.is_empty() {
            if let Some((head, n)) = numbered(&b.description) {
                match merged.iter_mut().find(|m| m.0 == head && m.1 == b.modmask) {
                    Some(m) => m.2.push(n),
                    None => merged.push((head.to_string(), b.modmask, vec![n])),
                }
            }
            continue;
        }
        // The same combination twice (config + runtime rebind) shows once.
        let id = (b.modmask, b.key.to_lowercase());
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let mut keys: Vec<String> = MODS.iter().filter(|m| b.modmask & m.0 != 0).map(|m| m.1.to_string()).collect();
        keys.push(if b.keycode > 0 { crate::keymap::key_label(layout, &format!("code:{}", b.keycode)) } else { key_chip(&b.key) });
        let runnable = !b.mouse && !b.key.starts_with("mouse") && !b.key.eq_ignore_ascii_case("super_l");
        let combo = runnable.then(|| {
            let mut c: Vec<&str> = MODS.iter().filter(|m| b.modmask & m.0 != 0).map(|m| m.2).collect();
            let code = format!("code:{}", b.keycode);
            // luneo-wm matches a `code:N` bind by its key code, not by the symbol's name.
            c.push(if code_combo && b.keycode > 0 { &code } else { &b.key });
            c.join("+")
        });
        let g = group_of(&b.description, &b.key);
        let row = Row { name: b.description.clone(), keys, combo, focus: focus.contains(&b.description) };
        if let Some(gr) = groups.iter_mut().find(|x| x.name == g) {
            gr.rows.push(row);
        }
    }
    for (head, mask, mut ns) in merged {
        if ns.len() < 2 {
            continue;
        }
        ns.sort_unstable();
        let (lo, hi) = (ns[0], ns[ns.len() - 1]);
        let mut keys: Vec<String> = MODS.iter().filter(|m| mask & m.0 != 0).map(|m| m.1.to_string()).collect();
        keys.push(format!("{}…{}", lo % 10, hi % 10));
        let g = group_of(&head, "");
        if let Some(gr) = groups.iter_mut().find(|x| x.name == g) {
            gr.rows.push(Row { name: format!("{head} {lo}–{hi}"), keys, combo: None, focus: false });
        }
    }
    let fixed = |rows: &[(&str, &[&str])]| -> Vec<Row> {
        rows.iter()
            .map(|(n, k)| Row { name: n.to_string(), keys: k.iter().map(|s| s.to_string()).collect(), combo: None, focus: false })
            .collect()
    };
    groups.push(Group {
        name: "Palette prefixes",
        rows: fixed(&[
            ("Calculator", &["="]),
            ("Run command (Ctrl+Enter: background)", &[">"]),
            ("Ask AI", &["<"]),
            ("Help", &["?"]),
            ("Sub-actions of an entry", &["Tab"]),
        ]),
    });
    groups.push(Group {
        name: "Capture overlay",
        rows: fixed(&[
            ("Screenshot · text · ask AI · colour", &["S", "T", "A", "C"]),
            ("Record · edit", &["R", "E"]),
            ("Recording: desktop audio · mic · webcam", &["D", "M", "W"]),
            ("Delay 3 s / 5 s", &["3", "5"]),
            ("Whole output", &["Return"]),
        ]),
    });
    groups.retain(|g| !g.rows.is_empty());
    groups
}

/// Rows matching `q` (case-insensitive, name or group or key chips), with their group names.
/// An empty query keeps everything.
pub fn filter<'a>(groups: &'a [Group], q: &str) -> Vec<(&'static str, &'a Row)> {
    let q = q.trim().to_lowercase();
    let mut out = Vec::new();
    for g in groups {
        let gm = !q.is_empty() && g.name.to_lowercase().contains(&q);
        for r in &g.rows {
            let hit = q.is_empty()
                || gm
                || r.name.to_lowercase().contains(&q)
                || q.split_whitespace().all(|w| r.name.to_lowercase().contains(w) || r.keys.iter().any(|k| k.eq_ignore_ascii_case(w)));
            if hit {
                out.push((g.name, r));
            }
        }
    }
    out
}

/// Total rows.
pub fn count(groups: &[Group]) -> usize {
    groups.iter().map(|g| g.rows.len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_binds_get_layout_names() {
        let json = r#"[{"modmask":68,"key":"","keycode":20,"description":"Zoom out","has_description":true},
            {"modmask":64,"key":"","keycode":10,"description":"Switch to workspace 1","has_description":true},
            {"modmask":64,"key":"","keycode":11,"description":"Switch to workspace 2","has_description":true}]"#;
        let l = crate::keymap::tests::german();
        let g = from_binds(json, &[], Some(&l), false);
        let rows: Vec<&Row> = g.iter().flat_map(|g| &g.rows).collect();
        let zoom = rows.iter().find(|r| r.name == "Zoom out").expect("zoom row");
        assert_eq!(zoom.keys, ["Super", "Ctrl", "ß"]);
        assert_eq!(zoom.combo.as_deref(), Some("super+ctrl+ssharp"));
        assert!(rows.iter().any(|r| r.name == "Switch to workspace 1–2"));
        // Without a layout the bind stays out (no key name to show).
        assert!(!from_binds(json, &[], None, false).iter().flat_map(|g| &g.rows).any(|r| r.name == "Zoom out"));
    }

    #[test]
    fn luneo_bind_list_becomes_lookup_json() {
        let list: Vec<toml::Table> = toml::from_str::<toml::Table>(
            r#"[[bind]]
keys = "SUPER + RETURN"
exec = "foot"
desc = "Terminal"
[[bind]]
keys = "SUPER + CTRL + code:20"
luneo = "x"
desc = "Zoom out"
[[bind]]
keys = "SUPER + mouse:272"
mouse = true
dsp = "window.drag"
desc = "Move window"
[[bind]]
keys = "SUPER + K"
exec = "k"
[[bind]]
keys = "HYPER + Q"
exec = "q"
desc = "Bad mod"
"#,
        )
        .unwrap()["bind"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_table().cloned())
            .collect();
        let g = from_binds(&binds_json(&list), &[], Some(&crate::keymap::tests::german()), true);
        let rows: Vec<&Row> = g.iter().flat_map(|g| &g.rows).collect();
        let t = rows.iter().find(|r| r.name == "Terminal").expect("terminal");
        assert_eq!(t.keys, ["Super", "Return"]);
        assert_eq!(t.combo.as_deref(), Some("super+RETURN"));
        assert!(rows.iter().any(|r| r.name == "Move window" && r.combo.is_none()));
        let zoom = rows.iter().find(|r| r.name == "Zoom out").expect("zoom");
        assert_eq!(zoom.keys, ["Super", "Ctrl", "ß"]);
        assert_eq!(zoom.combo.as_deref(), Some("super+ctrl+code:20"));
        // No description, unknown modifier: not listed.
        assert!(!rows.iter().any(|r| r.name == "Bad mod" || r.keys.contains(&"K".to_string())));
    }

    const BINDS: &str = r#"[
      {"modmask":64,"key":"RETURN","description":"Terminal","has_description":true,"submap":"","mouse":false},
      {"modmask":64,"key":"","description":"Switch to workspace 1","has_description":true,"submap":"","mouse":false},
      {"modmask":64,"key":"","description":"Switch to workspace 10","has_description":true,"submap":"","mouse":false},
      {"modmask":65,"key":"O","description":"Obsidian","has_description":true,"submap":"","mouse":false},
      {"modmask":0,"key":"PRINT","description":"Capture","has_description":true,"submap":"","mouse":false},
      {"modmask":0,"key":"PRINT","description":"Capture","has_description":true,"submap":"","mouse":false},
      {"modmask":64,"key":"mouse:272","description":"Move window","has_description":true,"submap":"","mouse":true},
      {"modmask":64,"key":"K","description":"","has_description":false,"submap":"","mouse":false}
    ]"#;

    #[test]
    fn groups_merges_and_combos() {
        let g = from_binds(BINDS, &["Obsidian".into()], None, false);
        let apps = g.iter().find(|g| g.name == "Apps").unwrap();
        assert_eq!(apps.rows[0].keys, vec!["Super", "Return"]);
        assert_eq!(apps.rows[0].combo.as_deref(), Some("super+RETURN"));
        assert!(apps.rows[1].focus);
        assert_eq!(apps.rows[1].combo.as_deref(), Some("super+shift+O"));
        let ws = g.iter().find(|g| g.name == "Workspaces").unwrap();
        assert_eq!(ws.rows[0].name, "Switch to workspace 1–10");
        assert_eq!(ws.rows[0].keys, vec!["Super", "1…0"]);
        let cap = g.iter().find(|g| g.name == "Capture").unwrap();
        assert_eq!(cap.rows.len(), 1);
        let win = g.iter().find(|g| g.name == "Windows").unwrap();
        assert_eq!(win.rows[0].combo, None);
        assert_eq!(filter(&g, "zzz").len(), 0);
        assert!(filter(&g, "scr").iter().any(|r| r.0 == "Capture overlay"));
        assert_eq!(filter(&g, "work").len(), 1);
        assert_eq!(filter(&g, "print").len(), 1);
    }

    #[test]
    fn luneo_wm_builtins_are_a_group() {
        let g = builtin_group(None);
        assert_eq!(g.name, "luneo-wm");
        let find = |n: &str| g.rows.iter().find(|r| r.name.contains(n));
        assert_eq!(find("Open a terminal").map(|r| r.keys.clone()), Some(vec!["Ctrl".into(), "Alt".into(), "Return".into()]));
        assert!(find("App in place 1 beside").is_none(), "the numbered keys are one row");
        assert_eq!(find("App in place 1–9").map(|r| r.keys.len()), Some(2));
        assert_eq!(find("1–9 beside").map(|r| r.keys.len()), Some(3));
        assert!(find("test bed").is_none());
        assert!(g.rows.iter().all(|r| r.combo.is_none()));
        assert!(find("Dual view").is_some());
    }
}
