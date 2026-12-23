//! App theming (M8d): the applied theme's palette rendered into app config files.
//!
//! Every theme has a palette (`[palette]` in a user theme.toml, built-in for Ember/Lunar/Glass/Wopr):
//! background/foreground shades, accent, selection, cursor, an inactive border and the 16 ANSI
//! colours (`color0`…`color15`, also by name: `red`, `bright_red` …); optional `browser` (Chrome
//! theme colour, default `background`). Templates use
//! `{{ key }}` (`#rrggbb`), `{{ key_strip }}` (`rrggbb`) and `{{ key_rgb }}` (`r, g, b`), plus
//! `{{ theme }}` and `{{ mode }}` (dark/light); no logic.
//!
//! Templates are a file tree: `~/.config/luneo/templates` over `<data dir>/luneo/templates`
//! (first wins per relative path), rendered into `~/.local/state/luneo/theme/` with the same
//! relative path. App configs point there once (include/symlink). `[[template]]` in luneo.toml
//! also writes a template to its own `dest` and runs `reload` after a change.
//!
//! [`sync`] runs whenever a config takes effect (start, reload, theme picked, undo): files are
//! only written when their content changes, and only changed files trigger their reload hook.
//! The palette preview of the theme picker never gets here (it doesn't apply a config).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::app::App;

mod gtkini;
use crate::theme::{Theme, ThemeName};

/// Largest template read.
const MAX_TEMPLATE: u64 = 256 * 1024;
/// Root helper that writes the Chrome theme colour policy (installed by the author with sudo).
/// Root helper for the browser colour (`luneo_proto::helper`).
fn browser_helper() -> std::path::PathBuf {
    luneo_proto::helper("browser-color")
}

pub type Palette = BTreeMap<String, String>;

/// What the last sync did (introspection).
#[derive(Default, Debug, Clone)]
pub struct State {
    pub theme: String,
    pub written: Vec<String>,
    /// Rendered files removed because their template is gone.
    pub removed: Vec<String>,
    pub hooks: Vec<String>,
    pub errors: Vec<String>,
    pub templates: usize,
    pub ms: f64,
    pub gtk: Option<String>,
    pub browser: Option<String>,
}

const EMBER: &[(&str, &str)] = &[
    ("mode", "dark"),
    ("background", "#000000"),
    ("dark_background", "#000000"),
    ("darker_background", "#000000"),
    ("lighter_background", "#1e1e1e"),
    ("foreground", "#bebebe"),
    ("dark_foreground", "#555555"),
    ("light_foreground", "#8a8a8d"),
    ("bright_foreground", "#bebebe"),
    ("muted", "#333333"),
    ("selection", "#2a2a2a"),
    ("selection_foreground", "#bebebe"),
    ("cursor", "#bebebe"),
    ("border_inactive", "#595959aa"),
    ("color0", "#000000"),
    ("color1", "#d35f5f"),
    ("color2", "#ffc107"),
    ("color3", "#b91c1c"),
    ("color4", "#e68e0d"),
    ("color5", "#d35f5f"),
    ("color6", "#bebebe"),
    ("color7", "#bebebe"),
    ("color8", "#333333"),
    ("color9", "#b91c1c"),
    ("color10", "#ffc107"),
    ("color11", "#b90a0a"),
    ("color12", "#f59e0b"),
    ("color13", "#b91c1c"),
    ("color14", "#eaeaea"),
    ("color15", "#bebebe"),
];

const LUNAR: &[(&str, &str)] = &[
    ("mode", "dark"),
    ("background", "#17181b"),
    ("dark_background", "#121316"),
    ("darker_background", "#0e0f11"),
    ("lighter_background", "#1e1f23"),
    ("foreground", "#e6e6e3"),
    ("dark_foreground", "#55585e"),
    ("light_foreground", "#8d8f94"),
    ("bright_foreground", "#f0f0ec"),
    ("muted", "#3b3e44"),
    ("selection", "#2a2c31"),
    ("selection_foreground", "#e6e6e3"),
    ("cursor", "#e6e6e3"),
    ("border_inactive", "#3b3e44aa"),
    ("color0", "#2a2c31"),
    ("color1", "#d47766"),
    ("color2", "#9cc48f"),
    ("color3", "#e0c27a"),
    ("color4", "#84a6e0"),
    ("color5", "#b98fd0"),
    ("color6", "#7cc4c8"),
    ("color7", "#c8c8c4"),
    ("color8", "#55585e"),
    ("color9", "#e8907f"),
    ("color10", "#b4d8a8"),
    ("color11", "#ecd296"),
    ("color12", "#a8c2ee"),
    ("color13", "#cfaae0"),
    ("color14", "#9ad6d9"),
    ("color15", "#f0f0ec"),
];

const GLASS: &[(&str, &str)] = &[
    ("mode", "dark"),
    ("background", "#181a22"),
    ("dark_background", "#13151b"),
    ("darker_background", "#0e1015"),
    ("lighter_background", "#222532"),
    ("foreground", "#f2f3f7"),
    ("dark_foreground", "#6b7080"),
    ("light_foreground", "#a4a9b6"),
    ("bright_foreground", "#ffffff"),
    ("muted", "#3a3f52"),
    ("selection", "#2e3345"),
    ("selection_foreground", "#f2f3f7"),
    ("cursor", "#f2f3f7"),
    ("border_inactive", "#3a3f52aa"),
    ("color0", "#2c3040"),
    ("color1", "#ff6f7d"),
    ("color2", "#5ff0a8"),
    ("color3", "#ffd166"),
    ("color4", "#6fa0ff"),
    ("color5", "#c58aff"),
    ("color6", "#4fe0ff"),
    ("color7", "#c9ccd8"),
    ("color8", "#6b7080"),
    ("color9", "#ff8f9a"),
    ("color10", "#86f5bf"),
    ("color11", "#ffdd8a"),
    ("color12", "#8fb7ff"),
    ("color13", "#d3a6ff"),
    ("color14", "#7ee9ff"),
    ("color15", "#ffffff"),
];

const WOPR: &[(&str, &str)] = &[
    ("mode", "dark"),
    ("background", "#03080a"),
    ("dark_background", "#020507"),
    ("darker_background", "#000000"),
    ("lighter_background", "#0a1c23"),
    ("foreground", "#b4e9f6"),
    ("dark_foreground", "#4f8794"),
    ("light_foreground", "#86c9d9"),
    ("bright_foreground", "#dcf8ff"),
    ("muted", "#1d4b59"),
    ("selection", "#12404d"),
    ("selection_foreground", "#dcf8ff"),
    ("cursor", "#63e6ff"),
    ("border_inactive", "#1d4b59aa"),
    ("color0", "#0a1c23"),
    ("color1", "#ff6a4d"),
    ("color2", "#86f7b4"),
    ("color3", "#ffb54a"),
    ("color4", "#5bb8ff"),
    ("color5", "#c9a2ff"),
    ("color6", "#63e6ff"),
    ("color7", "#b4e9f6"),
    ("color8", "#4f8794"),
    ("color9", "#ff8f78"),
    ("color10", "#abffcd"),
    ("color11", "#ffd08a"),
    ("color12", "#8fd0ff"),
    ("color13", "#dcc2ff"),
    ("color14", "#9bf0ff"),
    ("color15", "#dcf8ff"),
];

const ANSI: [&str; 8] = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];

/// Built-in palette of a base theme.
pub fn builtin(base: ThemeName) -> Palette {
    let src = match base {
        ThemeName::Ember => EMBER,
        ThemeName::Lunar => LUNAR,
        ThemeName::Glass => GLASS,
        ThemeName::Wopr => WOPR,
    };
    src.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// Canonical palette key for a user key (`red` → `color1`, `bright_black` → `color8`,
/// `purple` → `color5`, `selection_background` → `selection`), or None if unknown.
pub fn canonical(key: &str) -> Option<String> {
    let (bright, name) = match key.strip_prefix("bright_") {
        Some(n) => (true, n),
        None => (false, key),
    };
    let name = if name == "purple" { "magenta" } else { name };
    if let Some(i) = ANSI.iter().position(|a| *a == name) {
        return Some(format!("color{}", i + if bright { 8 } else { 0 }));
    }
    if let Some(n) = key.strip_prefix("color").and_then(|n| n.parse::<u8>().ok())
        && n < 16
        && key == format!("color{n}")
    {
        return Some(key.to_string());
    }
    let k = if key == "selection_background" { "selection" } else { key };
    (EMBER.iter().any(|(e, _)| *e == k) || matches!(k, "accent" | "browser")).then(|| k.to_string())
}

fn valid_color(v: &str) -> bool {
    v.strip_prefix('#').is_some_and(|h| (h.len() == 6 || h.len() == 8) && h.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Checks one `[palette]` entry; returns the canonical key.
pub fn check_entry(key: &str, value: &str) -> Result<String, String> {
    let k = canonical(key).ok_or_else(|| format!("palette.{key}: unknown key"))?;
    if k == "mode" {
        return matches!(value, "dark" | "light")
            .then_some(k)
            .ok_or_else(|| format!("palette.mode: expected \"dark\" or \"light\", got {value:?}"));
    }
    valid_color(value).then_some(k).ok_or_else(|| format!("palette.{key}: expected \"#rrggbb\" or \"#rrggbbaa\""))
}

fn hex(c: luneo_render::Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// The palette of an applied theme: built-in palette of its base, the UI accent on top (so a
/// changed accent token follows into the apps), then the theme's own `[palette]`.
pub fn palette_for(base: ThemeName, ui: &Theme, own: &[(String, String)]) -> Palette {
    let mut p = builtin(base);
    p.insert("accent".into(), hex(ui.accent));
    for (k, v) in own {
        if let Ok(k) = check_entry(k, v) {
            p.insert(k, v.to_lowercase());
        }
    }
    p
}

/// Template variables: palette keys, ANSI names, `theme`; `_strip`/`_rgb` are resolved in [`render`].
pub fn vars(theme: &str, p: &Palette) -> BTreeMap<String, String> {
    let mut v = p.clone();
    for (i, n) in ANSI.iter().enumerate() {
        if let Some(c) = p.get(&format!("color{i}")) {
            v.insert(n.to_string(), c.clone());
        }
        if let Some(c) = p.get(&format!("color{}", i + 8)) {
            v.insert(format!("bright_{n}"), c.clone());
        }
    }
    if let Some(c) = p.get("color5") {
        v.insert("purple".into(), c.clone());
        v.insert("bright_purple".into(), p.get("color13").cloned().unwrap_or_else(|| c.clone()));
    }
    if let Some(c) = p.get("selection") {
        v.insert("selection_background".into(), c.clone());
    }
    v.insert("theme".into(), theme.to_string());
    v
}

fn lookup(vars: &BTreeMap<String, String>, name: &str) -> Option<String> {
    if let Some(v) = vars.get(name) {
        return Some(v.clone());
    }
    if let Some(b) = name.strip_suffix("_strip") {
        return vars.get(b).filter(|v| valid_color(v)).map(|v| v[1..].to_string());
    }
    if let Some(b) = name.strip_suffix("_rgb") {
        let v = vars.get(b).filter(|v| valid_color(v))?;
        let n = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).unwrap_or(0);
        return Some(format!("{}, {}, {}", n(1), n(3), n(5)));
    }
    None
}

/// Replaces every `{{ name }}`; an unknown name is an error.
pub fn render(tpl: &str, vars: &BTreeMap<String, String>) -> Result<String, String> {
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let j = after.find("}}").ok_or("unclosed {{")?;
        let name = after[..j].trim();
        out.push_str(&lookup(vars, name).ok_or_else(|| format!("unknown placeholder {{{{ {name} }}}}"))?);
        rest = &after[j + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

fn state_home() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state"))
}

/// Where rendered templates go.
pub fn out_dir() -> PathBuf {
    state_home().join("luneo/theme")
}

pub fn user_templates() -> PathBuf {
    config_home().join("luneo/templates")
}

/// Template roots, first wins.
pub fn roots() -> Vec<PathBuf> {
    let mut v = vec![user_templates()];
    v.extend(crate::notify::data_dirs().into_iter().map(|d| d.join("luneo/templates")));
    v
}

fn walk(dir: &Path, rel: &Path, depth: usize, out: &mut BTreeMap<PathBuf, PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let r = rel.join(&name);
        if ft.is_dir() && depth < 4 {
            walk(&e.path(), &r, depth + 1, out);
        } else if ft.is_file() {
            out.entry(r).or_insert_with(|| e.path());
        }
    }
}

/// Removes rendered files whose template is gone (B-027), and the folders that end up empty.
/// Only luneo's own output folder is touched.
/// Nothing goes when no template is found at all (a broken install, not a removed template).
fn prune(out: &Path, tpls: &BTreeMap<PathBuf, PathBuf>, keep: &[PathBuf], st: &mut State) {
    if tpls.is_empty() {
        return;
    }
    let mut have = BTreeMap::new();
    walk(out, Path::new(""), 0, &mut have);
    for (rel, path) in have {
        if tpls.contains_key(&rel) || keep.contains(&path) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => st.removed.push(rel.to_string_lossy().into_owned()),
            Err(e) => st.errors.push(format!("{}: {e}", path.display())),
        }
        let mut dir = path.parent();
        while let Some(d) = dir.filter(|d| d.starts_with(out) && *d != out) {
            if std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
}

/// Every template: relative path → source file.
pub fn templates() -> BTreeMap<PathBuf, PathBuf> {
    let mut m = BTreeMap::new();
    for root in roots() {
        walk(&root, Path::new(""), 0, &mut m);
    }
    m
}

fn read_template(p: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if meta.len() > MAX_TEMPLATE {
        return Err(format!("{}: too large", p.display()));
    }
    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

/// Writes `text` to `path` atomically unless it already holds exactly that. Ok(true): written.
pub fn write_if_changed(path: &Path, text: &str) -> Result<bool, String> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    // Write at a symlink's target so the link (dotfile managers) stays.
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let tmp = real.with_file_name(format!(".{}.luneo-tmp", real.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
    // Exclusive create (no following a planted link at the temp name, e.g. in /tmp).
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &real).map_err(|e| format!("{}: {e}", real.display()))?;
    Ok(true)
}

pub fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(r) => home().join(r),
        None => PathBuf::from(p),
    }
}

// ---------------------------------------------------------------------------------------------
// Processes (reload hooks)

struct Proc {
    pid: i32,
    ppid: i32,
    comm: String,
}

fn procs() -> Vec<Proc> {
    let uid = unsafe { libc::getuid() };
    let mut v = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return v };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
        use std::os::unix::fs::MetadataExt;
        if e.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        let (Some(a), Some(b)) = (stat.find('('), stat.rfind(')')) else { continue };
        let comm = stat[a + 1..b].to_string();
        let ppid = stat[b + 1..].split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        v.push(Proc { pid, ppid, comm });
    }
    v
}

/// Sends `sig` to the user's processes named `comm`; returns how many.
fn signal(ps: &[Proc], comm: &str, sig: i32) -> usize {
    // Only the real program: its executable carries the same name (a script named btop would
    // die from a signal it doesn't handle).
    // exe is unreadable for non-dumpable processes (btop): fall back to argv[0].
    let exe_is = |pid: i32| match std::fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(e) => e.file_name().is_some_and(|n| n == comm),
        Err(_) => std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| {
            let a0 = c.split(|b| *b == 0).next().unwrap_or_default();
            a0.rsplit(|b| *b == b'/').next() == Some(comm.as_bytes())
        }),
    };
    ps.iter().filter(|p| p.comm == comm && exe_is(p.pid)).filter(|p| unsafe { libc::kill(p.pid, sig) } == 0).count()
}

/// OSC sequences that set a running terminal's colours (palette, fg, bg, cursor, selection).
pub fn osc(vars: &BTreeMap<String, String>) -> String {
    let mut s = String::new();
    let rgb = |k: &str| vars.get(k).map(|v| v.chars().take(7).collect::<String>());
    for i in 0..16 {
        if let Some(c) = rgb(&format!("color{i}")) {
            s.push_str(&format!("\x1b]4;{i};{c}\x1b\\"));
        }
    }
    for (code, key) in [(10, "foreground"), (11, "background"), (12, "cursor"), (17, "selection"), (19, "selection_foreground")] {
        if let Some(c) = rgb(key) {
            s.push_str(&format!("\x1b]{code};{c}\x1b\\"));
        }
    }
    s
}

/// Writes the OSC recolouring to the PTY of every direct child of a `comm` terminal (the shell
/// or tmux client foot started). Returns how many PTYs were written.
fn recolour_terminals(ps: &[Proc], comm: &str, seq: &str) -> usize {
    let terms: Vec<i32> = ps.iter().filter(|p| p.comm == comm).map(|p| p.pid).collect();
    let mut seen = std::collections::HashSet::new();
    let mut n = 0;
    for p in ps.iter().filter(|p| terms.contains(&p.ppid)) {
        let Ok(tty) = std::fs::read_link(format!("/proc/{}/fd/0", p.pid)) else { continue };
        if !tty.to_string_lossy().starts_with("/dev/pts/") || !seen.insert(tty.clone()) {
            continue;
        }
        use std::os::unix::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&tty);
        if let Ok(mut f) = f
            && f.write_all(seq.as_bytes()).is_ok()
        {
            n += 1;
        }
    }
    n
}

// ---------------------------------------------------------------------------------------------
// GTK and browser

/// libadwaita accent colour nearest to `c` (saturation and hue buckets).
pub fn gtk_accent(c: &str) -> &'static str {
    let n = |i: usize| u8::from_str_radix(c.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f32 / 255.0;
    let (r, g, b) = (n(1), n(3), n(5));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) / 2.0;
    let s = if d == 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
    if s < 0.3 || d < 0.15 {
        return "slate";
    }
    let h = if max == r {
        60.0 * (((g - b) / d).rem_euclid(6.0))
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    match h {
        h if !(15.0..345.0).contains(&h) => "red",
        h if h < 45.0 => "orange",
        h if h < 70.0 => "yellow",
        h if h < 160.0 => "green",
        h if h < 195.0 => "teal",
        h if h < 255.0 => "blue",
        h if h < 290.0 => "purple",
        _ => "pink",
    }
}

fn applied_path() -> PathBuf {
    state_home().join("luneo/apptheme.json")
}

fn applied() -> BTreeMap<String, String> {
    std::fs::read_to_string(applied_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn remember(key: &str, value: &str) {
    let mut m = applied();
    m.insert(key.into(), value.into());
    let _ = write_if_changed(&applied_path(), &serde_json::to_string_pretty(&m).unwrap_or_default());
}

fn forget(key: &str) {
    let mut m = applied();
    m.remove(key);
    let _ = write_if_changed(&applied_path(), &serde_json::to_string_pretty(&m).unwrap_or_default());
}

fn gtk(app: &mut App, p: &Palette) {
    if !crate::spawn::has("gsettings") {
        return;
    }
    let dark = p.get("mode").is_none_or(|m| m == "dark");
    let accent = gtk_accent(p.get("accent").map_or("#000000", |s| s.as_str()));
    // "Adwaita" (GTK's built-in theme) in both modes: 'Adwaita-dark' needs gnome-themes-extra; without
    // it GTK 3 falls back to light Adwaita under luneo's light text, and Qt's gtk3 theme takes that
    // light palette (gtkini.rs). Dark comes from color-scheme and settings.ini's prefer-dark.
    // The theme name is part of `want`, so sessions that set 'Adwaita-dark' before set it again.
    let want = format!("{} {accent} Adwaita", if dark { "dark" } else { "light" });
    app.core.apptheme.gtk = Some(want.clone());
    if applied().get("gtk") == Some(&want) {
        return;
    }
    // The user's values before luneo's first theme, for `luneo uninstall` (restore.rs reads
    // `gtk_orig`: color-scheme|gtk-theme|accent-color as gsettings prints them).
    if !applied().contains_key("gtk_orig") {
        let get = |k: &str| {
            crate::spawn::command("gsettings")
                .args(["get", "org.gnome.desktop.interface", k])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let vals: Option<Vec<String>> = ["color-scheme", "gtk-theme", "accent-color"].iter().map(|k| get(k)).collect();
        if let Some(v) = vals {
            remember("gtk_orig", &v.join("|"));
        }
    }
    let set = |k: &str, v: &str| {
        ["gsettings", "set", "org.gnome.desktop.interface", k, v].iter().map(|s| s.to_string()).collect::<Vec<_>>()
    };
    let cmds = [
        set("color-scheme", if dark { "prefer-dark" } else { "prefer-light" }),
        set("gtk-theme", "Adwaita"),
        set("accent-color", accent),
    ];
    for c in cmds {
        if let Err(e) = crate::spawn::spawn(app, &c, None) {
            app.core.apptheme.errors.push(format!("gsettings: {e}"));
            return;
        }
    }
    app.core.apptheme.hooks.push(format!("gtk {want}"));
    remember("gtk", &want);
}

/// Comment above the import line luneod adds to the user's gtk.css (`luneo uninstall` drops both).
pub const GTK_CSS_COMMENT: &str = "/* luneo's colours (luneo uninstall removes this line) */";

/// Makes `~/.config/gtk-{3,4}.0/gtk.css` import luneo's rendered `gtk/gtk-*.css` (window
/// backgrounds from the palette), once: the file is created when missing, an existing one is
/// backed up and keeps its content below the import (CSS wants `@import` first).
fn gtk_css(app: &mut App) {
    for v in ["3.0", "4.0"] {
        let rendered = out_dir().join(format!("gtk/gtk-{v}.css"));
        if !rendered.is_file() {
            continue;
        }
        let path = config_home().join(format!("gtk-{v}/gtk.css"));
        let line = format!("@import url(\"file://{}\");", rendered.display());
        let cur = std::fs::read_to_string(&path).unwrap_or_default();
        if cur.lines().any(|l| l.trim() == line) {
            continue;
        }
        match add_gtk_import(&path, &cur, &line) {
            Ok(()) => app.core.apptheme.hooks.push(format!("gtk-{v}/gtk.css: import added")),
            Err(e) => app.core.apptheme.errors.push(format!("{}: {e}", path.display())),
        }
    }
}

fn add_gtk_import(path: &Path, cur: &str, line: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let bak = format!("{}.luneo-bak-{}", path.display(), crate::config::bak_stamp());
        std::fs::copy(path, &bak).map_err(|e| format!("{bak}: {e}"))?;
    }
    // An older import of luneo's file (other path) is replaced, not kept twice.
    let rest: String = cur
        .split_inclusive('\n')
        .filter(|l| l.trim() != GTK_CSS_COMMENT && !(l.trim_start().starts_with("@import") && l.contains("/luneo/theme/")))
        .collect();
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    std::fs::write(&real, format!("{GTK_CSS_COMMENT}\n{line}\n{rest}")).map_err(|e| format!("{}: {e}", real.display()))
}

/// Browser theming runs a root helper, so only when asked: `[theme] browser = true`, or unset
/// and an earlier luneo already applied a colour (the user installed the helper for it then).
fn browser_enabled(cfg: Option<bool>, applied: &BTreeMap<String, String>) -> bool {
    cfg.unwrap_or_else(|| applied.contains_key("browser"))
}

/// The browser colour is turned on (config, or applied by an earlier luneo).
pub fn browser_on(app: &App) -> bool {
    browser_enabled(app.core.config.theme.browser, &applied())
}

/// The accent of the running theme as `#rrggbb` (the theme's own `[palette]` wins).
pub fn accent(app: &App) -> Option<String> {
    let cfg = &app.core.config;
    let (ui, def) = (cfg.theme().ok()?, crate::themes::load(&cfg.theme.name).ok()?);
    palette_for(def.base, &ui, &def.palette).get("accent").map(|c| c.chars().take(7).collect())
}

/// The colour Chrome makes its new tab page and window frame of: the background. (The accent as the seed
/// gives a glaring light page even in dark mode.) Turned off: the policy goes again.
fn browser(app: &mut App, p: &Palette, ps: &[Proc]) {
    let Some(seed) = p.get("browser").or_else(|| p.get("background")) else { return };
    let color: String = seed.chars().skip(1).take(6).collect::<String>().to_lowercase();
    app.core.apptheme.browser = Some(color.clone());
    let done = applied();
    if !browser_helper().is_file() {
        return;
    }
    let arg = if browser_enabled(app.core.config.theme.browser, &done) { color } else { "off".into() };
    if done.get("browser").map_or("off", |c| c.as_str()) == arg {
        return;
    }
    let chrome_running = ps.iter().any(|p| p.comm == "chrome");
    // The package allows it through polkit (allow_active yes, no dialog); the manual install
    // through a sudoers rule.
    let h = browser_helper().to_string_lossy().into_owned();
    let pre: &[&str] = if luneo_proto::polkit_action("org.luneo.browser-color").is_some() { &["pkexec"] } else { &["sudo", "-n"] };
    let argv: Vec<String> = pre.iter().copied().chain([h.as_str(), arg.as_str()]).map(|s| s.to_string()).collect();
    let set = arg.clone();
    let res = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            if code != Some(0) {
                app.core.apptheme.errors.push(format!("browser colour: helper exited with {code:?}"));
                return;
            }
            if set == "off" { forget("browser") } else { remember("browser", &set) }
            if chrome_running && crate::spawn::has("google-chrome-stable") {
                let r: Vec<String> = ["google-chrome-stable", "--refresh-platform-policy", "--no-startup-window"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let _ = crate::spawn::spawn(app, &r, None);
            }
        })),
    );
    match res {
        Ok(_) => app.core.apptheme.hooks.push(format!("browser {arg}")),
        Err(e) => app.core.apptheme.errors.push(format!("browser colour: {e}")),
    }
}

// ---------------------------------------------------------------------------------------------

fn counted(what: &str, n: usize) -> Option<String> {
    (n > 0).then(|| format!("{what}: {n}"))
}

/// Hook for a changed core file (by relative path).
fn hook(rel: &str, vars: &BTreeMap<String, String>, ps: &[Proc]) -> Option<String> {
    match rel {
        "foot.ini" => counted("foot recoloured", recolour_terminals(ps, "foot", &osc(vars))),
        "btop.theme" => counted("btop signalled", signal(ps, "btop", libc::SIGUSR2)),
        "kitty.conf" => counted("kitty signalled", signal(ps, "kitty", libc::SIGUSR1)),
        "ghostty.conf" => counted("ghostty signalled", signal(ps, "ghostty", libc::SIGUSR2)),
        // Only a running tmux server, and only one that sources luneo's file.
        "tmux.conf" if ps.iter().any(|p| p.comm == "tmux: server") => {
            let path = out_dir().join(rel);
            let ok = crate::spawn::command("tmux")
                .args(["source-file", "-q"])
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            ok.then(|| "tmux re-sourced".to_string())
        }
        _ => None,
    }
}

/// Renders every template for the config's theme; writes and reloads what changed.
pub fn sync(app: &mut App) {
    let cfg = &app.core.config;
    // A guest would restyle the user's real apps (GTK settings, reload hooks).
    if !cfg.theme.apps || crate::guest() {
        return;
    }
    let t0 = std::time::Instant::now();
    let name = cfg.theme.name.clone();
    let user = cfg.template.clone();
    let (ui, def) = match (cfg.theme(), crate::themes::load(&name)) {
        (Ok(ui), Ok(def)) => (ui, def),
        (Err(e), _) | (_, Err(e)) => {
            app.core.apptheme.errors = vec![e];
            return;
        }
    };
    let pal = palette_for(def.base, &ui, &def.palette);
    let vars = vars(&name, &pal);
    let mut st = State { theme: name.clone(), ..State::default() };
    let tpls = templates();
    st.templates = tpls.len();
    let out = out_dir();
    let mut changed: Vec<(String, String)> = Vec::new();
    for (rel, src) in &tpls {
        let r = read_template(src).and_then(|t| render(&t, &vars).map_err(|e| format!("{}: {e}", src.display())));
        match r.and_then(|text| write_if_changed(&out.join(rel), &text).map(|w| (w, text))) {
            Ok((true, text)) => changed.push((rel.to_string_lossy().into_owned(), text)),
            Ok((false, _)) => {}
            Err(e) => st.errors.push(e),
        }
    }
    let keep: Vec<PathBuf> = user.iter().map(|t| expand(&t.dest)).collect();
    prune(&out, &tpls, &keep, &mut st);
    let mut reloads = Vec::new();
    for t in &user {
        let src = if t.src.starts_with('/') || t.src.starts_with("~/") { expand(&t.src) } else { user_templates().join(&t.src) };
        let dest = expand(&t.dest);
        let r = read_template(&src)
            .and_then(|x| render(&x, &vars).map_err(|e| format!("{}: {e}", src.display())))
            .and_then(|text| write_if_changed(&dest, &text));
        match r {
            Ok(true) => {
                st.written.push(dest.to_string_lossy().into_owned());
                if !t.reload.trim().is_empty() {
                    reloads.push(t.reload.clone());
                }
            }
            Ok(false) => {}
            Err(e) => st.errors.push(e),
        }
    }
    app.core.apptheme = st;
    let ps = if changed.is_empty() && reloads.is_empty() { Vec::new() } else { procs() };
    for (rel, _) in &changed {
        app.core.apptheme.written.push(rel.clone());
        if let Some(h) = hook(rel, &vars, &ps) {
            app.core.apptheme.hooks.push(h);
        }
    }
    for cmd in reloads {
        let argv = vec!["sh".to_string(), "-c".to_string(), cmd.clone()];
        match crate::spawn::spawn(app, &argv, None) {
            Ok(_) => app.core.apptheme.hooks.push(format!("reload: {cmd}")),
            Err(e) => app.core.apptheme.errors.push(format!("reload {cmd}: {e}")),
        }
    }
    gtk(app, &pal);
    gtk_css(app);
    let (w, e) = gtkini::sync(&config_home(), pal.get("mode").is_none_or(|m| m == "dark"));
    app.core.apptheme.written.extend(w);
    app.core.apptheme.errors.extend(e);
    let ps = if ps.is_empty() { procs() } else { ps };
    browser(app, &pal, &ps);
    app.core.apptheme.ms = t0.elapsed().as_secs_f64() * 1000.0;
    let a = &app.core.apptheme;
    if !a.removed.is_empty() {
        eprintln!("luneod: app theme: removed {} (template gone)", a.removed.join(", "));
    }
    if !a.written.is_empty() || !a.errors.is_empty() {
        eprintln!(
            "luneod: app theme {}: {} file(s) written in {:.1} ms; {}{}",
            a.theme,
            a.written.len(),
            a.ms,
            a.hooks.join(", "),
            if a.errors.is_empty() { String::new() } else { format!("; errors: {}", a.errors.join("; ")) }
        );
    }
}

pub fn state(app: &App) -> Json {
    let a = &app.core.apptheme;
    json!({
        "enabled": app.core.config.theme.apps,
        "dir": out_dir(),
        "theme": a.theme,
        "templates": a.templates,
        "written": a.written,
        "removed": a.removed,
        "hooks": a.hooks,
        "errors": a.errors,
        "ms": a.ms,
        "gtk": a.gtk,
        "browser": a.browser,
        "browser_helper": browser_helper().is_file(),
        "browser_enabled": browser_on(app),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_colour_only_when_asked() {
        let none = BTreeMap::new();
        let done: BTreeMap<String, String> = [("browser".to_string(), "000000".to_string())].into();
        assert!(!browser_enabled(None, &none), "a first start never runs the root helper");
        assert!(browser_enabled(None, &done));
        assert!(browser_enabled(Some(true), &none));
        assert!(!browser_enabled(Some(false), &done));
    }

    #[test]
    fn prune_removes_stale_output() {
        let out = std::env::temp_dir().join(format!("luneo-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        for f in ["kitty.conf", "old.conf", "nvim/colors/x.lua", "keep.conf"] {
            let p = out.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
        }
        let tpls: BTreeMap<PathBuf, PathBuf> = [(PathBuf::from("kitty.conf"), PathBuf::from("/t/kitty.conf"))].into();
        let mut st = State::default();
        prune(&out, &tpls, &[out.join("keep.conf")], &mut st);
        assert!(out.join("kitty.conf").is_file() && out.join("keep.conf").is_file());
        assert!(!out.join("old.conf").exists() && !out.join("nvim").exists());
        assert_eq!(st.removed.len(), 2);
        // No templates at all: nothing goes.
        prune(&out, &BTreeMap::new(), &[], &mut st);
        assert!(out.join("kitty.conf").is_file());
        let _ = std::fs::remove_dir_all(&out);
    }

    fn v() -> BTreeMap<String, String> {
        vars("ember", &builtin(ThemeName::Ember))
    }

    #[test]
    fn placeholders() {
        let v = v();
        assert_eq!(render("a {{ background }} b", &v).unwrap(), "a #000000 b");
        assert_eq!(render("{{background_strip}}", &v).unwrap(), "000000");
        assert_eq!(render("{{ red_rgb }}", &v).unwrap(), "211, 95, 95");
        assert_eq!(render("{{ bright_blue }} {{ purple }} {{ theme }}", &v).unwrap(), "#f59e0b #d35f5f ember");
        assert_eq!(render("{{ border_inactive_strip }}", &v).unwrap(), "595959aa");
        assert!(render("{{ nope }}", &v).is_err());
        assert!(render("{{ red", &v).is_err());
        assert_eq!(render("no placeholders", &v).unwrap(), "no placeholders");
    }

    #[test]
    fn palettes_complete() {
        for b in ThemeName::ALL {
            let p = builtin(b);
            assert_eq!(p.len(), EMBER.len(), "{b:?}");
            for (k, val) in &p {
                assert!(check_entry(k, val).is_ok(), "{b:?} {k}={val}");
            }
        }
    }

    #[test]
    fn keys_and_overrides() {
        assert_eq!(canonical("red").as_deref(), Some("color1"));
        assert_eq!(canonical("bright_black").as_deref(), Some("color8"));
        assert_eq!(canonical("purple").as_deref(), Some("color5"));
        assert_eq!(canonical("color15").as_deref(), Some("color15"));
        assert_eq!(canonical("color16"), None);
        assert_eq!(canonical("color01"), None);
        assert_eq!(canonical("selection_background").as_deref(), Some("selection"));
        assert!(check_entry("mode", "light").is_ok());
        assert!(check_entry("mode", "dim").is_err());
        assert!(check_entry("red", "red").is_err());
        let ui = *crate::theme::theme(ThemeName::Lunar);
        let p = palette_for(ThemeName::Lunar, &ui, &[("red".into(), "#FF0000".into()), ("accent".into(), "#00ff00".into())]);
        assert_eq!(p["color1"], "#ff0000");
        assert_eq!(p["accent"], "#00ff00");
        let p = palette_for(ThemeName::Lunar, &ui, &[]);
        assert_eq!(p["accent"], "#c9d3e6");
    }

    #[test]
    fn accents() {
        assert_eq!(gtk_accent("#e68e0d"), "orange");
        assert_eq!(gtk_accent("#c9d3e6"), "slate");
        assert_eq!(gtk_accent("#8fb0ff"), "blue");
        assert_eq!(gtk_accent("#d35f5f"), "red");
        assert_eq!(gtk_accent("#5ff0a8"), "green");
    }

    #[test]
    fn osc_sequence() {
        let s = osc(&v());
        assert!(s.starts_with("\x1b]4;0;#000000\x1b\\"));
        assert!(s.contains("\x1b]11;#000000\x1b\\"));
        assert_eq!(s.matches("\x1b]").count(), 21);
    }

    #[test]
    fn core_templates_render() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/templates");
        let mut m = BTreeMap::new();
        walk(&dir, Path::new(""), 0, &mut m);
        assert!(m.len() >= 17, "{m:?}");
        for b in ThemeName::ALL {
            let ui = *crate::theme::theme(b);
            let vars = vars(b.as_str(), &palette_for(b, &ui, &[]));
            for (rel, src) in &m {
                let out = render(&std::fs::read_to_string(src).unwrap(), &vars);
                assert!(out.is_ok(), "{rel:?}: {out:?}");
                let text = out.unwrap();
                // The TOML ones must stay valid TOML.
                if rel.extension().is_some_and(|e| e == "toml") {
                    assert!(text.parse::<toml::Table>().is_ok(), "{rel:?} is no valid TOML");
                }
                // luneo-wm's colours (crates/wm focusfx.rs reads `accent = #rrggbb`).
                if rel == Path::new("luneo-wm-colors") {
                    let line = text.lines().find(|l| l.starts_with("accent = ")).unwrap_or_default();
                    assert!(valid_color(line.trim_start_matches("accent = ")), "{text}");
                }
            }
        }
    }
}
