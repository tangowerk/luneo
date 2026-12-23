//! Setup → System (B-095, B-048): first steps (theme, panel AI, terminal colours) and what
//! luneo needs outside the user's home, checked when the page opens (`luneo_proto::doctor`, the
//! same checks as `luneo doctor`). A missing or optional package is installed from here:
//! `pkexec pacman -S --needed --noconfirm …` asks for the password in luneo's own polkit dialog,
//! then the page checks again. A fresh install (no luneo.toml, never welcomed) gets a toast that
//! leads here.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_proto::doctor::{self, Check, Level};
use luneo_render::Canvas;

#[derive(Default)]
pub struct Page {
    sel: usize,
    checks: Vec<Check>,
    /// Packages being installed (pkexec pacman runs).
    installing: Option<Vec<String>>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    /// Opens the theme picker.
    Theme,
    /// The panel AI: set up Claude Code when no provider is configured.
    Ai,
    /// Terminal `TERMS[i]`: luneo's colours included in its config.
    Term(usize),
    /// luneo's MCP server registered in the user's Claude Code (B-053).
    Mcp,
    /// Install every missing and optional package at once.
    All,
    Check(usize),
}

/// Terminals whose config can include luneo's rendered colours: (binary, config file under
/// ~/.config, rendered file, include line with `{}` for the rendered path, at the top).
const TERMS: [(&str, &str, &str, &str, bool); 3] = [
    ("kitty", "kitty/kitty.conf", "kitty.conf", "include {}", false),
    ("foot", "foot/foot.ini", "foot.ini", "include={}", true),
    ("ghostty", "ghostty/config", "ghostty.conf", "config-file = {}", false),
];

fn config_home() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(Into::into).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

/// Terminal `i`'s config already points at luneo's colours.
fn term_included(i: usize) -> bool {
    let (_, cfg, file, _, _) = TERMS[i];
    std::fs::read_to_string(config_home().join(cfg)).is_ok_and(|t| t.contains(&format!("/luneo/theme/{file}")))
}

/// Adds the include line (the file is created when missing); `luneo uninstall` removes it.
fn term_include(i: usize) -> Result<(), String> {
    let (_, cfg, file, line, top) = TERMS[i];
    let path = config_home().join(cfg);
    let rendered = crate::apptheme::out_dir().join(file);
    let inc = line.replace("{}", &rendered.to_string_lossy());
    let cur = std::fs::read_to_string(&path).unwrap_or_default();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if path.exists() {
        let bak = format!("{}.luneo-bak-{}", path.display(), crate::config::bak_stamp());
        std::fs::copy(&path, &bak).map_err(|e| format!("{bak}: {e}"))?;
    }
    let text = if top {
        format!("# luneo's colours (luneo uninstall removes this line)\n{inc}\n{cur}")
    } else {
        let sep = if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" };
        format!("{cur}{sep}# luneo's colours (luneo uninstall removes this line)\n{inc}\n")
    };
    let real = std::fs::canonicalize(&path).unwrap_or(path);
    std::fs::write(&real, text).map_err(|e| format!("{}: {e}", real.display()))
}

fn rows(app: &App) -> Vec<Row> {
    let p = &app.ui.setup.system;
    let mut v = vec![Row::Theme, Row::Ai];
    v.extend((0..TERMS.len()).filter(|&i| crate::spawn::has(TERMS[i].0)).map(Row::Term));
    if crate::spawn::has("claude") {
        v.push(Row::Mcp);
    }
    if can_install() && !doctor::packages(&p.checks, true).is_empty() {
        v.push(Row::All);
    }
    v.extend((0..p.checks.len()).map(Row::Check));
    v
}

fn can_install() -> bool {
    crate::spawn::has("pacman") && crate::spawn::has("pkexec")
}

/// What the system check reads of luneod's own state (the paths `luneo doctor` finds in
/// introspection): polkit registration, whether the browser colour is turned on.
fn doctor_input(polkit: Json, browser_on: bool) -> Json {
    json!({ "polkit": polkit, "apptheme": { "browser_enabled": browser_on } })
}

/// Runs the checks (page opened, after an install).
pub fn load(app: &mut App, nav: &str) {
    if nav != "system" {
        return;
    }
    let daemon = doctor_input(crate::polkit::state(app), crate::apptheme::browser_on(app));
    app.ui.setup.system.checks = doctor::run(Some(&daemon));
}

/// Navigation counts: (problems, checks).
pub fn counts(app: &App) -> (usize, usize) {
    let c = &app.ui.setup.system.checks;
    (c.iter().filter(|c| matches!(c.level, Level::Missing | Level::Warn)).count(), c.len())
}

pub(crate) fn install(app: &mut App, pkgs: Vec<String>) {
    if pkgs.is_empty() || app.ui.setup.system.installing.is_some() {
        return;
    }
    if !can_install() {
        note(app, "pacman or pkexec missing: install the packages yourself", true);
        return;
    }
    let mut argv: Vec<String> = ["pkexec", "pacman", "-S", "--needed", "--noconfirm"].iter().map(|s| s.to_string()).collect();
    argv.extend(pkgs.iter().cloned());
    let what = pkgs.join(" ");
    let done = what.clone();
    let res = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            app.ui.setup.system.installing = None;
            load(app, "system");
            match code {
                Some(0) => note(app, &format!("installed {done}"), false),
                Some(126 | 127) => note(app, "not installed: the password dialog was cancelled", true),
                c => note(app, &format!("pacman failed ({c:?}): try sudo pacman -S {done} in a terminal"), true),
            }
            crate::card::refresh(app);
        })),
    );
    match res {
        Ok(_) => {
            app.ui.setup.system.installing = Some(pkgs);
            note(app, &format!("installing {what} …"), false);
        }
        Err(e) => note(app, &format!("pkexec: {e}"), true),
    }
}

/// The panel AI in words: (label value, detail).
fn ai_state(app: &App) -> (String, String) {
    match app.core.config.ai.active() {
        Some((name, p)) => (format!("{name} · {}", p.kind), if p.model.is_empty() { String::new() } else { format!("model {}", p.model) }),
        None if crate::spawn::has("claude") => ("not set up".into(), "enter: use Claude Code (your subscription, model sonnet)".into()),
        None => ("not set up".into(), "[ai.providers.<name>] in luneo.toml (openai, anthropic or claude-code)".into()),
    }
}

fn press(app: &mut App, r: Row) {
    let p = &app.ui.setup.system;
    match r {
        Row::Theme => {
            let out = app.ui.pal.open.as_ref().and_then(|p| p.output.clone());
            crate::palette::open_mode(app, out, crate::palette::Mode::Themes);
        }
        Row::Ai => {
            if app.core.config.ai.active().is_some() {
                note(app, "the provider lives in luneo.toml ([ai])", false);
                return;
            }
            if !crate::spawn::has("claude") {
                note(app, "Claude Code isn't installed: add a provider to luneo.toml", true);
                return;
            }
            let call = luneo_proto::Call {
                name: "config.set".into(),
                params: json!({ "key": "ai.providers.claude", "value": { "type": "claude-code", "model": "sonnet" } }),
            };
            match crate::actions::run(app, call, false, false, true) {
                Ok(_) => note(app, "the panel AI uses Claude Code: type < and a question in the search", false),
                Err(e) => note(app, &e.message, true),
            }
        }
        Row::Mcp => {
            let bin = crate::ai::claude::luneo_bin().to_string_lossy().into_owned();
            if luneo_proto::claude::mcp_command().as_deref() == Some(bin.as_str()) {
                note(app, "already registered", false);
                return;
            }
            // `claude mcp` edits ~/.claude.json itself (remove first: add refuses an existing name).
            let line = format!("claude mcp remove -s user luneo >/dev/null 2>&1; claude mcp add -s user luneo -- '{bin}' mcp");
            let res = crate::spawn::spawn(
                app,
                &["sh".into(), "-c".into(), line],
                Some(Box::new(|app: &mut App, code| {
                    note(app, if code == Some(0) { "registered: new Claude Code sessions see luneo's tools" } else { "claude mcp add failed" }, code != Some(0));
                    load(app, "system");
                    crate::card::refresh(app);
                })),
            );
            if let Err(e) = res {
                note(app, &e, true);
            }
        }
        Row::Term(i) => {
            if term_included(i) {
                note(app, "already included; luneo uninstall removes it", false);
                return;
            }
            match term_include(i) {
                Ok(()) => note(app, &format!("{} follows luneo's theme (new windows; reload for open ones)", TERMS[i].0), false),
                Err(e) => note(app, &e, true),
            }
        }
        Row::All => {
            let v = doctor::packages(&p.checks, true).into_iter().map(str::to_string).collect();
            install(app, v);
        }
        Row::Check(i) => {
            let Some(c) = p.checks.get(i) else { return };
            match (c.level, c.package) {
                (Level::Missing | Level::Optional, Some(pkg)) => install(app, vec![pkg.to_string()]),
                _ => load(app, "system"),
            }
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.system.sel.min(n.saturating_sub(1));
    let p = &mut app.ui.setup.system;
    match k.sym {
        Keysym::Down => p.sel = (sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => p.sel = sel.saturating_sub(1),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            if let Some(&r) = list.get(sel) {
                press(app, r);
            }
        }
        Keysym::F5 => load(app, "system"),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let again = app.ui.setup.system.sel == r;
        app.ui.setup.system.sel = r;
        if again && let Some(&row) = rows(app).get(r) {
            press(app, row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.system;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.system;
    match rows(app).get(p.sel) {
        Some(Row::Theme) => "enter pick a theme · tab sections",
        Some(Row::Ai) => "enter set up · tab sections",
        Some(Row::Term(_)) => "enter include luneo's colours · tab sections",
        Some(Row::Mcp) => "enter register luneo in Claude Code · tab sections",
        Some(Row::All) => "enter install (password dialog) · f5 check again · tab sections",
        Some(Row::Check(i)) if p.checks.get(*i).is_some_and(|c| c.package.is_some() && matches!(c.level, Level::Missing | Level::Optional)) => {
            "enter install this package · f5 check again · tab sections"
        }
        _ => "f5 check again · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.system;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "checks": p.checks,
        "ai": ai_state(app).0,
        "terminals": (0..TERMS.len()).filter(|&i| crate::spawn::has(TERMS[i].0)).map(|i| json!({ "name": TERMS[i].0, "included": term_included(i) })).collect::<Vec<_>>(),
        "installing": p.installing,
    })
}

pub fn snapshot_state(app: &mut App) {
    load(app, "system");
    app.ui.setup.system.sel = 0;
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.system;
    let list = rows(app);
    let sel = p.sel.min(list.len().saturating_sub(1));
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 24.0;
    let vx = crate::setup::value_x(lx, lw);
    let head_of = |r: &Row, prev: Option<&Row>| -> Option<String> {
        match r {
            Row::Theme => Some("Getting started".into()),
            Row::Ai | Row::Term(_) | Row::Mcp => None,
            Row::All => Some("Packages".into()),
            Row::Check(i) => {
                let g = p.checks[*i].group;
                let pg = match prev {
                    Some(Row::Check(j)) => Some(p.checks[*j].group),
                    _ => None,
                };
                (pg != Some(g)).then(|| g.to_string())
            }
        }
    };
    let bottom = y + h - DETAIL_H;
    let mut sel_end = y + 6.0;
    for (i, r) in list.iter().enumerate().take(sel + 1) {
        sel_end += if head_of(r, i.checked_sub(1).and_then(|j| list.get(j))).is_some() { SUB_H } else { 0.0 } + row_h;
    }
    let mut ry = y + 6.0 - (sel_end - bottom).max(0.0);
    for (i, r) in list.iter().enumerate() {
        if let Some(head) = head_of(r, i.checked_sub(1).and_then(|j| list.get(j))) {
            if ry + SUB_H + row_h > bottom {
                break;
            }
            if ry >= y {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, &head), lf, t.faint);
            }
            ry += SUB_H;
        }
        if ry + row_h > bottom {
            break;
        }
        if ry < y {
            ry += row_h;
            continue;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let label_f = ui(t, t.fs_body, is_sel);
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        match *r {
            Row::Theme => {
                c.text(lx + 36.0, ly, "Theme", label_f, t.text);
                let w = fit(c, "colours of luneo, GTK and terminals", sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                c.text(vx, ly, &app.theme_id, vf, vcol);
                c.text(vx, dy, "enter: the theme picker", sf, t.faint);
            }
            Row::Ai => {
                let (v, d) = ai_state(app);
                c.text(lx + 36.0, ly, "Panel AI", label_f, t.text);
                c.text(lx + 36.0, dy, "answers < questions in the search", sf, t.faint);
                c.text(vx, ly, &v, vf, if app.core.config.ai.active().is_some() { vcol } else { t.warn });
                let d = fit(c, &d, sf, lw - (vx - lx) - 20.0);
                c.text(vx, dy, &d, sf, t.faint);
            }
            Row::Term(ti) => {
                let on = term_included(ti);
                c.text(lx + 36.0, ly, &format!("{} colours", TERMS[ti].0), label_f, t.text);
                let w = fit(c, &format!("~/.config/{}", TERMS[ti].1), sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                c.text(vx, ly, if on { "follows the theme" } else { "own colours" }, vf, vcol);
                c.text(vx, dy, if on { "luneo uninstall removes the line" } else { "enter: add one include line" }, sf, t.faint);
            }
            Row::Mcp => {
                let cur = luneo_proto::claude::mcp_command();
                let bin = crate::ai::claude::luneo_bin().to_string_lossy().into_owned();
                c.text(lx + 36.0, ly, "luneo in Claude Code", label_f, t.text);
                let w = fit(c, "your own sessions can use luneo's tools (MCP)", sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let (v, d) = match &cur {
                    Some(c) if *c == bin => ("registered", c.clone()),
                    Some(c) => ("other luneo", format!("{c} · enter: use {bin}")),
                    None => ("not registered", "enter: claude mcp add -s user luneo".into()),
                };
                c.text(vx, ly, v, vf, vcol);
                let d = fit(c, &d, sf, lw - (vx - lx) - 20.0);
                c.text(vx, dy, &d, sf, t.faint);
            }
            Row::All => {
                let pkgs = doctor::packages(&p.checks, true);
                let busy = p.installing.is_some();
                c.text(lx + 36.0, ly, if busy { "Installing …" } else { "Install everything missing" }, label_f, t.text);
                let s = fit(c, &pkgs.join(" "), sf, lw - 60.0);
                c.text(lx + 36.0, dy, &s, sf, t.faint);
            }
            Row::Check(ci) => {
                let ch = &p.checks[ci];
                let (mark, col) = match ch.level {
                    Level::Ok => ("✓", t.accent),
                    Level::Missing => ("✗", t.warn),
                    Level::Warn => ("!", t.warn),
                    Level::Optional => ("–", t.faint),
                };
                c.text(lx + 18.0, ly, mark, label_f, col);
                c.text(lx + 36.0, ly, ch.label, label_f, t.text);
                let w = fit(c, ch.what, sf, vx - lx - 50.0);
                c.text(lx + 36.0, dy, &w, sf, t.faint);
                let state = match ch.level {
                    Level::Ok => "in place",
                    Level::Missing => "missing",
                    Level::Warn => "in the way",
                    Level::Optional => "not installed (optional)",
                };
                c.text(vx, ly, state, ui(t, t.fs_body, is_sel), if ch.level == Level::Ok { t.muted } else { col });
                let d = match (ch.detail.is_empty(), ch.package, ch.level) {
                    (false, _, _) => ch.detail.clone(),
                    (true, Some(pkg), Level::Missing | Level::Optional) => format!("package {pkg}"),
                    _ => String::new(),
                };
                let d = fit(c, &d, sf, lw - (vx - lx) - 20.0);
                c.text(vx, dy, &d, sf, t.faint);
            }
        }
        ry += row_h;
    }
    // Detail strip.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = "Everything luneo needs outside your home folder; the same list as `luneo doctor` in a terminal.";
    let l2 = if can_install() { "Packages install through pacman after your password (luneo's polkit dialog)." } else { "pacman or pkexec isn't available: install packages yourself." };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

/// First start of a fresh install (no luneo.toml, never welcomed): Setup → Apps, where the user picks what luneo
/// has beyond the desktop itself, and a toast with the keys to know.
pub fn welcome(app: &mut App) {
    let marker = crate::apptheme::out_dir().with_file_name("welcomed");
    // A guest shows it when asked to (LUNEO_GUEST_WELCOME=1, for testing).
    let test = crate::guest() && std::env::var_os("LUNEO_GUEST_WELCOME").is_some();
    if !test && (marker.exists() || crate::config::path().exists() || std::env::var_os("LUNEO_CONFIG").is_some()) {
        return;
    }
    if let Some(d) = marker.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&marker, "");
    // The system check runs at the first start too (KC 2026-12-11), off the loop: it asks
    // systemctl, pacman and D-Bus. The toast names what's missing.
    let daemon = doctor_input(crate::polkit::state(app), crate::apptheme::browser_on(app));
    crate::setup_ai::background(app, move || doctor::run(Some(&daemon)), |app, checks| {
        let missing = checks.iter().filter(|c| c.level == Level::Missing).count();
        app.ui.setup.system.checks = checks;
        welcome_toast(app, missing);
    });
}

/// The first-start toast: the keys to know and what the system check found.
fn welcome_toast(app: &mut App, missing: usize) {
    crate::setup::preselect(app, "optional");
    crate::pages::open(app, crate::palette::Mode::Setup, None);
    let mut body = "Pick the apps you want in Setup → Apps; the others stay out of the way. Super+Space opens the panel; F1 there lists the keys of each view.".to_string();
    if missing > 0 {
        body.push_str(&format!(
            " The system check found {missing} missing piece{} (Setup → System installs them).",
            if missing == 1 { "" } else { "s" }
        ));
    }
    let item = crate::items::Item {
        id: "luneo:welcome".into(),
        kind: crate::items::Kind::Notice,
        source: "luneo".into(),
        title: "Welcome to luneo".into(),
        body,
        urgency: crate::items::Urgency::Normal,
        target: Some(crate::items::Target::Run("panel.show".into(), json!({ "mode": "setup" }))),
        action: Some("Set up".into()),
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    crate::status::add_item(app, item);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_check_sees_the_browser_colour_off() {
        assert!(doctor::browser_off(Some(&doctor_input(json!({}), false))));
        assert!(!doctor::browser_off(Some(&doctor_input(json!({}), true))));
        assert!(!doctor::browser_off(None), "no daemon: unknown, not off");
    }
}
