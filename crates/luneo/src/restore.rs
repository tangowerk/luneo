//! `luneo uninstall --restore`: gives the desktop back to Omarchy.
//!
//! Undoes every switch luneo made on this machine, from a fixed list (see SPEC): luneod stopped
//! and disabled (its stop hook drops the runtime binds), Omarchy's notification, polkit and lock
//! plugins enabled again and its idle timers restored in `~/.config/omarchy/shell.json` (values
//! from the oldest `shell.json.luneo-bak-*`), hypridle back in `~/.config/hypr/autostart.lua`,
//! the lock redirect plugin (`luneo.lock`, serves the shell's `lock` IPC target) removed, `omarchy-sleep-lock.service` enabled, then
//! the session cutover undone (hyprland.lua/bindings.lua/hyprland-mimeapps.list from their oldest
//! backups, Omarchy user services enabled again), hypridle started and the Omarchy shell restarted
//! inside the Hyprland session; app theme links/imports (btop, Neovim, foot and other terminals)
//! go back to Omarchy's theme files. Binaries,
//! luneo's config and the backups stay. Works from a TTY (Hyprland is reached via `--instance`).
//! Files are edited in place with the rest untouched; each edited file is saved first as
//! `<file>.luneo-restore-<time>`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Plugins luneo may have disabled (removed from `disabledPlugins` unless the original had them).
const PLUGINS: [&str; 3] = ["omarchy.notifications", "omarchy.polkit", "omarchy.lock"];
/// Our Omarchy plugin serving the shell IPC target `lock` (contrib/omarchy/luneo.lock).
pub const LOCK_PLUGIN: &str = "luneo.lock";
/// Marker in its manifest (only a directory carrying it is removed).
pub const REDIRECT_MARKER: &str = "luneo: lock redirect";
const HYPRIDLE_COMMENT: &str = "-- luneo runs the idle chain";
const HYPRIDLE_LINE: &str = "o.launch_on_start(\"hypridle\")";
/// hyprland.lua after the session cutover loads this module (the frozen Omarchy defaults).
const CUTOVER_MARKER: &str = "hypr.luneo.main";
/// hyprland.lua since M12a: luneo's loader of the generated luneo.lua (hyprconf::LOADER_MARKER).
const LOADER_MARKER: &str = "-- luneo: generated Hyprland config";
/// Rendered app theme files (M8d); links and imports pointing here are luneo's.
const APPTHEME_DIR: &str = "/luneo/theme/";
/// Omarchy user services switched off by the session cutover.
const CUTOVER_UNITS: [&str; 5] = [
    "owed.service",
    "omarchy-crash-watch.service",
    "omarchy-fcitx5.service",
    "omarchy-migrate-notify.service",
    "omarchy-recover-internal-monitor.service",
];

use luneo_proto::claude;

struct Step {
    what: String,
    run: Box<dyn Fn() -> Result<(), String>>,
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

fn stamp() -> String {
    Command::new("date").arg("+%Y%m%d-%H%M%S").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_else(|| "now".into())
}

/// Oldest `<file>.luneo-bak-*` (the state before luneo touched it).
fn oldest_backup(file: &Path) -> Option<PathBuf> {
    let dir = file.parent()?;
    let prefix = format!("{}.luneo-bak-", file.file_name()?.to_string_lossy());
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().map(|n| n.to_string_lossy().starts_with(&prefix)).unwrap_or(false))
        .collect();
    v.sort();
    v.into_iter().next()
}

fn quiet(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.stdout(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn systemctl_user(args: &[&str]) -> Result<(), String> {
    quiet(Command::new("systemctl").arg("--user").args(args))
}

fn unit_state(args: &[&str]) -> String {
    Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// hyprctl for the running Hyprland, also from a TTY (no HYPRLAND_INSTANCE_SIGNATURE there).
fn hyprctl(args: &[&str]) -> Result<(), String> {
    let mut c = Command::new("hyprctl");
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        c.args(["--instance", "0"]);
    }
    let out = c.args(args).output().map_err(|e| format!("hyprctl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || text.trim_start().starts_with("error") {
        return Err(format!("hyprctl: {}", text.trim()));
    }
    Ok(())
}

/// Runs `cmd` inside the Hyprland session (its environment, its cgroup).
fn hypr_exec(cmd: &str) -> Result<(), String> {
    hyprctl(&["dispatch", &format!("hl.dsp.exec_cmd(\"{}\")", cmd.replace('\\', "\\\\").replace('"', "\\\""))])
}

fn running(name: &str) -> bool {
    Command::new("pgrep").args(["-x", "-u", &uid(), name]).stdout(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn uid() -> String {
    std::env::var("UID").ok().unwrap_or_else(|| {
        Command::new("id").arg("-u").output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
    })
}

// ---------------------------------------------------------------------------------------------
// shell.json (text edits: the rest of the file stays byte for byte)

/// Position of `"key"` as a key of the top-level object (depth 1, outside strings).
fn top_key(text: &str, key: &str) -> Option<usize> {
    let needle = format!("\"{key}\"");
    let b = text.as_bytes();
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for i in 0..b.len() {
        let c = b[i];
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => {
                if depth == 1 && text[i..].starts_with(&needle) && text[i + needle.len()..].trim_start().starts_with(':') {
                    return Some(i);
                }
                in_str = true;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// Byte span of the value of the top-level `"key":` (array or object), brackets included.
fn value_span(text: &str, key: &str) -> Option<(usize, usize)> {
    let k = top_key(text, key)?;
    let rest = &text[k + key.len() + 2..];
    let colon = rest.find(':')?;
    let start_rel = rest[colon + 1..].find(|c: char| !c.is_whitespace())? + colon + 1;
    let start = k + key.len() + 2 + start_rel;
    let open = text.as_bytes()[start];
    let close = match open {
        b'[' => b']',
        b'{' => b'}',
        _ => return None,
    };
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    for (i, &b) in text.as_bytes()[start..].iter().enumerate() {
        if in_str {
            match (esc, b) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            x if x == open => depth += 1,
            x if x == close => {
                depth -= 1;
                if depth == 0 {
                    return Some((start, start + i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// Indentation of the line holding byte `pos`.
fn indent_at(text: &str, pos: usize) -> String {
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    text[line_start..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

/// Top-level element spans of the JSON array at `[s, e)`.
fn elements(text: &str, s: usize, e: usize) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let (mut out, mut depth, mut in_str, mut esc, mut start) = (Vec::new(), 0i32, false, false, None);
    for i in s + 1..e - 1 {
        let c = b[i];
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, b'\\') => esc = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            b',' if depth == 0 => {
                if let Some(st) = start.take() {
                    out.push((st, i));
                }
                continue;
            }
            b'"' => in_str = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            _ => {}
        }
        if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(st) = start {
        out.push((st, e - 1));
    }
    // Trim trailing whitespace of each element.
    out.into_iter().map(|(a, z)| (a, a + text[a..z].trim_end().len())).collect()
}

/// Removes the elements of array `key` for which `drop` is true; the rest keep their text.
/// Returns how many were removed.
fn filter_array(text: &mut String, key: &str, drop: impl Fn(&serde_json::Value) -> bool) -> Result<usize, String> {
    let Some((s, e)) = value_span(text, key) else { return Ok(0) };
    let els = elements(text, s, e);
    let mut keep = Vec::new();
    for (a, z) in &els {
        let v: serde_json::Value = serde_json::from_str(&text[*a..*z]).map_err(|e| format!("shell.json {key}: {e}"))?;
        if !drop(&v) {
            keep.push(text[*a..*z].to_string());
        }
    }
    let removed = els.len() - keep.len();
    if removed == 0 {
        return Ok(0);
    }
    let ind = indent_at(text, s);
    let new = if keep.is_empty() {
        "[]".to_string()
    } else {
        let items: Vec<String> = keep.iter().map(|k| format!("{ind}  {k}")).collect();
        format!("[\n{}\n{ind}]", items.join(",\n"))
    };
    text.replace_range(s..e, &new);
    Ok(removed)
}

/// The restored shell.json text and what changed, or None when nothing is left to do.
pub fn restore_shell_json(current: &str, original: Option<&str>) -> Result<Option<(String, Vec<String>)>, String> {
    let cur: serde_json::Value = serde_json::from_str(current).map_err(|e| format!("shell.json: {e}"))?;
    let orig: Option<serde_json::Value> = original.and_then(|o| serde_json::from_str(o).ok());
    let mut text = current.to_string();
    let mut changes = Vec::new();

    // disabledPlugins: drop the ids luneo added.
    let orig_disabled: Vec<String> = orig
        .as_ref()
        .and_then(|o| o.get("disabledPlugins"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let disabled: Vec<String> =
        cur.get("disabledPlugins").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
    let keep: Vec<String> =
        disabled.iter().filter(|p| !PLUGINS.contains(&p.as_str()) || orig_disabled.contains(p)).cloned().collect();
    if keep.len() != disabled.len() {
        filter_array(&mut text, "disabledPlugins", |v| v.as_str().map(|p| !keep.iter().any(|k| k == p)).unwrap_or(false))?;
        let gone: Vec<&str> = disabled.iter().filter(|p| !keep.contains(p)).map(String::as_str).collect();
        changes.push(format!("enable Omarchy plugins {}", gone.join(", ")));
    }

    // plugins: our lock redirect.
    if filter_array(&mut text, "plugins", |v| v.get("id").and_then(|i| i.as_str()) == Some(LOCK_PLUGIN))? > 0 {
        changes.push(format!("remove plugin {LOCK_PLUGIN}"));
    }

    // idle: the timers from before luneo (only keys luneo zeroed).
    if let Some(o_idle) = orig.as_ref().and_then(|o| o.get("idle")) {
        for key in ["lock", "screensaver"] {
            let now = cur.get("idle").and_then(|i| i.get(key)).and_then(|v| v.as_i64());
            let want = o_idle.get(key).and_then(|v| v.as_i64());
            if let (Some(0), Some(w)) = (now, want)
                && w != 0
            {
                let (s, e) = value_span(&text, "idle").ok_or("shell.json: idle not found")?;
                let obj = &text[s..e];
                let k = obj.find(&format!("\"{key}\"")).ok_or("shell.json: idle key not found")?;
                let after = &obj[k..];
                let colon = after.find(':').ok_or("shell.json: bad idle")?;
                let num_start = k + colon + 1 + after[colon + 1..].find(|c: char| !c.is_whitespace()).unwrap_or(0);
                let num_len = obj[num_start..].find(|c: char| !c.is_ascii_digit() && c != '-').unwrap_or(0);
                text.replace_range(s + num_start..s + num_start + num_len, &w.to_string());
                changes.push(format!("idle.{key} = {w} s"));
            }
        }
    }

    if changes.is_empty() {
        return Ok(None);
    }
    serde_json::from_str::<serde_json::Value>(&text).map_err(|e| format!("shell.json edit broke the file ({e}); nothing written"))?;
    Ok(Some((text, changes)))
}

/// autostart.lua with hypridle back (our comment line dropped, the launch uncommented).
pub fn restore_autostart(current: &str) -> Option<String> {
    if !current.lines().any(|l| l.trim_start().starts_with("--") && l.contains(HYPRIDLE_LINE)) {
        return None;
    }
    // Only the launch right after our comment (one the user commented out stays commented).
    if !current.contains(HYPRIDLE_COMMENT) {
        return None;
    }
    let mut out = String::new();
    let mut after_ours = false;
    for l in current.split_inclusive('\n') {
        if l.trim_start().starts_with(HYPRIDLE_COMMENT) {
            after_ours = true;
            continue;
        }
        let t = l.trim_start();
        let ours = std::mem::take(&mut after_ours);
        if ours && t.starts_with("--") && l.contains(HYPRIDLE_LINE) {
            let ind = &l[..l.len() - t.len()];
            out.push_str(ind);
            out.push_str(t.trim_start_matches('-').trim_start());
            continue;
        }
        out.push_str(l);
    }
    Some(out)
}

/// Writes `text` over `path` atomically, after saving the old content next to it. A symlinked
/// file (dotfile managers) is written at its target, so the link stays; permissions are kept.
fn write_with_backup(path: &Path, text: &str, ts: &str) -> Result<(), String> {
    let bak = PathBuf::from(format!("{}.luneo-restore-{ts}", path.display()));
    std::fs::copy(path, &bak).map_err(|e| format!("backup {}: {e}", bak.display()))?;
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let perm = std::fs::metadata(&real).map_err(|e| e.to_string())?.permissions();
    let tmp = PathBuf::from(format!("{}.luneo-tmp", real.display()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, perm).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &real).map_err(|e| format!("{}: {e}", real.display()))
}

// ---------------------------------------------------------------------------------------------

fn plan() -> (Vec<Step>, Vec<String>) {
    let mut steps: Vec<Step> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let ts = stamp();
    let cfg = config_dir();

    let enabled = unit_state(&["is-enabled", "luneod.service"]);
    let active = unit_state(&["is-active", "luneod.service", "luneod-dev.service"]);
    if enabled == "enabled" || active.lines().any(|l| l == "active") {
        steps.push(Step {
            what: "stop and disable luneod.service (drops luneo's runtime key binds)".into(),
            run: Box::new(|| {
                let _ = systemctl_user(&["stop", "luneod-dev.service"]);
                systemctl_user(&["disable", "--now", "luneod.service"])
            }),
        });
    }

    let shell = cfg.join("omarchy/shell.json");
    match std::fs::read_to_string(&shell) {
        Ok(cur) => {
            let orig_path = oldest_backup(&shell);
            let orig = orig_path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
            if orig.is_none() {
                notes.push("no shell.json.luneo-bak-* found: idle timers stay as they are".into());
            }
            match restore_shell_json(&cur, orig.as_deref()) {
                Ok(Some((text, changes))) => {
                    let path = shell.clone();
                    let ts = ts.clone();
                    steps.push(Step {
                        what: format!("{}: {}", shell.display(), changes.join("; ")),
                        run: Box::new(move || write_with_backup(&path, &text, &ts)),
                    });
                }
                Ok(None) => {}
                Err(e) => notes.push(e),
            }
        }
        Err(e) => notes.push(format!("{}: {e}", shell.display())),
    }

    let auto = cfg.join("hypr/autostart.lua");
    let mut hypridle_back = false;
    if let Ok(cur) = std::fs::read_to_string(&auto)
        && let Some(text) = restore_autostart(&cur)
    {
        hypridle_back = true;
        let path = auto.clone();
        let ts = ts.clone();
        steps.push(Step {
            what: format!("{}: launch hypridle again", auto.display()),
            run: Box::new(move || write_with_backup(&path, &text, &ts)),
        });
    }

    let plugin = cfg.join("omarchy/plugins").join(LOCK_PLUGIN);
    if std::fs::read_to_string(plugin.join("manifest.json")).map(|t| t.contains(REDIRECT_MARKER)).unwrap_or(false) {
        steps.push(Step {
            what: format!("remove the lock redirect plugin {}", plugin.display()),
            run: Box::new(move || std::fs::remove_dir_all(&plugin).map_err(|e| e.to_string())),
        });
    }

    let sleep_lock = unit_state(&["is-enabled", "omarchy-sleep-lock.service"]);
    if sleep_lock == "disabled" {
        steps.push(Step {
            what: "enable and start omarchy-sleep-lock.service (lock before sleep)".into(),
            run: Box::new(|| systemctl_user(&["enable", "--now", "omarchy-sleep-lock.service"])),
        });
    }

    // Session cutover (2026-12-03): Hyprland config frozen into hypr/luneo/, Omarchy services off.
    for (name, marker) in [("hypr/hyprland.lua", CUTOVER_MARKER), ("hypr/bindings.lua", ""), ("hyprland-mimeapps.list", "")] {
        let file = cfg.join(name);
        let Some(orig) = oldest_backup(&file) else { continue };
        let Ok(cur) = std::fs::read_to_string(&file) else { continue };
        let Ok(text) = std::fs::read_to_string(&orig) else { continue };
        // hyprland.lua only while it still loads luneo's frozen or generated config; the others whenever they differ.
        let ours = marker.is_empty() || cur.contains(marker) || (name == "hypr/hyprland.lua" && cur.contains(LOADER_MARKER));
        if cur == text || !ours {
            continue;
        }
        let ts = ts.clone();
        steps.push(Step {
            what: format!("{}: back to {}", file.display(), orig.display()),
            run: Box::new(move || write_with_backup(&file, &text, &ts)),
        });
    }
    // App theming (M8d, scripts/switch-apptheme.sh): links back to Omarchy's theme files.
    for name in ["btop/themes/current.theme", "nvim/lua/plugins/theme.lua"] {
        let file = cfg.join(name);
        let Ok(cur) = std::fs::read_link(&file) else { continue };
        if !cur.to_string_lossy().contains(APPTHEME_DIR) {
            continue;
        }
        let Some(target) = oldest_backup(&file).and_then(|b| std::fs::read_link(b).ok()) else {
            notes.push(format!("{}: no symlink backup (*.luneo-bak-*), stays on luneo's theme", file.display()));
            continue;
        };
        steps.push(Step {
            what: format!("{}: link back to {}", file.display(), target.display()),
            run: Box::new(move || {
                std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                std::os::unix::fs::symlink(&target, &file).map_err(|e| format!("{}: {e}", file.display()))
            }),
        });
    }
    for name in ["foot/foot.ini", "alacritty/alacritty.toml", "kitty/kitty.conf", "ghostty/config"] {
        let file = cfg.join(name);
        let Ok(cur) = std::fs::read_to_string(&file) else { continue };
        if !cur.contains(APPTHEME_DIR) {
            continue;
        }
        let Some(text) = oldest_backup(&file).and_then(|b| std::fs::read_to_string(b).ok()) else { continue };
        let ts = ts.clone();
        steps.push(Step {
            what: format!("{}: theme import back to Omarchy's", file.display()),
            run: Box::new(move || write_with_backup(&file, &text, &ts)),
        });
    }
    // Agent accessibility (M8h): toolkit accessibility, only if luneod switched it on.
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"));
    let marker = state.join("luneo/a11y-enabled");
    if marker.exists() {
        steps.push(Step {
            what: "gsettings org.gnome.desktop.interface toolkit-accessibility back to false".into(),
            run: Box::new(move || {
                quiet(Command::new("gsettings").args(["set", "org.gnome.desktop.interface", "toolkit-accessibility", "false"]))?;
                let _ = quiet(Command::new("busctl").args(["--user", "set-property", "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Status", "IsEnabled", "b", "false"]));
                std::fs::remove_file(&marker).map_err(|e| format!("{}: {e}", marker.display()))
            }),
        });
    }
    if Path::new("/usr/local/lib/luneo/browser-color").exists() {
        notes.push("browser colour helper stays installed: `sudo scripts/install-browser-helper.sh --remove`".into());
    }

    let off: Vec<&str> = CUTOVER_UNITS.iter().copied().filter(|u| unit_state(&["is-enabled", u]) == "disabled").collect();
    if !off.is_empty() {
        steps.push(Step {
            what: format!("enable and start {}", off.join(", ")),
            run: Box::new(move || {
                let mut args = vec!["enable", "--now"];
                args.extend(off.iter().copied());
                systemctl_user(&args)
            }),
        });
        notes.push("udiskie, herdr and the monitor watcher start again with the next login (Omarchy autostart)".into());
    }

    if hypridle_back && Path::new("/usr/bin/hypridle").exists() && !running("hypridle") {
        steps.push(Step { what: "start hypridle in the Hyprland session".into(), run: Box::new(|| hypr_exec("hypridle")) });
    }

    if !steps.is_empty() {
        steps.push(Step {
            what: "reload Hyprland and restart the Omarchy shell".into(),
            run: Box::new(|| {
                hyprctl(&["reload"])?;
                hypr_exec("omarchy-restart-shell")
            }),
        });
    }
    if let Some(step) = claude_step() {
        steps.push(step);
    }
    (steps, notes)
}

/// Takes luneo's PermissionRequest hook and status line out of Claude Code's settings (M14c,
/// B-096); the user's own status line comes back.
fn claude_step() -> Option<Step> {
    let path = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from).unwrap_or_else(|| home().join(".claude")).join("settings.json");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
    let ours = |c: &serde_json::Value, suffix: &str| c.as_str().is_some_and(|c| c.ends_with(suffix));
    let hook = v.pointer("/hooks/PermissionRequest").and_then(|a| a.as_array()).is_some_and(|a| {
        a.iter().any(|h| h["hooks"].as_array().is_some_and(|hs| hs.iter().any(|x| ours(&x["command"], claude::PERMISSION_SUFFIX))))
    });
    let status = ours(&v["statusLine"]["command"], claude::COMMAND_SUFFIX);
    if !hook && !status {
        return None;
    }
    Some(Step {
        what: format!("take luneo's {} out of Claude Code's settings", if hook && status { "hook and status line" } else if hook { "permission hook" } else { "status line" }),
        run: Box::new(move || {
            let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            let o = v.as_object_mut().ok_or("settings.json is not an object")?;
            if let Some(hooks) = o.get_mut("hooks").and_then(|h| h.as_object_mut()) {
                if let Some(a) = hooks.get_mut("PermissionRequest").and_then(|a| a.as_array_mut()) {
                    a.retain(|h| !h["hooks"].as_array().is_some_and(|hs| hs.iter().any(|x| ours(&x["command"], claude::PERMISSION_SUFFIX))));
                    if a.is_empty() {
                        hooks.remove("PermissionRequest");
                    }
                }
                if hooks.is_empty() {
                    o.remove("hooks");
                }
            }
            if ours(&o.get("statusLine").cloned().unwrap_or_default()["command"], claude::COMMAND_SUFFIX) {
                let prev: Option<serde_json::Value> = std::fs::read_to_string(claude::chain_path())
                    .ok()
                    .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                    .and_then(|c| c.get("statusLine").cloned());
                match prev {
                    Some(p) => o.insert("statusLine".into(), p),
                    None => o.remove("statusLine"),
                };
            }
            let tmp = path.with_extension("json.luneo-tmp");
            std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap_or_default() + "\n").map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
        }),
    })
}

pub fn run(dry_run: bool, yes: bool) -> ExitCode {
    let (steps, notes) = plan();
    for n in &notes {
        eprintln!("note: {n}");
    }
    if steps.is_empty() {
        println!("Nothing to restore: Omarchy already runs without luneo.");
        return ExitCode::SUCCESS;
    }
    println!("luneo uninstall --restore will:");
    for (i, s) in steps.iter().enumerate() {
        println!("  {}. {}", i + 1, s.what);
    }
    println!("Binaries, luneo.toml and the backups stay.");
    if dry_run {
        println!("(dry run: nothing changed)");
        return ExitCode::SUCCESS;
    }
    if !yes {
        print!("Proceed? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut a = String::new();
        let _ = std::io::stdin().read_line(&mut a);
        if !matches!(a.trim(), "y" | "Y" | "yes") {
            println!("Nothing changed.");
            return ExitCode::FAILURE;
        }
    }
    let mut failed = 0;
    for (i, s) in steps.iter().enumerate() {
        match (s.run)() {
            Ok(()) => println!("  ok   {}. {}", i + 1, s.what),
            Err(e) => {
                failed += 1;
                println!("  FAIL {}. {}: {e}", i + 1, s.what);
            }
        }
    }
    if failed > 0 {
        println!("{failed} step(s) failed; fix them by hand (see above).");
        return ExitCode::FAILURE;
    }
    println!("Done. Omarchy runs the desktop again; `scripts/install-user.sh` brings luneod back.");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIG: &str = r#"{
  "version": 1,
  "plugins": [
    {
      "id": "kc.osd"
    }
  ],
  "disabledPlugins": [
    "omarchy.osd"
  ],
  "idle": {
    "lock": 1200,
    "screensaver": 900
  }
}"#;

    #[test]
    fn shell_json() {
        let cur = r#"{
  "version": 1,
  "plugins": [
    {
      "id": "kc.osd"
    },
    {
      "id": "luneo.lock"
    }
  ],
  "disabledPlugins": [
    "omarchy.osd",
    "omarchy.notifications",
    "omarchy.polkit"
  ],
  "idle": {
    "lock": 0,
    "screensaver": 0
  }
}"#;
        let (text, changes) = restore_shell_json(cur, Some(ORIG)).unwrap().unwrap();
        assert_eq!(text, ORIG);
        assert_eq!(changes.len(), 4);
        assert!(restore_shell_json(ORIG, Some(ORIG)).unwrap().is_none());
    }

    #[test]
    fn shell_json_without_backup_keeps_idle() {
        let cur = "{\"disabledPlugins\": [\"omarchy.lock\"], \"idle\": {\"lock\": 0}}";
        let (text, _) = restore_shell_json(cur, None).unwrap().unwrap();
        assert_eq!(text, "{\"disabledPlugins\": [], \"idle\": {\"lock\": 0}}");
    }

    #[test]
    fn autostart() {
        let cur = "local o = require(\"x\")\n-- luneo runs the idle chain (M7a); restore: uncomment\n-- o.launch_on_start(\"hypridle\")\n";
        assert_eq!(restore_autostart(cur).unwrap(), "local o = require(\"x\")\no.launch_on_start(\"hypridle\")\n");
        assert!(restore_autostart("o.launch_on_start(\"hypridle\")\n").is_none());
        // A launch the user commented out (no luneo comment before it) stays commented.
        assert!(restore_autostart("-- o.launch_on_start(\"hypridle\")\n").is_none());
    }

    #[test]
    fn nested_keys_are_ignored() {
        let t = r#"{"plugins": [{"id": "x", "idle": {"lock": 0}}], "idle": {"lock": 0}}"#;
        let (s, e) = value_span(t, "idle").unwrap();
        assert_eq!(&t[s..e], r#"{"lock": 0}"#);
        assert!(s > 40);
    }

    #[test]
    fn spans() {
        let t = r#"{"a": {"b": "}"}, "c": [1, [2]]}"#;
        let (s, e) = value_span(t, "c").unwrap();
        assert_eq!(&t[s..e], "[1, [2]]");
        let (s, e) = value_span(t, "a").unwrap();
        assert_eq!(&t[s..e], r#"{"b": "}"}"#);
    }
}
