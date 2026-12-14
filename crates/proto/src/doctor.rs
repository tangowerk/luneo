//! System check (B-095): what luneo needs outside the user's home (docs/system-requirements.md),
//! shared by `luneo doctor` and Setup → System. Cheap checks only (files, PATH, one `busctl`
//! call, /proc): it runs when the page opens.

use std::path::Path;
use std::process::Stdio;

use serde::Serialize;

mod session;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// In place.
    Ok,
    /// Missing: a feature doesn't work.
    Missing,
    /// Something gets in the way (a second notification daemon …).
    Warn,
    /// Optional and absent: the feature just isn't offered.
    Optional,
}

#[derive(Serialize, Debug, Clone)]
pub struct Check {
    pub id: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    /// What it is for.
    pub what: &'static str,
    pub level: Level,
    /// The state seen, or how to fix it.
    pub detail: String,
    /// Arch package that provides it (offered for installation when missing or optional).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<&'static str>,
}

fn has(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
}

/// Names on the system bus, running and activatable.
fn system_names() -> Vec<String> {
    let Ok(out) = crate::spawn::command("busctl").args(["--system", "--no-legend", "--no-pager", "list"]).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.split_whitespace().next().map(str::to_string)).collect()
}

/// Process names (comm) of the user's processes.
fn running() -> Vec<String> {
    let uid = std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(u32::MAX);
    let Ok(rd) = std::fs::read_dir("/proc") else { return Vec::new() };
    rd.flatten()
        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
        .filter(|e| std::fs::metadata(e.path()).is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == uid))
        .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok().map(|s| s.trim().to_string()))
        .collect()
}

/// "0.57.2" from `Hyprland --version` ("Hyprland 0.57.2 built from branch …").
fn hyprland_version() -> Option<String> {
    let out = crate::spawn::command("Hyprland").arg("--version").stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let word = text.split_whitespace().skip_while(|w| *w != "Hyprland").nth(1)?;
    let v = word.trim_start_matches('v').trim_end_matches(',');
    v.chars().next()?.is_ascii_digit().then(|| v.to_string())
}

fn version_at_least(v: &str, min: (u32, u32)) -> bool {
    let mut it = v.split(['.', '-']).map(|p| p.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0)) >= min
}

fn unit(args: &[&str]) -> String {
    crate::spawn::command("systemctl").arg("--user").args(args).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

/// Other programs that take a role luneod plays (only one may hold it).
const RIVALS: &[(&str, &str)] = &[
    ("mako", "notifications"),
    ("dunst", "notifications"),
    ("swaync", "notifications"),
    ("fnott", "notifications"),
    ("hypridle", "idle and lock"),
    ("swayidle", "idle and lock"),
    ("hyprpolkitagent", "polkit dialog"),
    ("polkit-gnome-au", "polkit dialog"),
    ("polkit-kde-auth", "polkit dialog"),
    ("lxpolkit", "polkit dialog"),
    ("mate-polkit", "polkit dialog"),
];

/// The session `luneo doctor` runs in (B-132 N4: in Plasma it said nothing about logging in).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Session {
    Hyprland,
    /// luneo's own compositor (LUNEO_WM in its clients): Hyprland isn't needed there.
    LuneoWm,
    /// Not this shell, but a Hyprland of this user runs (ssh, `ssh -X`, a shell from elsewhere).
    HyprlandElsewhere,
    /// Another desktop, named by XDG_CURRENT_DESKTOP, and no Hyprland of this user runs.
    Other(String),
    /// Nothing says which session this is (TTY, ssh, a display without XDG_CURRENT_DESKTOP).
    Unknown,
}

impl Session {
    /// `var`: the environment; `hypr_runs`: a Hyprland instance of this user exists.
    pub fn from_env(var: impl Fn(&str) -> Option<String>, hypr_runs: bool) -> Session {
        let get = |k: &str| var(k).filter(|v| !v.is_empty());
        if get("LUNEO_WM").is_some() {
            return Session::LuneoWm;
        }
        if get("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            return Session::Hyprland;
        }
        if hypr_runs {
            return Session::HyprlandElsewhere;
        }
        let ours = |d: &str| d.split(':').any(|p| p.eq_ignore_ascii_case("hyprland") || p.eq_ignore_ascii_case("luneo"));
        match get("XDG_CURRENT_DESKTOP") {
            Some(d) if !ours(&d) => Session::Other(d),
            _ => Session::Unknown,
        }
    }
}

/// A Hyprland instance of this user: a socket dir in `$XDG_RUNTIME_DIR/hypr`.
fn hyprland_instance() -> bool {
    let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR") else { return false };
    std::fs::read_dir(Path::new(&rt).join("hypr")).is_ok_and(|d| d.flatten().any(|e| e.path().join(".socket.sock").exists()))
}

/// Level and detail of the session check; `installed`: Hyprland is on PATH. MISS (exit 1) only
/// when another desktop is positively identified; an unclear case is a warning.
fn session_check(s: &Session, installed: bool) -> (Level, String) {
    const PICK: &str = "log out and pick 'Hyprland' (or 'luneo') in the login manager";
    match s {
        Session::Hyprland => (Level::Ok, "Hyprland running".into()),
        Session::LuneoWm => (Level::Ok, "luneo-wm running".into()),
        Session::HyprlandElsewhere => (Level::Ok, "Hyprland runs (not in this shell)".into()),
        Session::Other(_) if !installed => (Level::Missing, "Hyprland is not installed".into()),
        Session::Unknown if !installed => (Level::Warn, "Hyprland is not installed".into()),
        Session::Other(d) => (Level::Missing, format!("you are not in the luneo/Hyprland session (this is {d}): {PICK}")),
        Session::Unknown => (Level::Warn, "no Hyprland session found here (TTY or ssh?): luneo runs once you log in with 'Hyprland' (or 'luneo') picked in the login manager".into()),
    }
}

/// luneod says the browser colour is turned off (`/apptheme/browser_enabled`; Setup passes the
/// same path).
pub fn browser_off(daemon: Option<&serde_json::Value>) -> bool {
    daemon.and_then(|d| d.pointer("/apptheme/browser_enabled")).and_then(|b| b.as_bool()) == Some(false)
}

/// A config error of a luneod that doesn't know luneo-wm's sections (older than W8): how to go back.
pub fn wm_rollback_hint(err: &str) -> Option<String> {
    ["output", "input", "look", "window_rule"].iter().any(|k| err.contains(&format!("unknown field `{k}`"))).then(|| {
        "luneo.toml has luneo-wm sections this luneod doesn't know (older than W8): it runs on defaults. \
Put the file from before the migration back: cp ~/.config/luneo/luneo.toml.pre-w8 ~/.config/luneo/luneo.toml && rm ~/.config/luneo/luneo.toml.pre-w8 (or update luneo)"
            .to_string()
    })
}

/// The "Config for luneo-wm" row from introspect `.wmconf` (luneod's wmmigrate).
pub fn wmconf_check(w: &serde_json::Value) -> (Level, String) {
    let strs = |k: &str| w.get(k).and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()).unwrap_or_default();
    if let Some(e) = w.get("error").and_then(|e| e.as_str()) {
        // TOML errors span lines (excerpt and caret): where, then what.
        let lines: Vec<&str> = e.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let e = match lines[..] {
            [first, .., last] if lines.len() > 2 => format!("{first}: {last}"),
            _ => lines.join(" "),
        };
        return (Level::Warn, format!("[hypr] not taken over: {e}"));
    }
    if w.get("missing").and_then(|m| m.as_bool()) == Some(true) {
        let backup = w.get("backup").and_then(|b| b.as_str()).unwrap_or("luneo.toml.pre-w8");
        return (Level::Warn, format!("luneo-wm settings missing; to take them over again: delete {backup} and restart luneod"));
    }
    let migrated = strs("migrated");
    let mut parts = Vec::new();
    match (w.get("done_at").and_then(|d| d.as_str()), w.get("backup").and_then(|b| b.as_str())) {
        (Some(at), Some(backup)) => parts.push(format!(
            "{} settings taken over from [hypr] on {at}; to redo it: delete {backup} and restart luneod",
            migrated.len()
        )),
        _ if migrated.is_empty() => parts.push("nothing to take over from [hypr]".to_string()),
        _ => parts.push(format!("{} settings taken over from [hypr]", migrated.len())),
    }
    let skipped: Vec<String> = w
        .get("skipped")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(|s| format!("{} ({})", s["item"].as_str().unwrap_or("?"), s["reason"].as_str().unwrap_or(""))).collect())
        .unwrap_or_default();
    if !skipped.is_empty() {
        parts.push(format!("not taken over: {}", skipped.join("; ")));
    }
    let notes = strs("notes");
    if !notes.is_empty() {
        parts.push(notes.join("; "));
    }
    (Level::Ok, parts.join(". "))
}

/// The "Key binds" row from introspect `.wmconf.w9` (luneod's pre-w9 step): None when there was
/// nothing to move.
pub fn binds_check(w: &serde_json::Value) -> Option<(Level, String)> {
    if let Some(e) = w.get("error").and_then(|e| e.as_str()) {
        return Some((Level::Warn, format!("[[hypr.bind]] not moved to [[bind]]: {}", e.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" "))));
    }
    let backup = w.get("backup").and_then(|b| b.as_str())?;
    let at = w.get("done_at").and_then(|d| d.as_str()).unwrap_or("?");
    let n = |k: &str| w.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let mut d = format!("your key binds moved from [[hypr.bind]] to [[bind]] on {at} (backup {backup})");
    if n("now") > 0 {
        d = format!("{} key binds moved from [[hypr.bind]] to [[bind]] now (backup {backup})", n("now"));
    }
    if n("dropped") > 0 {
        d.push_str(&format!("; {} left out: [[bind]] already had their keys", n("dropped")));
    }
    Some((Level::Ok, d))
}

/// The "Unused settings" row from introspect `.config.dead` ([{key, why}]): None when there are none.
pub fn dead_keys_check(dead: &serde_json::Value) -> Option<(Level, String)> {
    let a = dead.as_array().filter(|a| !a.is_empty())?;
    let parts: Vec<String> =
        a.iter().map(|e| format!("{} ({})", e.get("key").and_then(|k| k.as_str()).unwrap_or("?"), e.get("why").and_then(|k| k.as_str()).unwrap_or(""))).collect();
    Some((Level::Warn, format!("luneo.toml sets {} key{} this session ignores: {}", a.len(), if a.len() == 1 { "" } else { "s" }, parts.join("; "))))
}

/// All checks. `daemon`: luneod's introspection when it runs (polkit registration).
pub fn run(daemon: Option<&serde_json::Value>) -> Vec<Check> {
    let mut v = Vec::new();
    let mut push = |id, group, label, what, level, detail: String, package| v.push(Check { id, group, label, what, level, detail, package });
    let ok = |b: bool| if b { Level::Ok } else { Level::Missing };
    let opt = |b: bool| if b { Level::Ok } else { Level::Optional };

    // Core.
    let session = Session::from_env(|k| std::env::var(k).ok(), hyprland_instance());
    let hypr = session == Session::Hyprland;
    let installed = has("Hyprland");
    let (level, detail) = session_check(&session, installed);
    // The package only when it is missing (in Plasma "install hyprland" would be no help).
    push("hyprland", "Core", "Session", "the compositor luneo runs on (Hyprland or luneo-wm)", level, detail, (!installed).then_some("hyprland"));
    if let Some(ver) = hyprland_version() {
        let new_enough = version_at_least(&ver, (0, 55));
        push("hyprland-version", "Core", "Hyprland version", "luneo needs the Lua config (0.55 or newer)", ok(new_enough), ver, Some("hyprland"));
    }
    let enabled = unit(&["is-enabled", "luneod.service"]);
    let active = unit(&["is-active", "luneod.service"]);
    let dev = unit(&["is-active", "luneod-dev.service"]) == "active";
    push(
        "luneod",
        "Core",
        "luneod service",
        "starts luneo with the Hyprland session",
        if enabled == "enabled" || dev { Level::Ok } else { Level::Missing },
        if dev { "luneod-dev runs (development)".into() } else if enabled == "enabled" { format!("enabled, {active}") } else { "not enabled: systemctl --user enable --now luneod".into() },
        None,
    );
    // Why luneod isn't there (B-132: doctor said nothing when it mattered most).
    if daemon.is_none() && (hypr || session == Session::LuneoWm) && !dev && enabled == "enabled" {
        let why = crate::spawn::command("journalctl")
            .args(["--user", "-u", "luneod.service", "-n", "30", "-o", "cat", "--no-pager"])
            .stderr(Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with("luneod: ")).last().unwrap_or("").to_string())
            .unwrap_or_default();
        let why = if why.is_empty() { "no message; see journalctl --user -u luneod".to_string() } else { why };
        push("luneod-running", "Core", "luneod running", "panel, binds, background", Level::Missing, why, None);
    }
    let icd = std::fs::read_dir("/usr/share/vulkan/icd.d").map(|d| d.flatten().any(|e| !e.file_name().to_string_lossy().contains("lvp"))).unwrap_or(false);
    let lvp_only = !icd && std::fs::read_dir("/usr/share/vulkan/icd.d").is_ok_and(|mut d| d.next().is_some());
    // Software Vulkan works through the wl_shm fallback (B-134), only slower.
    let vk_level = if icd { Level::Ok } else if lvp_only { Level::Warn } else { Level::Missing };
    push("vulkan", "Core", "Vulkan driver", "luneo draws with the GPU", vk_level, if icd { "found".into() } else if lvp_only { "only software Vulkan (lavapipe): luneo works, but draws on the CPU; a GPU driver (vulkan-radeon, vulkan-intel or nvidia-utils) is much faster".into() } else { "no Vulkan driver (vulkan-radeon, vulkan-intel or nvidia-utils; vulkan-swrast for software rendering)".into() }, None);
    // The path luneod chose (B-134): dmabuf on the GPU is the fast one.
    if let Some(r) = daemon.and_then(|d| d.get("render")).filter(|r| r.is_object()) {
        let s = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("?");
        let dmabuf = s("present") == "dmabuf";
        let sync = if !dmabuf { "copies each frame into shared memory" } else if r["sync"] == true { "explicit sync" } else { "implicit sync" };
        let mut detail = format!("{} on {}{}, {sync}", s("present"), s("device"), if r["software"] == true { " (software)" } else { "" });
        if let Some(why) = r.get("reason").and_then(|v| v.as_str()) {
            detail.push_str(&format!("; no dmabuf: {why}"));
        }
        push("render-path", "Core", "Render path", "how luneod's frames reach the compositor", if dmabuf { Level::Ok } else { Level::Warn }, detail, None);
    }
    // W8: luneo-wm's own config sections, taken over from [hypr] at luneod's start. An older
    // luneod (a rollback) rejects the whole file because of them.
    if let Some(hint) = daemon.and_then(|d| d.pointer("/config/error")).and_then(|e| e.as_str()).and_then(wm_rollback_hint) {
        push("wmconf-rollback", "Core", "Config for luneo-wm", "monitors, input, look and window rules of the luneo-wm session", Level::Warn, hint, None);
    }
    if let Some(w) = daemon.and_then(|d| d.get("wmconf")).filter(|w| w.is_object()) {
        let (level, detail) = wmconf_check(w);
        push("wmconf", "Core", "Config for luneo-wm", "monitors, input, look and window rules of the luneo-wm session", level, detail, None);
    }
    if let Some((level, detail)) = daemon.and_then(|d| d.pointer("/wmconf/w9")).and_then(binds_check) {
        push("wmconf-binds", "Core", "Key binds", "your own key binds ([[bind]] in luneo.toml)", level, detail, None);
    }
    if let Some((level, detail)) = daemon.and_then(|d| d.pointer("/config/dead")).and_then(dead_keys_check) {
        push("config-dead", "Core", "Unused settings", "settings this session ignores", level, detail, None);
    }
    // Binds of Hyprland dispatchers luneo-wm can't run (no luneo_wm_v1 request): said, not dropped silently.
    if let Some(d) = daemon.and_then(|d| d.pointer("/wm/binds_dropped")).and_then(|v| v.as_array()).filter(|a| !a.is_empty()) {
        let names: Vec<&str> = d.iter().filter_map(|x| x.as_str()).collect();
        let detail = format!("{} binds do nothing on luneo-wm (no counterpart yet): {}", names.len(), names.join(", "));
        push("wm-binds", "Core", "Binds on luneo-wm", "Hyprland key bindings luneo-wm runs", Level::Warn, detail, None);
    }
    // Super+Return opens xdg-terminal-exec or the first terminal luneo knows.
    let term = ["xdg-terminal-exec", "kitty", "foot", "ghostty", "alacritty", "wezterm", "konsole", "gnome-terminal", "xterm"].into_iter().find(|t| has(t));
    push("terminal", "Core", "Terminal", "Super+Return and luneo's terminal actions", ok(term.is_some()), term.map_or("none installed".into(), |t| t.to_string()), Some("kitty"));
    // Fonts the themes name (cosmic-text finds them through fontconfig's directories).
    let font = |prefix: &str| font_file(prefix);
    let adw = font("AdwaitaSans-");
    push("font-adwaita", "Core", "Adwaita Sans", "text of the panel, toasts and lock screen", ok(adw), if adw { "found".into() } else { "missing: other fonts stand in, text looks off".into() }, Some("adwaita-fonts"));
    let jb = font("JetBrainsMonoNerdFont");
    push("font-jetbrains", "Core", "JetBrainsMono Nerd Font", "icons and the monospace theme", ok(jb), if jb { "found".into() } else { "missing: icons show as boxes".into() }, Some("ttf-jetbrains-mono-nerd"));
    let pam = Path::new("/etc/pam.d/luneo").is_file();
    push("pam", "Core", "PAM service", "the lock screen and polkit dialog check your password", ok(pam), if pam { "/etc/pam.d/luneo".into() } else { "missing: sudo install -m644 pam/luneo /etc/pam.d/luneo (the package installs it)".into() }, None);
    match daemon.and_then(|d| d.pointer("/polkit")) {
        Some(p) if p["enabled"] != false => {
            let reg = p["registered"] == true;
            let err = p.get("error").and_then(|e| e.as_str()).unwrap_or("another agent may hold the session");
            push("polkit-agent", "Core", "Polkit agent", "password dialogs for system changes", if reg { Level::Ok } else { Level::Warn }, if reg { "luneod is the agent".into() } else if p["outside_session"] == true { format!("{err}: system password prompts use another agent; start luneod with systemctl --user start luneod") } else { format!("not registered: {err}") }, None);
        }
        _ => {}
    }

    // The luneo session's files (W8): only where luneo-wm is installed.
    // Optional until the luneo session runs or ran (its journal): a Hyprland-only user isn't told it's missing.
    let wm_used = || {
        session == Session::LuneoWm
            || crate::spawn::command("journalctl")
                .args(["--user", "-u", "luneo-wm.service", "-n", "1", "-q", "-o", "cat", "--no-pager"])
                .stderr(Stdio::null())
                .output()
                .is_ok_and(|o| !o.stdout.is_empty())
    };
    for r in session::checks(&session::Dirs::from_env(), has("luneo-wm"), wm_used) {
        push(r.id, "luneo session", r.label, r.what, r.level, r.detail, None);
    }

    // System services (system bus).
    let names = system_names();
    let bus = |n: &str| names.iter().any(|x| x == n);
    push("upower", "System services", "UPower", "battery and power source", ok(bus("org.freedesktop.UPower")), String::new(), Some("upower"));
    push("udisks2", "System services", "UDisks2", "mount USB sticks and SD cards", opt(bus("org.freedesktop.UDisks2")), String::new(), Some("udisks2"));
    push("power-profiles", "System services", "Power profiles", "profile per power source", opt(bus("org.freedesktop.UPower.PowerProfiles") || bus("net.hadess.PowerProfiles")), String::new(), Some("power-profiles-daemon"));
    push("networkmanager", "System services", "NetworkManager", "network mode, Wi-Fi, wired check", opt(bus("org.freedesktop.NetworkManager")), String::new(), Some("networkmanager"));
    push("bluez", "System services", "BlueZ", "Bluetooth mode", opt(bus("org.bluez")), String::new(), Some("bluez"));
    push("fprintd", "System services", "fprintd", "fingerprint in the lock screen and polkit dialog", opt(bus("net.reactivated.Fprint")), String::new(), Some("fprintd"));

    // Programs.
    push("systemd-run", "Programs", "systemd-run", "each app in its own scope", ok(has("systemd-run")), String::new(), None);
    push("gsettings", "Programs", "gsettings", "GTK apps follow luneo's theme", opt(has("gsettings")), String::new(), Some("glib2"));
    push("tesseract", "Programs", "Tesseract", "text recognition in captures", opt(has("tesseract")), String::new(), Some("tesseract"));
    if has("tesseract") {
        let langs = crate::spawn::command("tesseract").arg("--list-langs").stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
        let eng = langs.lines().any(|l| l.trim() == "eng");
        push("tesseract-eng", "Programs", "Tesseract English", "OCR language data", opt(eng), String::new(), Some("tesseract-data-eng"));
    }
    push("ffmpeg", "Programs", "ffmpeg", "recordings on GPUs without Vulkan Video, GIF / Small MP4 conversion", opt(has("ffmpeg")), String::new(), Some("ffmpeg"));
    push("mpv", "Programs", "mpv", "music mode playback", opt(has("mpv")), String::new(), Some("mpv"));
    let mpris = Path::new("/etc/mpv/scripts/mpris.so").exists() || Path::new("/usr/lib/mpv-mpris/mpris.so").exists();
    push("mpv-mpris", "Programs", "mpv-mpris", "music in the media row, media keys", opt(mpris), String::new(), Some("mpv-mpris"));
    push("yt-dlp", "Programs", "yt-dlp", "music mode search", opt(has("yt-dlp")), String::new(), Some("yt-dlp"));
    if has("pacman") {
        push("checkupdates", "Programs", "checkupdates", "Setup → System updates lists waiting updates", opt(has("checkupdates")), String::new(), Some("pacman-contrib"));
        if has("checkupdates") {
            // pacman-contrib lists it as the optdepend "for checkupdates" (1.13).
            push("fakeroot", "Programs", "fakeroot", "checkupdates syncs its database copy with it", opt(has("fakeroot")), String::new(), Some("fakeroot"));
        }
    }
    push("pdftoppm", "Programs", "poppler", "PDFs in the chats media viewer", opt(has("pdftoppm") && has("pdfinfo")), String::new(), Some("poppler"));
    push("claude", "Programs", "Claude Code", "the panel AI and agents", opt(has("claude")), if has("claude") { String::new() } else { "see claude.ai/code".into() }, None);
    if has("claude") {
        let (level, detail) = match crate::claude::mcp_command() {
            Some(c) if Path::new(&c).is_file() => (Level::Ok, c),
            Some(c) => (Level::Warn, format!("{c} is gone: register again (Setup → System)")),
            None => (Level::Optional, "not registered: Setup → System, or claude mcp add -s user luneo -- luneo mcp".into()),
        };
        push("mcp", "Programs", "luneo in Claude Code", "your Claude Code sessions can use luneo's tools", level, detail, None);
    }

    // Dictation (B-061): the speech-to-text service on the NPU.
    let npu = Path::new("/dev/accel/accel0").exists();
    if npu || has("flm") {
        push("fastflowlm", "Dictation", "FastFlowLM", "speech to text on the NPU for dictation", opt(has("flm")), if has("flm") { String::new() } else { "pacman -S fastflowlm, then flm pull whisper-v3:turbo".into() }, Some("fastflowlm"));
    }
    if has("flm") {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        let model = std::fs::read_dir(home.join(".config/flm/models"))
            .is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().to_lowercase().contains("whisper")));
        push("stt-model", "Dictation", "Whisper model", "the speech model FastFlowLM runs", ok(model), if model { String::new() } else { "flm pull whisper-v3:turbo".into() }, None);
        let active = unit(&["is-active", "luneo-stt.service"]) == "active";
        let memlock = std::fs::read_to_string("/proc/self/limits")
            .ok()
            .and_then(|l| l.lines().find(|l| l.starts_with("Max locked memory")).map(|l| l.split_whitespace().nth(4).unwrap_or("").to_string()))
            .unwrap_or_default();
        let detail = if active {
            String::new()
        } else if memlock != "unlimited" {
            "needs unlimited locked memory: memlock lines in /etc/security/limits.d and DefaultLimitMEMLOCK=infinity in /etc/systemd/system.conf.d, then log in again; afterwards systemctl --user enable --now luneo-stt".into()
        } else {
            "systemctl --user enable --now luneo-stt".into()
        };
        push("luneo-stt", "Dictation", "Speech service", "luneo-stt.service answers dictation requests", ok(active), detail, None);
    }

    // Root helpers.
    let net = crate::helper("net-reset").is_file() && crate::polkit_action("org.luneo.net-reset").is_some();
    push("net-reset", "Root helpers", "Network adapter reset", "unstick a hung USB network adapter", opt(net), if net { String::new() } else { "comes with the package (or sudo scripts/install-net-helper.sh)".into() }, None);
    if std::fs::read_dir("/sys/class/power_supply").is_ok_and(|d| d.flatten().any(|e| e.path().join("charge_control_end_threshold").is_file())) {
        let bat = crate::helper("battery-threshold").is_file() && crate::polkit_action("org.luneo.battery-threshold").is_some();
        push("battery-threshold", "Root helpers", "Battery charge limit", "set where charging stops (Setup → Battery)", opt(bat), if bat { String::new() } else { "comes with the package (or sudo scripts/install-battery-helper.sh)".into() }, None);
    }
    if std::fs::read_to_string("/sys/power/state").is_ok_and(|s| s.split_whitespace().any(|w| w == "disk")) {
        let sd = crate::helper("sleep-delay").is_file() && crate::polkit_action("org.luneo.sleep-delay").is_some();
        push("sleep-delay", "Root helpers", "Hibernate after suspend", "how long suspend lasts before it hibernates (Setup → Idle)", opt(sd), if sd { String::new() } else { "comes with the package (or sudo scripts/install-sleep-helper.sh)".into() }, None);
    }
    if has("tailscale") {
        let sock = Path::new("/run/tailscale/tailscaled.sock");
        let up = sock.exists();
        push("tailscaled", "Services", "Tailscale daemon", "Tailscale on/off from the panel (network mode)", opt(up), if up { String::new() } else { "sudo systemctl enable --now tailscaled".into() }, None);
        if up {
            let me = std::env::var("USER").unwrap_or_default();
            let op = tailscale_operator(sock);
            let ok = !me.is_empty() && op.as_deref() == Some(me.as_str());
            push("tailscale-operator", "Services", "Tailscale operator", "luneo may start and stop Tailscale without sudo", opt(ok), if ok { String::new() } else { "sudo tailscale set --operator=$USER".into() }, None);
        }
    }
    let chromium = ["google-chrome-stable", "chromium", "brave", "microsoft-edge-stable"].iter().any(|b| has(b));
    if chromium {
        let browser = crate::helper("browser-color").is_file() && (crate::polkit_action("org.luneo.browser-color").is_some() || Path::new("/etc/sudoers.d/luneo-browser-color").exists());
        // Installed but off (B-132 N5: the root helper never runs unasked): say how to turn it on.
        let off = browser_off(daemon);
        let detail = if !browser {
            "comes with the package (or sudo scripts/install-browser-helper.sh)".into()
        } else if off {
            "installed, off: luneo set theme.browser true (runs the root helper on each theme change)".into()
        } else {
            String::new()
        };
        push("browser-color", "Root helpers", "Browser colour", "Chrome follows luneo's theme colour", opt(browser && !off), detail, None);
    }

    // Secrets (B-120 API keys, B-116 WhatsApp store key): report only.
    let (level, detail) = keyring_state();
    push("keyring", "Secrets", "Keyring (Secret Service)", "AI provider keys and the key of the WhatsApp store", level, detail, Some("gnome-keyring"));
    if Path::new("/etc/pam.d/greetd").is_file() && has("gnome-keyring-daemon") {
        let pam = std::fs::read_to_string("/etc/pam.d/greetd").is_ok_and(|t| t.lines().any(|l| !l.trim_start().starts_with('#') && l.contains("pam_gnome_keyring.so")));
        push("keyring-pam", "Secrets", "Keyring unlocked at login", "the keyring opens with your login password", opt(pam), if pam { "pam_gnome_keyring in /etc/pam.d/greetd".into() } else { "sudo scripts/install-keyring-pam.sh (the keyring password must equal the login password)".into() }, None);
    }
    if let Some(st) = daemon.and_then(|d| d.pointer("/whatsapp")).filter(|w| w["enabled"] == true).and_then(|w| w.get("store")).filter(|s| s.is_object()) {
        let (level, detail) = if st["locked"] == true {
            (Level::Warn, "encrypted, but the keyring is locked or lost the key: WhatsApp waits for it".to_string())
        } else if st["encrypted"] == true {
            (Level::Ok, "encrypted, key in the keyring".to_string())
        } else if st["on_disk"] == true {
            (Level::Warn, format!("not encrypted (keyring {}): encrypted at the next start once a keyring is unlocked", st["keyring"].as_str().unwrap_or("?")))
        } else {
            (Level::Ok, "nothing stored".to_string())
        };
        push("whatsapp-store", "Secrets", "WhatsApp store", "luneo's copy of your chats, encrypted with a key from the keyring", level, detail, None);
    }

    // Programs that take a role luneod plays.
    let procs = running();
    for (bin, role) in RIVALS {
        if procs.iter().any(|p| p == bin) {
            push("rival", "Conflicts", "Second daemon", "only one program can hold this role", Level::Warn, format!("{bin} runs and wants the {role}: remove it from your autostart"), None);
        }
    }
    v
}

/// The Secret Service on the session bus: running (never activated by this check), its default keyring and
/// whether that is unlocked.
fn keyring_state() -> (Level, String) {
    let busctl = |args: &[&str]| {
        crate::spawn::command("busctl").arg("--user").args(args).stderr(Stdio::null()).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    // `list` shows running names with their pid and activatable ones with "-" (no activation).
    let list = busctl(&["--no-legend", "--no-pager", "list"]).unwrap_or_default();
    let row = list.lines().find(|l| l.split_whitespace().next() == Some("org.freedesktop.secrets"));
    let running = row.is_some_and(|l| l.split_whitespace().nth(1).is_some_and(|p| p != "-"));
    if !running {
        let how = if row.is_some() { "installed, not running yet (starts on first use; unlocked only by your login)" } else { "none: install gnome-keyring (or KeePassXC, oo7); API keys and the WhatsApp store key need one" };
        return (Level::Optional, how.into());
    }
    match busctl(&["get-property", "org.freedesktop.secrets", "/org/freedesktop/secrets/aliases/default", "org.freedesktop.Secret.Collection", "Locked"]) {
        Some(v) if v == "b false" => (Level::Ok, "running, default keyring unlocked".into()),
        Some(_) => (Level::Warn, "running, default keyring locked: unlock it (or log in with pam_gnome_keyring)".into()),
        None => (Level::Warn, "running, but no default keyring".into()),
    }
}

/// The operator user from tailscaled's prefs (local API on its socket), if it answers.
fn tailscale_operator(sock: &Path) -> Option<String> {
    use std::io::{Read, Write};
    let mut s = std::os::unix::net::UnixStream::connect(sock).ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(2))).ok();
    s.write_all(b"GET /localapi/v0/prefs HTTP/1.0\r\nHost: local-tailscaled.sock\r\nSec-Tailscale: localapi\r\n\r\n").ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let body = out.split_once("\r\n\r\n")?.1;
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("OperatorUser")?.as_str().filter(|u| !u.is_empty()).map(str::to_string)
}

/// Missing or optional packages of `checks`, for one `pacman -S`.
pub fn packages(checks: &[Check], with_optional: bool) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = checks
        .iter()
        .filter(|c| c.level == Level::Missing || (with_optional && c.level == Level::Optional))
        .filter_map(|c| c.package)
        .collect();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wmconf_row() {
        let w = serde_json::json!({ "migrated": ["output eDP-1", "look.gap"], "now": [], "backup": "/home/user/.config/luneo/luneo.toml.pre-w8",
            "done_at": "2026-12-14 00:20", "skipped": [{ "item": "window_rule a", "reason": "no match" }], "notes": ["look.gap: one gap"], "error": null });
        let (l, d) = wmconf_check(&w);
        assert_eq!(l, Level::Ok);
        assert_eq!(d, "2 settings taken over from [hypr] on 2026-12-14 00:20; to redo it: delete /home/user/.config/luneo/luneo.toml.pre-w8 and restart luneod. not taken over: window_rule a (no match). look.gap: one gap");
        let toml = "luneo.toml: TOML parse error at line 9, column 1\n  |\n9 | gaps = 3\n  | ^^^^\nunknown field `gaps`\n";
        assert_eq!(wmconf_check(&serde_json::json!({ "error": toml })).1, "[hypr] not taken over: luneo.toml: TOML parse error at line 9, column 1: unknown field `gaps`");
        let (l, d) = wmconf_check(&serde_json::json!({ "error": "bad" }));
        assert_eq!((l, d.as_str()), (Level::Warn, "[hypr] not taken over: bad"));
        assert_eq!(wmconf_check(&serde_json::json!({})).1, "nothing to take over from [hypr]");
        let (l, d) = wmconf_check(&serde_json::json!({ "missing": true, "backup": "/home/user/.config/luneo/luneo.toml.pre-w8", "migrated": ["x"] }));
        assert_eq!((l, d.as_str()), (Level::Warn, "luneo-wm settings missing; to take them over again: delete /home/user/.config/luneo/luneo.toml.pre-w8 and restart luneod"));
        assert!(wm_rollback_hint("TOML parse error at line 80, column 1\nunknown field `look`, expected one of `theme`, `hypr`").unwrap().contains("luneo.toml.pre-w8"));
        assert!(wm_rollback_hint("unknown field `bogus`").is_none());
    }

    #[test]
    fn binds_and_dead_rows() {
        assert!(binds_check(&serde_json::json!({ "now": 0, "dropped": 0, "done_at": null, "backup": null, "error": null })).is_none());
        let (l, d) = binds_check(&serde_json::json!({ "now": 2, "dropped": 1, "done_at": "2026-12-14 12:00", "backup": "/home/user/.config/luneo/luneo.toml.pre-w9" })).unwrap();
        assert_eq!(l, Level::Ok);
        assert_eq!(d, "2 key binds moved from [[hypr.bind]] to [[bind]] now (backup /home/user/.config/luneo/luneo.toml.pre-w9); 1 left out: [[bind]] already had their keys");
        let (l, d) = binds_check(&serde_json::json!({ "now": 0, "done_at": "2026-12-14 12:00", "backup": "/b" })).unwrap();
        assert_eq!((l, d.as_str()), (Level::Ok, "your key binds moved from [[hypr.bind]] to [[bind]] on 2026-12-14 12:00 (backup /b)"));
        assert_eq!(binds_check(&serde_json::json!({ "error": "bad\nthing" })).unwrap().0, Level::Warn);
        assert!(dead_keys_check(&serde_json::json!([])).is_none());
        let (l, d) = dead_keys_check(&serde_json::json!([{ "key": "desktop.lid_alone", "why": "logind" }])).unwrap();
        assert_eq!((l, d.as_str()), (Level::Warn, "luneo.toml sets 1 key this session ignores: desktop.lid_alone (logind)"));
    }

    #[test]
    fn hyprland_versions() {
        assert!(version_at_least("0.57.2", (0, 55)));
        assert!(version_at_least("0.55.0", (0, 55)));
        assert!(!version_at_least("0.54.3", (0, 55)));
        assert!(version_at_least("1.0.0", (0, 55)));
    }

    #[test]
    fn sessions() {
        let env = |pairs: &'static [(&'static str, &'static str)], hypr_runs: bool| {
            Session::from_env(move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()), hypr_runs)
        };
        assert_eq!(env(&[("HYPRLAND_INSTANCE_SIGNATURE", "x"), ("WAYLAND_DISPLAY", "wayland-1")], true), Session::Hyprland);
        // luneo-wm wins even when a nested Hyprland signature leaks in.
        assert_eq!(env(&[("LUNEO_WM", "1"), ("HYPRLAND_INSTANCE_SIGNATURE", "x")], false), Session::LuneoWm);
        let kde = env(&[("WAYLAND_DISPLAY", "wayland-0"), ("XDG_CURRENT_DESKTOP", "KDE")], false);
        assert_eq!(kde, Session::Other("KDE".into()));
        // ssh -X while the user's Hyprland runs at the desk: no complaint.
        assert_eq!(env(&[("DISPLAY", "localhost:10.0")], true), Session::HyprlandElsewhere);
        assert_eq!(env(&[("XDG_CURRENT_DESKTOP", "KDE")], true), Session::HyprlandElsewhere);
        // A display without a named desktop, or a TTY: unclear, only a warning.
        assert_eq!(env(&[("DISPLAY", "localhost:10.0")], false), Session::Unknown);
        assert_eq!(env(&[], false), Session::Unknown);
        assert_eq!(env(&[("XDG_CURRENT_DESKTOP", "Hyprland")], false), Session::Unknown);
        let (level, detail) = session_check(&kde, true);
        assert_eq!(level, Level::Missing);
        assert!(detail.contains("not in the luneo/Hyprland session (this is KDE)"), "{detail}");
        assert_eq!(session_check(&Session::Unknown, true).0, Level::Warn);
        assert_eq!(session_check(&Session::HyprlandElsewhere, true).0, Level::Ok);
        assert_eq!(session_check(&Session::LuneoWm, false).0, Level::Ok);
        assert_eq!(session_check(&Session::Other("KDE".into()), false).1, "Hyprland is not installed");
    }

    #[test]
    fn runs_and_lists_packages() {
        let c = run(None);
        assert!(c.iter().any(|c| c.id == "upower"));
        let mut fake = c.clone();
        fake.push(Check { id: "x", group: "g", label: "l", what: "w", level: Level::Optional, detail: String::new(), package: Some("pkg-x") });
        assert!(packages(&fake, true).contains(&"pkg-x"));
        assert!(!packages(&fake, false).contains(&"pkg-x"));
    }
}

/// A font file whose name starts with `prefix` in the system or user font directories.
fn font_file(prefix: &str) -> bool {
    fn walk(dir: &Path, prefix: &str, depth: u8) -> bool {
        let Ok(rd) = std::fs::read_dir(dir) else { return false };
        rd.flatten().any(|e| {
            let p = e.path();
            if p.is_dir() { depth > 0 && walk(&p, prefix, depth - 1) } else { e.file_name().to_string_lossy().starts_with(prefix) }
        })
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    let data = std::env::var_os("XDG_DATA_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    [Path::new("/usr/share/fonts").to_path_buf(), data.join("fonts"), home.join(".fonts")].iter().any(|d| walk(d, prefix, 3))
}
