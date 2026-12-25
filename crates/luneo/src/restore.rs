//! `luneo uninstall`: takes luneo out of this desktop.
//!
//! Undoes what luneo changed outside its own files (docs/system-requirements.md): luneod stopped
//! and disabled, the app theme includes/links removed from terminal, btop and Neovim configs, the
//! GTK settings luneo found before its first theme, toolkit accessibility (agents) and luneo's hook
//! and status line in Claude Code's settings. Root parts (helpers, polkit actions, the PAM file)
//! are listed with how to remove them. Binaries, luneo.toml, luneo's state and the backups stay.
//! Works from a TTY. Edited files are saved first as `<file>.luneo-restore-<time>`.
//! (The Hyprland half — loader, shader copy, reload — went with W9-2: luneo 0.2 stopped writing them.)

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Rendered app theme files (M8d); includes, imports and links pointing here are luneo's.
const APPTHEME_DIR: &str = "/luneo/theme/";
/// The comment Setup → System check writes above an include line (setup_system.rs).
const INCLUDE_COMMENT: &str = "# luneo's colours (luneo uninstall removes this line)";
/// The same above the `@import` in gtk-{3,4}.0/gtk.css (luneod's `apptheme::GTK_CSS_COMMENT`).
const CSS_INCLUDE_COMMENT: &str = "/* luneo's colours (luneo uninstall removes this line) */";
/// The line above each key luneod sets in gtk-{3,4}.0/settings.ini (apptheme/gtkini.rs `MARKER`).
const INI_MARKER: &str = "# luneo's colours (luneo uninstall removes this line)";
/// GTK keys luneo sets on a theme switch (apptheme.rs); their values before the first one are
/// kept as `gtk_orig` in apptheme.json.
pub const GTK_KEYS: [&str; 3] = ["color-scheme", "gtk-theme", "accent-color"];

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

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"))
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

/// `text` without the lines below `INI_MARKER` (and the markers).
fn drop_marked(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut skip = false;
    for line in text.split_inclusive('\n') {
        if line.trim() == INI_MARKER {
            skip = true;
        } else if std::mem::take(&mut skip) {
        } else {
            out.push_str(line);
        }
    }
    out
}

/// `text` without luneo's theme include: whole include lines (`include …`, `include=…`,
/// `config-file = …`, `import …`) that name luneo's theme dir go; inside a TOML import array only
/// luneo's entry goes. None when nothing points there.
pub fn drop_theme_include(text: &str) -> Option<String> {
    if !text.contains(APPTHEME_DIR) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        if line.trim() == INCLUDE_COMMENT || line.trim() == CSS_INCLUDE_COMMENT {
            continue;
        }
        if !line.contains(APPTHEME_DIR) {
            out.push_str(line);
            continue;
        }
        let t = line.trim_start();
        if let (Some(a), Some(b)) = (line.find('['), line.rfind(']'))
            && a < b
            && t.starts_with("import")
        {
            let items: Vec<&str> = line[a + 1..b].split(',').map(str::trim).filter(|s| !s.is_empty() && !s.contains(APPTHEME_DIR)).collect();
            out.push_str(&line[..a + 1]);
            out.push_str(&items.join(", "));
            out.push_str(&line[b..]);
            continue;
        }
        let whole = ["include", "config-file", "import", "@import", "source", "\"", "'"].iter().any(|k| t.starts_with(k));
        if !whole {
            out.push_str(line);
        }
    }
    Some(out)
}

/// gsettings value as `gsettings get` prints it (`'prefer-dark'`) → the bare value.
fn unquote(v: &str) -> &str {
    v.trim().trim_matches('\'')
}

/// Root parts installed for luneo (package or scripts/): notes on how to remove them.
fn root_notes(notes: &mut Vec<String>) {
    let packaged = Command::new("pacman").args(["-Qqo", "/usr/bin/luneod"]).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if packaged {
        notes.push("installed as a package: `sudo pacman -R luneo` then removes the binaries, root helpers, polkit actions and the PAM file".into());
        return;
    }
    let local = Path::new("/usr/local/lib/luneo");
    if local.join("net-reset").exists() {
        notes.push("network reset helper stays: `sudo scripts/install-net-helper.sh --remove`".into());
    }
    if local.join("browser-color").exists() {
        notes.push("browser colour helper stays: `sudo scripts/install-browser-helper.sh --remove`".into());
    }
    if Path::new("/etc/pam.d/luneo").exists() {
        notes.push("the lock screen's PAM file stays: `sudo rm /etc/pam.d/luneo`".into());
    }
    notes.push("binaries in ~/.local/bin (luneod, luneo, luneo-lock, luneo-rec, luneo-edit) and ~/.local/share/luneo stay".into());
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    if home.join(".local/bin/luneo-wm").exists() {
        notes.push("the luneo session (luneo-wm, its user units, the login entry) stays: `scripts/install-user.sh --uninstall-wm` removes it and prints the sudo lines".into());
    }
}

/// The services of the features (`service` in apps/*/app.toml): they outlive luneod.
const APP_SERVICES: [&str; 8] = ["luneo-wa", "luneo-ear", "luneo-lookout", "luneo-pod", "luneo-tunes", "luneo-mind", "luneo-stream", "luneo-remind"];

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
                let r = systemctl_user(&["disable", "--now", "luneod.service"]);
                // The apps' services too (they outlive luneod).
                for s in APP_SERVICES {
                    let _ = systemctl_user(&["stop", &format!("{s}.service")]);
                }
                r
            }),
        });
        notes.push("the panel, lock screen, idle, notifications and polkit dialog came from luneod: the luneo session needs it, pick another session at login".into());
    }

    // App theming (M8d, B-088): include lines and imports of luneo's rendered files.
    for name in ["kitty/kitty.conf", "foot/foot.ini", "alacritty/alacritty.toml", "ghostty/config", "gtk-3.0/gtk.css", "gtk-4.0/gtk.css"] {
        let file = cfg.join(name);
        let Ok(cur) = std::fs::read_to_string(&file) else { continue };
        let Some(text) = drop_theme_include(&cur) else { continue };
        let ts = ts.clone();
        steps.push(Step {
            what: format!("{}: remove luneo's theme include", file.display()),
            run: Box::new(move || write_with_backup(&file, &text, &ts)),
        });
    }
    // GTK settings.ini (theme for X11 GTK apps): the file from before luneo, else without
    // luneo's marked keys.
    for name in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
        let file = cfg.join(name);
        let Ok(cur) = std::fs::read_to_string(&file) else { continue };
        if !cur.lines().any(|l| l.trim() == INI_MARKER) {
            continue;
        }
        let (what, text) = match oldest_backup(&file).and_then(|b| std::fs::read_to_string(&b).ok().map(|t| (b, t))) {
            Some((b, t)) => (format!("{}: back to {}", file.display(), b.display()), t),
            None => (format!("{}: remove luneo's GTK theme keys", file.display()), drop_marked(&cur)),
        };
        let ts = ts.clone();
        steps.push(Step { what, run: Box::new(move || write_with_backup(&file, &text, &ts)) });
    }
    // Web links through luneo (luneod's browser/links.rs): http/https back to the text/html browser.
    let list = cfg.join("mimeapps.list");
    if let Ok(cur) = std::fs::read_to_string(&list)
        && cur.lines().any(|l| l.trim().ends_with("=luneo-links.desktop"))
    {
        let browser = cur
            .lines()
            .find_map(|l| l.trim().strip_prefix("text/html="))
            .map(|v| v.split(';').next().unwrap_or_default().trim().to_string())
            .filter(|b| !b.is_empty() && b != "luneo-links.desktop");
        let mut text: String = cur
            .lines()
            .filter_map(|l| match l.trim().split_once('=') {
                Some((k, "luneo-links.desktop")) => browser.as_ref().map(|b| format!("{k}={b}")),
                _ => Some(l.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        let what = format!("{}: web links back to {}", list.display(), browser.as_deref().unwrap_or("the system default"));
        let ts = ts.clone();
        steps.push(Step { what, run: Box::new(move || write_with_backup(&list, &text, &ts)) });
    }
    let entry = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share")).join("applications/luneo-links.desktop");
    if entry.is_file() {
        steps.push(Step {
            what: format!("remove {}", entry.display()),
            run: Box::new(move || std::fs::remove_file(&entry).map_err(|e| format!("{}: {e}", entry.display()))),
        });
    }
    for name in ["btop/themes/current.theme", "nvim/lua/plugins/theme.lua"] {
        let file = cfg.join(name);
        let Ok(cur) = std::fs::read_link(&file) else { continue };
        if !cur.to_string_lossy().contains(APPTHEME_DIR) {
            continue;
        }
        let back = oldest_backup(&file).and_then(|b| std::fs::read_link(b).ok());
        steps.push(Step {
            what: match &back {
                Some(t) => format!("{}: link back to {}", file.display(), t.display()),
                None => format!("{}: remove the link to luneo's theme", file.display()),
            },
            run: Box::new(move || {
                std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
                match &back {
                    Some(t) => std::os::unix::fs::symlink(t, &file).map_err(|e| format!("{}: {e}", file.display())),
                    None => Ok(()),
                }
            }),
        });
    }
    // GTK settings from before luneo's first theme.
    let applied: serde_json::Value =
        std::fs::read_to_string(state_dir().join("luneo/apptheme.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    match applied.get("gtk_orig").and_then(|v| v.as_str()) {
        Some(orig) => {
            let vals: Vec<String> = orig.split('|').map(|s| unquote(s).to_string()).collect();
            if vals.len() == GTK_KEYS.len() {
                steps.push(Step {
                    what: format!("GTK settings back to {}", vals.join(", ")),
                    run: Box::new(move || {
                        for (k, v) in GTK_KEYS.iter().zip(&vals) {
                            quiet(Command::new("gsettings").args(["set", "org.gnome.desktop.interface", k, v]))?;
                        }
                        Ok(())
                    }),
                });
            }
        }
        None if applied.get("gtk").is_some() => notes.push("GTK colour scheme/theme/accent stay as luneo's theme left them (values from before weren't kept)".into()),
        None => {}
    }
    // Agent accessibility (M8h): toolkit accessibility, only if luneod switched it on.
    let marker = state_dir().join("luneo/a11y-enabled");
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
    if let Some(step) = claude_step() {
        steps.push(step);
    }
    if let Some(cmd) = claude::mcp_command() {
        steps.push(Step {
            what: format!("remove the MCP server luneo ({cmd}) from Claude Code"),
            run: Box::new(|| quiet(Command::new("claude").args(["mcp", "remove", "-s", "user", "luneo"]))),
        });
    }
    browser_steps(&mut steps, &mut notes);
    // What luneo kept of you (os-tester 0.7.0 U3): copied texts and images, site icons.
    let clip = state_dir().join("luneo/clipboard");
    if clip.is_dir() {
        steps.push(Step { what: format!("delete the clipboard history ({}: copied texts and images)", clip.display()), run: Box::new(move || remove_dir(&clip)) });
    }
    let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".cache")).join("luneo");
    if cache.is_dir() {
        steps.push(Step { what: format!("delete luneo's cache ({}: site icons, thumbnails)", cache.display()), run: Box::new(move || remove_dir(&cache)) });
    }
    root_notes(&mut notes);
    (steps, notes)
}

fn remove_dir(d: &Path) -> Result<(), String> {
    std::fs::remove_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))
}

/// The browser extension's files in the home and the Native Messaging host files luneod wrote; the
/// extension itself goes with its policy (the package's).
fn browser_steps(steps: &mut Vec<Step>, notes: &mut Vec<String>) {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/share"));
    let ext = data.join("luneo/browser-ext");
    let dev = data.join("luneo/browser");
    let mut files: Vec<PathBuf> = ["google-chrome", "chromium"].iter().map(|b| config_dir().join(b).join("NativeMessagingHosts/dev.luneo.browser.json")).filter(|p| p.is_file()).collect();
    let key = state_dir().join("luneo/browser-ext.pem");
    if key.is_file() {
        files.push(key);
    }
    if !ext.is_dir() && !dev.is_dir() && files.is_empty() {
        return;
    }
    steps.push(Step {
        what: format!("remove the browser extension's files ({}) and its host files", dev.display()),
        run: Box::new(move || {
            for d in [&ext, &dev] {
                if d.is_dir() {
                    remove_dir(d)?;
                }
            }
            for f in &files {
                std::fs::remove_file(f).map_err(|e| format!("{}: {e}", f.display()))?;
            }
            Ok(())
        }),
    });
    notes.push("Chrome and Chromium drop luneo's extension once its policy is gone (with the package; from source: sudo scripts/install-browser-policy.sh --remove)".into());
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

fn size(p: &Path) -> u64 {
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    if !m.is_dir() {
        return m.len();
    }
    std::fs::read_dir(p).map_or(0, |d| d.flatten().map(|e| size(&e.path())).sum())
}

pub fn run(dry_run: bool, yes: bool, delete_data: bool) -> ExitCode {
    let (mut steps, notes) = plan();
    let state = state_dir().join("luneo");
    let mb = size(&state) as f64 / 1e6;
    if delete_data && state.is_dir() {
        let dir = state.clone();
        steps.push(Step {
            what: format!("delete {} ({mb:.0} MB): AI conversations, chats, podcasts, clipboard history, notes, paired devices", state.display()),
            run: Box::new(move || std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())),
        });
    }
    if steps.is_empty() {
        println!("Nothing to undo: luneo changed nothing outside its own files here.");
    } else {
        println!("luneo uninstall will:");
        for (i, s) in steps.iter().enumerate() {
            println!("  {}. {}", i + 1, s.what);
        }
    }
    for n in &notes {
        println!("note: {n}");
    }
    if steps.is_empty() {
        return ExitCode::SUCCESS;
    }
    println!("These stay: {} and the backups beside the files above.", config_dir().join("luneo/luneo.toml").display());
    if !delete_data && state.is_dir() {
        println!("Your data stays too: {} ({mb:.0} MB): AI conversations, chats, podcasts, clipboard history, notes, paired devices.", state.display());
        println!("`luneo uninstall --delete-data` deletes it as well.");
    }
    if dry_run {
        println!("(dry run: nothing changed; afterwards: {})", back_line(source_checkout(std::env::current_exe().ok().as_deref()).as_deref()).trim_start_matches("Done. "));
        return ExitCode::SUCCESS;
    }
    if !yes {
        print!("Proceed? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut a = String::new();
        let _ = std::io::stdin().read_line(&mut a);
        if !matches!(a.trim(), "y" | "Y" | "yes") {
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                println!("Nothing changed.");
            } else {
                println!("Nothing changed: no terminal to ask (pass --yes).");
            }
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
    println!("{}", back_line(source_checkout(std::env::current_exe().ok().as_deref()).as_deref()));
    ExitCode::SUCCESS
}

/// The source checkout this `luneo` was built in (`<repo>/target/<profile>/luneo`), if any.
fn source_checkout(exe: Option<&Path>) -> Option<std::path::PathBuf> {
    exe?.ancestors().skip(1).find(|d| d.join("scripts/install-user.sh").is_file()).map(Path::to_path_buf)
}

/// The last line of an uninstall (B-132 N6): the install script exists only in a source tree.
fn back_line(repo: Option<&Path>) -> String {
    // Without luneod luneo-wm opens its rescue terminal after 20 s (os-tester 0.7.0 U4).
    let out = if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.eq_ignore_ascii_case("luneo")) {
        "\nYou are still in the luneo session: log out now (Super+Shift+Escape) and pick another session; \
without luneod a rescue terminal opens here in 20 seconds."
    } else {
        ""
    };
    let line = match repo {
        Some(r) => format!("Done: you can remove the package now (sudo pacman -R luneo). To keep luneo instead: `systemctl --user enable --now luneod` (or {}).", r.join("scripts/install-user.sh").display()),
        None => "Done: you can remove the package now (sudo pacman -R luneo). To keep luneo instead: `systemctl --user enable --now luneod`.".into(),
    };
    format!("{line}{out}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_marked_removes_luneos_ini_keys() {
        let t = format!("[Settings]\ngtk-icon-theme-name=Papirus\n{INI_MARKER}\ngtk-theme-name=Adwaita-dark\n{INI_MARKER}\nx=1\n");
        assert_eq!(drop_marked(&t), "[Settings]\ngtk-icon-theme-name=Papirus\n");
    }

    #[test]
    fn back_line_names_the_script_only_in_a_checkout() {
        assert!(back_line(None).starts_with("Done: you can remove the package now"));
        assert!(back_line(Some(Path::new("/home/user/luneo"))).contains("/home/user/luneo/scripts/install-user.sh"));
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(source_checkout(Some(&repo.join("target/release/luneo"))).is_some());
        assert!(source_checkout(Some(Path::new("/usr/bin/luneo"))).is_none());
    }

    #[test]
    fn theme_includes() {
        let kitty = "font_size 11\ninclude ~/.local/state/luneo/theme/kitty.conf\nplacement_strategy top-left\n";
        assert_eq!(drop_theme_include(kitty).unwrap(), "font_size 11\nplacement_strategy top-left\n");
        let foot = "[main]\ninclude=/home/u/.local/state/luneo/theme/foot.ini\nfont=x\n";
        assert_eq!(drop_theme_include(foot).unwrap(), "[main]\nfont=x\n");
        let ala = "[general]\nimport = [\"~/a.toml\", \"~/.local/state/luneo/theme/alacritty.toml\"]\n";
        assert_eq!(drop_theme_include(ala).unwrap(), "[general]\nimport = [\"~/a.toml\"]\n");
        let added = "font_size 11\n# luneo's colours (luneo uninstall removes this line)\ninclude /s/luneo/theme/kitty.conf\n";
        assert_eq!(drop_theme_include(added).unwrap(), "font_size 11\n");
        let ghostty = "config-file = ~/.local/state/luneo/theme/ghostty.conf\n";
        assert_eq!(drop_theme_include(ghostty).unwrap(), "");
        let css = "/* luneo's colours (luneo uninstall removes this line) */\n@import url(\"file:///s/luneo/theme/gtk/gtk-4.0.css\");\nwindow { }\n";
        assert_eq!(drop_theme_include(css).unwrap(), "window { }\n");
        assert!(drop_theme_include("include other.conf\n").is_none());
        // A line that only mentions the path in a comment-like value stays.
        assert_eq!(drop_theme_include("# see /x/luneo/theme/kitty.conf\n").unwrap(), "# see /x/luneo/theme/kitty.conf\n");
    }

    #[test]
    fn every_apps_service_is_stopped() {
        let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps");
        let mut n = 0;
        for d in std::fs::read_dir(apps).unwrap().flatten() {
            let Ok(t) = std::fs::read_to_string(d.path().join("app.toml")) else { continue };
            let Some(s) = t.lines().find_map(|l| l.strip_prefix("service = ")) else { continue };
            assert!(APP_SERVICES.contains(&s.trim().trim_matches('"')), "{s} is missing");
            n += 1;
        }
        assert_eq!(n, APP_SERVICES.len());
    }

    #[test]
    fn gsettings_values() {
        assert_eq!(unquote("'prefer-dark'"), "prefer-dark");
        assert_eq!(unquote(" default\n"), "default");
    }
}
