//! Setup → Default apps (B-121, the author review 2026-12-11): which app opens web links, mail, folders,
//! text, images, video, music, PDFs and archives, and which terminal luneo starts.
//!
//! The file types go into `[Default Applications]` of `$XDG_CONFIG_HOME/mimeapps.list` (and of
//! `hyprland-mimeapps.list` when that exists: under XDG_CURRENT_DESKTOP=Hyprland it wins), which
//! xdg-open, GLib/GTK apps and browsers read. The terminal is `[desktop] terminal` in luneo.toml.
//! ‹ › switch at once through journaled actions (`apps.default`, `config.set`): undo goes back.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::hits::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›.
const FIELDS: usize = 4;

pub struct Cat {
    pub id: &'static str,
    pub label: &'static str,
    pub what: &'static str,
    /// The first one decides what is shown as the current app.
    pub mimes: &'static [&'static str],
}

pub const CATS: &[Cat] = &[
    Cat {
        id: "browser",
        label: "Web browser",
        what: "links and web pages",
        // text/html first: it names the browser even while http/https go through luneo (links.rs).
        mimes: &["text/html", "x-scheme-handler/https", "x-scheme-handler/http", "application/xhtml+xml", "x-scheme-handler/about", "x-scheme-handler/unknown"],
    },
    Cat { id: "mail", label: "Mail", what: "mailto: links", mimes: &["x-scheme-handler/mailto"] },
    Cat { id: "files", label: "File manager", what: "folders", mimes: &["inode/directory"] },
    Cat {
        id: "text",
        label: "Text editor",
        what: "text, Markdown, code and config files",
        mimes: &[
            "text/plain",
            "text/markdown",
            "text/x-log",
            "application/json",
            "application/toml",
            "application/x-yaml",
            "application/xml",
            "text/x-python",
            "text/rust",
            "text/x-rust",
            "text/x-csrc",
            "text/x-chdr",
            "text/x-c++src",
            "text/x-shellscript",
            "application/x-shellscript",
            "text/css",
            "text/javascript",
        ],
    },
    Cat {
        id: "images",
        label: "Images",
        what: "photos, screenshots, pictures",
        mimes: &["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif", "image/bmp", "image/tiff", "image/svg+xml", "image/heic", "image/jxl"],
    },
    Cat {
        id: "video",
        label: "Video",
        what: "films and screen recordings",
        mimes: &["video/mp4", "video/x-matroska", "video/webm", "video/quicktime", "video/x-msvideo", "video/mpeg", "video/ogg"],
    },
    Cat {
        id: "music",
        label: "Music",
        what: "audio files",
        mimes: &["audio/mpeg", "audio/flac", "audio/ogg", "audio/x-opus+ogg", "audio/opus", "audio/x-wav", "audio/wav", "audio/mp4", "audio/aac", "audio/x-m4a"],
    },
    Cat { id: "pdf", label: "PDF", what: "PDF documents", mimes: &["application/pdf"] },
    Cat {
        id: "archives",
        label: "Archives",
        what: "zip, tar and other packed files",
        mimes: &["application/zip", "application/x-tar", "application/gzip", "application/x-compressed-tar", "application/x-7z-compressed", "application/vnd.rar", "application/x-zstd-compressed-tar", "application/zstd"],
    },
];

#[derive(Default)]
pub struct Page {
    sel: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Cat(usize),
    Terminal,
    /// Chrome kept warm (B-212).
    Warm,
    /// Links from other apps through luneo's extension (browser/links.rs).
    Links,
    /// Browser tabs as apps: the extension at work, or idle.
    Ext,
    /// Websites and Chrome's new tab page in the theme's colours.
    Colors,
}

fn rows() -> Vec<Row> {
    let mut v: Vec<Row> = (0..CATS.len()).map(Row::Cat).collect();
    v.push(Row::Terminal);
    if crate::browser::warm::available() {
        v.push(Row::Ext);
        v.push(Row::Colors);
        v.push(Row::Warm);
        v.push(Row::Links);
    }
    v
}

fn config_home() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
    }
}

/// The lists that decide defaults, most important first (XDG mime apps spec, desktop-specific
/// files before the plain ones).
fn lists() -> Vec<PathBuf> {
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(str::to_lowercase).collect();
    let mut dirs = vec![config_home()];
    let sys = std::env::var("XDG_CONFIG_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or("/etc/xdg".into());
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs.extend(crate::notify::data_dirs().into_iter().map(|d| d.join("applications")));
    let mut v = Vec::new();
    for d in dirs {
        for de in &desktops {
            v.push(d.join(format!("{de}-mimeapps.list")));
        }
        v.push(d.join("mimeapps.list"));
    }
    v
}

/// `[Default Applications]` of one list: mime → desktop ids.
fn defaults_in(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut m = BTreeMap::new();
    let mut on = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            on = l == "[Default Applications]";
        } else if on && let Some((k, v)) = l.split_once('=') {
            m.insert(k.trim().to_string(), v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect());
        }
    }
    m
}

/// The default app of `mime`: the first listed id that is installed.
pub fn current(app: &App, mime: &str) -> Option<String> {
    for f in lists() {
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        if let Some(ids) = defaults_in(&text).get(mime)
            && let Some(id) = ids.iter().find(|id| installed(app, id))
        {
            return Some(id.clone());
        }
    }
    None
}

/// What opens `mime` without a choice: the first installed app `mimeinfo.cache` lists for it
/// (xdg-open and GLib fall back to that).
fn fallback(app: &App, mime: &str) -> Option<String> {
    for d in crate::notify::data_dirs() {
        let Ok(text) = std::fs::read_to_string(d.join("applications/mimeinfo.cache")) else { continue };
        for line in text.lines() {
            if let Some(ids) = line.strip_prefix(mime).and_then(|r| r.strip_prefix('='))
                && let Some(id) = ids.split(';').map(str::trim).find(|id| !id.is_empty() && installed(app, id))
            {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn installed(app: &App, id: &str) -> bool {
    app.ui.search.apps.get(id).is_some() || crate::notify::data_dirs().iter().any(|d| d.join("applications").join(id).is_file())
}

/// Files luneo writes: the user's mimeapps.list, and the desktop-specific one if it exists.
fn targets() -> Vec<PathBuf> {
    let home = config_home();
    let mut v = vec![home.join("mimeapps.list")];
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    for de in desktops.split(':').filter(|s| !s.is_empty()) {
        let f = home.join(format!("{}-mimeapps.list", de.to_lowercase()));
        if f.is_file() {
            v.push(f);
        }
    }
    v
}

/// `text` with `[Default Applications]` entries set (Some) or removed (None); other sections and
/// lines stay as they are.
pub fn edit_list(text: &str, set: &BTreeMap<String, Option<String>>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut on = false;
    let mut seen = false;
    let mut done: Vec<&str> = Vec::new();
    let flush = |out: &mut Vec<String>, done: &Vec<&str>| {
        for (k, v) in set {
            if let Some(v) = v
                && !done.contains(&k.as_str())
            {
                out.push(format!("{k}={v}"));
            }
        }
    };
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            if on {
                // Section ends: add what wasn't there, before any trailing blank lines.
                let mut blanks = 0;
                while out.last().is_some_and(|x| x.trim().is_empty()) {
                    out.pop();
                    blanks += 1;
                }
                flush(&mut out, &done);
                out.extend(std::iter::repeat_n(String::new(), blanks));
            }
            on = l == "[Default Applications]";
            seen |= on;
            out.push(line.to_string());
            continue;
        }
        if on && let Some((k, _)) = l.split_once('=') {
            let k = k.trim();
            if let Some((key, v)) = set.get_key_value(k) {
                done.push(key.as_str());
                if let Some(v) = v {
                    out.push(format!("{k}={v}"));
                }
                continue;
            }
        }
        out.push(line.to_string());
    }
    if on {
        while out.last().is_some_and(|x| x.trim().is_empty()) {
            out.pop();
        }
        flush(&mut out, &done);
    } else if !seen && set.values().any(Option::is_some) {
        if out.last().is_some_and(|x| !x.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("[Default Applications]".into());
        flush(&mut out, &done);
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Sets defaults; returns the previous entries of the user's own list (for the inverse).
pub fn write(set: &BTreeMap<String, Option<String>>) -> Result<BTreeMap<String, Option<String>>, String> {
    let files = targets();
    let own = std::fs::read_to_string(&files[0]).unwrap_or_default();
    let before = defaults_in(&own);
    let old: BTreeMap<String, Option<String>> = set.keys().map(|k| (k.clone(), before.get(k).map(|v| v.join(";")))).collect();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        let new = edit_list(&text, set);
        if new != text {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let tmp = f.with_extension("list.luneo-tmp");
            std::fs::write(&tmp, new).and_then(|_| std::fs::rename(&tmp, f)).map_err(|e| format!("{}: {e}", f.display()))?;
        }
    }
    Ok(old)
}

pub fn cat(id: &str) -> Option<&'static Cat> {
    CATS.iter().find(|c| c.id == id)
}

/// Apps whose desktop file says they open one of the category's types (installed, shown).
fn candidates(app: &App, c: &Cat) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = app
        .ui
        .search
        .apps
        .apps
        .iter()
        .filter(|a| a.mimes.iter().any(|m| c.mimes.contains(&m.as_str())))
        .map(|a| (a.id.clone(), a.name.clone()))
        .collect();
    if let Some(cur) = current(app, c.mimes[0])
        && !v.iter().any(|(id, _)| *id == cur)
    {
        let name = name_of(app, &cur);
        v.insert(0, (cur, name));
    }
    v
}

/// The app's name; hidden entries (NoDisplay, not in the index) are read from their file.
fn name_of(app: &App, id: &str) -> String {
    if let Some(a) = app.ui.search.apps.get(id) {
        return a.name.clone();
    }
    let file = crate::notify::data_dirs().into_iter().map(|d| d.join("applications").join(id)).find(|f| f.is_file());
    file.and_then(|f| std::fs::read_to_string(f).ok())
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("Name=").map(|n| n.trim().to_string())))
        .unwrap_or_else(|| id.trim_end_matches(".desktop").to_string())
}

/// Installed terminals: (binary, name).
fn terminals(app: &App) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = Vec::new();
    for a in app.ui.search.apps.apps.iter().filter(|a| a.terminal) {
        let bin = crate::spawn::program_of(&crate::apps::exec_line(&a.exec));
        let bin = bin.rsplit('/').next().unwrap_or(&bin).to_string();
        if !bin.is_empty() && !v.iter().any(|(b, _)| *b == bin) {
            v.push((bin, a.name.clone()));
        }
    }
    v
}

fn texts(r: Row) -> (String, String) {
    match r {
        Row::Cat(i) => (CATS[i].label.into(), CATS[i].what.into()),
        Row::Terminal => ("Terminal".into(), "what luneo opens for shells and terminal apps".into()),
        Row::Warm => ("Keep Chrome warm".into(), "extensions stay reachable, new windows open at once".into()),
        Row::Links => ("Open links through luneo".into(), "links from other apps open as a Chrome app at once".into()),
        Row::Colors => ("Browser in theme colours".into(), "scroll bars, selection and controls on websites, Chrome's new tab page".into()),
        Row::Ext => ("Browser tabs as apps".into(), "every Chrome tab an app of its own, tabs and address in the frame".into()),
    }
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    rows()
        .into_iter()
        .enumerate()
        .map(|(row, r)| {
            let (label, what) = texts(r);
            crate::setup::SearchRow { row, label, what }
        })
        .collect()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.apps.sel = i;
}

pub fn load(app: &mut App, nav: &str) {
    if nav == "apps" {
        app.ui.search.apps.refresh();
    }
}

/// Switches the row's app one step and applies it.
fn change(app: &mut App, r: Row, d: i64) {
    match r {
        Row::Cat(i) => {
            let c = &CATS[i];
            let list = candidates(app, c);
            if list.is_empty() {
                note(app, "no installed app says it opens these", false);
                return;
            }
            let cur = current(app, c.mimes[0]);
            let at = cur.as_ref().and_then(|id| list.iter().position(|(x, _)| x == id));
            let next = match at {
                Some(a) => (a as i64 + d).rem_euclid(list.len() as i64) as usize,
                None if d > 0 => 0,
                None => list.len() - 1,
            };
            let id = list[next].0.clone();
            let call = luneo_proto::Call { name: "apps.default".into(), params: json!({ "category": c.id, "app": id }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, &format!("{}: {}", c.label, list[next].1), false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Terminal => {
            let list = terminals(app);
            // "" = automatic, then each installed terminal.
            let mut opts: Vec<String> = vec![String::new()];
            opts.extend(list.iter().map(|(b, _)| b.clone()));
            let cur = app.core.config.desktop.terminal.clone();
            let at = opts.iter().position(|o| *o == cur).unwrap_or(0);
            let next = opts[(at as i64 + d).rem_euclid(opts.len() as i64) as usize].clone();
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "desktop.terminal", "value": next }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, &format!("terminal: {}", if next.is_empty() { "automatic".into() } else { next }), false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Warm => {
            let next = !app.core.config.desktop.warm_browser;
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "desktop.warm_browser", "value": next }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, if next { "Chrome kept warm" } else { "Chrome no longer kept warm" }, false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Ext => {
            let next = !app.core.config.desktop.browser_apps;
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "desktop.browser_apps", "value": next }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, if next { "browser tabs are apps" } else { "Chrome keeps its tab strip" }, false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Colors => {
            let next = !crate::apptheme::browser_on(app);
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "theme.browser", "value": next }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, if next { "the browser follows the theme" } else { "the browser keeps its own colours" }, false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Links => {
            let next = !app.core.config.desktop.fast_links;
            let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": "desktop.fast_links", "value": next }) };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, if next { "links open through luneo" } else { "links open in the browser directly" }, false),
                Err(e) => note(app, &e.message, true),
            }
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows();
    let n = list.len();
    let sel = app.ui.setup.apps.sel.min(n - 1);
    match k.sym {
        Keysym::Down => app.ui.setup.apps.sel = (sel + 1).min(n - 1),
        Keysym::Up => app.ui.setup.apps.sel = sel.saturating_sub(1),
        Keysym::Left => change(app, list[sel], -1),
        Keysym::Right | Keysym::Return | Keysym::KP_Enter | Keysym::space => change(app, list[sel], 1),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    let list = rows();
    match *hit {
        Hit::SetupRow(r) => app.ui.setup.apps.sel = r,
        Hit::SetupField(f) => {
            let (i, k) = (f / FIELDS, f % FIELDS);
            app.ui.setup.apps.sel = i;
            if let Some(&r) = list.get(i) {
                change(app, r, if k == 0 { -1 } else { 1 });
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows().len();
    let p = &mut app.ui.setup.apps;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn counts(_app: &App) -> (usize, usize) {
    (0, rows().len())
}

pub fn hint(_app: &App) -> &'static str {
    "←→ choose the app (applies at once, undo goes back) · tab sections"
}

/// Current default per category (desktop ids) and the terminal.
pub fn state(app: &App) -> Json {
    let cats: serde_json::Map<String, Json> = CATS
        .iter()
        .map(|c| (c.id.to_string(), json!({ "app": current(app, c.mimes[0]), "automatic": fallback(app, c.mimes[0]), "choices": candidates(app, c).len() })))
        .collect();
    json!({
        "selected": rows().get(app.ui.setup.apps.sel).map(|r| format!("{r:?}")),
        "defaults": cats,
        "terminal": { "config": app.core.config.desktop.terminal, "used": crate::spawn::terminal_name() },
        "browser_colors": crate::apptheme::browser_on(app),
        "browser_apps": app.core.config.desktop.browser_apps,
        "warm_browser": app.core.config.desktop.warm_browser,
        "fast_links": app.core.config.desktop.fast_links,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let list = rows();
    let sel = app.ui.setup.apps.sel.min(list.len() - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 18.0;
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Opens with"), lf, t.faint);
    ry += SUB_H;
    for (i, r) in list.iter().enumerate() {
        if ry + row_h > y + h - DETAIL_H {
            break;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let (label, what) = texts(*r);
        c.text(lx + 36.0, ly, &label, ui(t, t.fs_body, is_sel), t.text);
        let w = fit(c, &what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &w, sf, t.faint);
        let (value, detail, set) = match *r {
            Row::Cat(ci) => {
                let cat = &CATS[ci];
                let n = candidates(app, cat).len();
                match current(app, cat.mimes[0]) {
                    Some(id) => {
                        let term = app.ui.search.apps.get(&id).is_some_and(|a| a.term_app);
                        let d = if term { "runs in a terminal".to_string() } else { format!("{n} app{} can open these", if n == 1 { "" } else { "s" }) };
                        (name_of(app, &id), d, true)
                    }
                    None => match fallback(app, cat.mimes[0]) {
                        Some(id) => (format!("automatic ({})", name_of(app, &id)), "not chosen: the first app that says it can".into(), false),
                        None if n == 0 => ("—".into(), "no installed app opens these".into(), false),
                        None => ("not chosen".into(), format!("{n} app{} can open these", if n == 1 { "" } else { "s" }), false),
                    },
                }
            }
            Row::Terminal => {
                let cfg = &app.core.config.desktop.terminal;
                let used = crate::spawn::terminal_name().unwrap_or_else(|| "none found".into());
                if cfg.is_empty() { (format!("automatic ({used})"), "the first one installed".into(), true) } else { (cfg.clone(), String::new(), true) }
            }
            Row::Warm => {
                let on = app.core.config.desktop.warm_browser;
                let detail = if on { "runs without a window, ~150 MB" } else { "Chrome ends with its last window" };
                ((if on { "on" } else { "off" }).into(), detail.into(), on)
            }
            Row::Ext => {
                let on = app.core.config.desktop.browser_apps;
                let detail = if !on {
                    "Chrome keeps its windows with a tab strip"
                } else if crate::browser::connected(app) {
                    "the browser is connected"
                } else if luneo_proto::doctor::browser_policy() {
                    "connects when the browser runs"
                } else {
                    "luneo's extension is not installed: see luneo doctor"
                };
                ((if on { "on" } else { "off" }).into(), detail.into(), on)
            }
            Row::Colors => {
                let on = crate::apptheme::browser_on(app);
                let detail = match (on, luneo_proto::helper("browser-color").is_file()) {
                    (true, true) => "follows every theme change",
                    (true, false) => "websites only: the new tab page needs the root helper, see luneo doctor",
                    (false, _) => "Chrome and websites keep their own colours",
                };
                ((if on { "on" } else { "off" }).into(), detail.into(), on)
            }
            Row::Links => {
                let on = app.core.config.desktop.fast_links;
                let chrome = current(app, "text/html").is_some_and(|b| b.starts_with("google-chrome") || b.starts_with("chromium"));
                let detail = match (on, chrome) {
                    (true, true) => "Chrome shows the page without a new process",
                    (true, false) => "only while Chrome is the web browser",
                    (false, _) => "links start the browser themselves",
                };
                ((if on { "on" } else { "off" }).into(), detail.into(), on)
            }
        };
        let vf = ui(t, t.fs_body, is_sel);
        let aw = 24.0;
        let vw = 250.0_f32.min(right - vx - aw * 2.0);
        let acol = if is_sel { t.muted } else { t.faint };
        c.text(vx, ly, "‹", vf, acol);
        let shown = fit(c, &value, vf, vw);
        c.text(vx + aw, ly, &shown, vf, if set { if is_sel { t.text } else { t.muted } } else { t.faint });
        c.text(vx + aw + vw + 8.0, ly, "›", vf, acol);
        hits.push(vx - 6.0, ry + 4.0, aw + 2.0, row_h - 8.0, Hit::SetupField(i * FIELDS));
        hits.push(vx + aw + vw, ry + 4.0, aw, row_h - 8.0, Hit::SetupField(i * FIELDS + 1));
        let d = fit(c, &detail, sf, right - vx - aw);
        c.text(vx + aw, dy, &d, sf, t.faint);
        ry += row_h;
    }
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = fit(c, "Changes apply at once; undo (Super+Ctrl+Z) goes back to the previous app.", bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, "Written to ~/.config/mimeapps.list, which xdg-open, GTK apps and browsers read; the terminal and Keep Chrome warm go into luneo.toml.", sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_only_the_defaults() {
        let text = "[Default Applications]\ntext/html=google-chrome.desktop\nx-scheme-handler/claude-cli=claude.desktop\n\n[Added Associations]\nx-scheme-handler/t3code=t3.desktop;\n";
        let mut set = BTreeMap::new();
        set.insert("text/html".to_string(), Some("firefox.desktop".to_string()));
        set.insert("inode/directory".to_string(), Some("nautilus.desktop".to_string()));
        set.insert("x-scheme-handler/claude-cli".to_string(), None);
        let out = edit_list(text, &set);
        assert_eq!(
            out,
            "[Default Applications]\ntext/html=firefox.desktop\ninode/directory=nautilus.desktop\n\n[Added Associations]\nx-scheme-handler/t3code=t3.desktop;\n"
        );
        // A missing section is added; an empty file gets one.
        assert_eq!(edit_list("", &set), "[Default Applications]\ninode/directory=nautilus.desktop\ntext/html=firefox.desktop\n");
        let back = defaults_in(&out);
        assert_eq!(back["text/html"], vec!["firefox.desktop".to_string()]);
    }
}
