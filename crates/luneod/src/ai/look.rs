//! The desktop as a text: for the model, and for external agents (as much as their access allows).

use serde_json::{Value as Json, json};

use super::{READ_NOTES, scope, summary};
use crate::app::App;

/// Local time as "2026-12-02 14:03 Wed".
fn now_local() -> String {
    // SAFETY: localtime_r writes into the tm we own.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let days = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02} {}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            days[tm.tm_wday.clamp(0, 6) as usize]
        )
    }
}

/// Compact desktop state for the model.
pub fn snapshot(app: &App) -> String {
    snapshot_with(app, false, false)
}

/// Desktop state with window geometry, pid and monitor (the read tool).
pub fn snapshot_detail(app: &App) -> String {
    snapshot_with(app, true, false)
}

/// Desktop state for external agents (`desktop_state` over MCP): the detailed snapshot plus
/// luneo's own surfaces and the palette AI.
pub fn desktop_state(app: &App, all_settings: bool) -> String {
    let mut s = snapshot_with(app, true, all_settings);
    s.push_str(&ui_summary(app));
    s.push_str(&summary(app));
    s
}

/// What an external agent may see of the desktop state (B-187).
pub enum View<'a> {
    /// Everything (`read`, `desktop`).
    Full,
    /// No grant: monitors, workspaces, app names and window places, no titles, workspace names,
    /// panel, notes or settings.
    Structure,
    /// A limited grant: only the windows it covers, and its test monitor.
    Scoped(&'a scope::Scope),
}

/// desktop_state for an external agent's connection.
pub fn desktop_state_view(app: &App, all_settings: bool, view: &View, client: u64) -> String {
    match view {
        View::Full => desktop_state(app, all_settings) + &test_windows_lines(app, client),
        View::Structure => {
            let mut s = format!("Time: {}\n", now_local());
            s.push_str(&wm_lines_with(app, true, &|_| true, Names::None));
            s
        }
        View::Scoped(sc) => {
            let mut s = format!("Time: {}\n", now_local());
            s.push_str(&wm_lines_with(app, true, &|w| sc.sees(app, w), Names::OfSeen));
            if matches!(sc, scope::Scope::TestMonitor) {
                let t = crate::capture::testmon::of_client(app, client)
                    .map_or_else(|| "none yet (test_monitor create)".to_string(), crate::capture::testwm::describe);
                s.push_str(&format!("Your test monitor: {t}\n"));
                s.push_str(&test_windows_lines(app, client));
            }
            s
        }
    }
}

fn snapshot_with(app: &App, detail: bool, all_settings: bool) -> String {
    let c = &app.core;
    let mut s = format!("Time: {}\n", now_local());
    s.push_str(&wm_lines(app, detail));
    if let Some(a) = &c.audio {
        s.push_str(&audio_lines(&a.state()));
    }
    if let Some(b) = &c.backlight {
        s.push_str(&format!("Brightness: {}\n", b.state()["percent"]));
    }
    if let Some(sb) = &c.sysbus {
        s.push_str(&format!("System: {}\n", json!(sb.state)));
    }
    s.push_str(&notes_line(app));
    let mut cfg = json!(c.config);
    if let Some(ai) = cfg.get_mut("ai").and_then(Json::as_object_mut) {
        ai.remove("providers");
    }
    // Hyprland's settings mean nothing on luneo-wm (Take 9 #55: agents read them as current).
    if let Some(o) = cfg.as_object_mut() {
        o.remove("hypr");
    }
    let defaults = json!(crate::config::Config::default());
    let changed = diff(&cfg, &defaults);
    if all_settings {
        s.push_str(&format!("Settings: {cfg}\n"));
        return s;
    }
    match changed {
        Some(d) => s.push_str(&format!("Settings changed from the defaults: {d}\n")),
        None => s.push_str("Settings: all defaults\n"),
    }
    s
}

/// luneo-wm's workspaces and windows (addresses `0x<id>`; positions in the screen layout the
/// pointer tools use, "off screen" when no output's camera shows the window).
fn wm_lines(app: &App, detail: bool) -> String {
    wm_lines_with(app, detail, &|_| true, Names::All)
}

/// Which window titles and workspace names (folder and project names) wm_lines shows.
#[derive(Clone, Copy, PartialEq)]
enum Names {
    All,
    /// Of the windows shown and their workspaces only.
    OfSeen,
    None,
}

/// [`wm_lines`] of the windows `see` keeps, in luneo-wm's stage terms (B-199: apps in places 1–9,
/// one view per monitor showing one app or two side by side).
fn wm_lines_with(app: &App, detail: bool, see: &dyn Fn(&crate::wmc::Window) -> bool, names: Names) -> String {
    let st = &app.core.wm;
    let shown_here = |w: &crate::wmc::Window| names != Names::OfSeen || see(w);
    let name = |n: &str| if names != Names::None && !n.is_empty() { format!(" \"{n}\"") } else { String::new() };
    let short = |w: &crate::wmc::Window| format!("0x{:x} {}", w.id, w.app_id);
    let mut s = monitors_line(app, names == Names::All);
    let mut views = Vec::new();
    for v in st.workspaces.iter().filter(|v| v.shown && !v.output.is_empty() && !crate::capture::testmon::is_test(&v.output)) {
        let mut on: Vec<&crate::wmc::Window> =
            st.windows.iter().filter(|w| w.workspace == v.id && !w.hidden && st.apps.contains(&w.id)).collect();
        on.sort_by_key(|w| w.place.0);
        let what: Vec<String> = on.iter().map(|w| if see(w) { short(w) } else { "an app you don't have access to".into() }).collect();
        views.push(match what.len() {
            0 => format!("{} shows no app", v.output),
            2 => format!("{} shows {} | {} (dual view)", v.output, what[0], what[1]),
            _ => format!("{} shows {}", v.output, what.join(", ")),
        });
    }
    s.push_str(&format!("Stage (luneo-wm: every app has a place 1–9; each monitor shows one app, two in the dual view): {}\n", views.join("; ")));
    match st.windows.iter().find(|w| w.id == st.focus.0) {
        Some(w) if see(w) => s.push_str(&format!("Focused window: {}{} (0x{:x})\n", w.app_id, name(&w.title), w.id)),
        Some(_) => s.push_str("Focused window: one you don't have access to\n"),
        None => s.push_str("Focused window: none\n"),
    }
    let placed = crate::capture::wmlayout::wm_clients(app);
    let line = |w: &crate::wmc::Window| {
        let title: String = w.title.chars().take(80).collect();
        let mut l = format!("{}{}, {}", short(w), name(&title), crate::wmc::stage_where(st, w.id));
        let mut flags = Vec::new();
        if w.minimized {
            flags.push("minimized".to_string());
        }
        if detail {
            let c = placed.iter().find(|c| c.address == format!("0x{:x}", w.id));
            if let Some(c) = c.filter(|c| !c.hidden) {
                flags.push(format!("at {},{} size {}x{}", c.at.0, c.at.1, c.size.0, c.size.1));
            }
            flags.push(format!("pid {}", w.pid));
        }
        if w.fullscreen {
            flags.push("fullscreen".into());
        } else if w.maximized {
            flags.push("maximized: fills the whole view, also in a dual view".into());
        }
        if !flags.is_empty() {
            l.push_str(&format!(" ({})", flags.join(", ")));
        }
        l
    };
    s.push_str("Apps:\n");
    for id in &st.apps {
        if let Some(w) = st.windows.iter().find(|w| w.id == *id).filter(|w| see(w) && shown_here(w)) {
            s.push_str(&format!("- {}\n", line(w)));
        }
    }
    let others: Vec<String> = st.windows.iter().filter(|w| !st.apps.contains(&w.id) && see(w)).map(|w| format!("- {}\n", line(w))).collect();
    if !others.is_empty() {
        s.push_str("Other windows (dialogs, popups):\n");
        s.push_str(&others.concat());
    }
    s
}

/// The windows on the agent's own test monitor (B-194): addresses for window tools, ui and
/// screen:capture target window. Empty without one.
fn test_windows_lines(app: &App, client: u64) -> String {
    let Some(m) = crate::capture::testmon::of_client(app, client) else { return String::new() };
    let v: Vec<String> = app
        .core
        .wm
        .test_windows
        .iter()
        .filter(|t| t.output == m.name)
        .map(|t| format!("- 0x{:x} {} \"{}\" (pid {}, fills the monitor)", t.id, t.app_id, t.title.chars().take(80).collect::<String>(), t.pid))
        .collect();
    if v.is_empty() {
        return format!("Windows on your test monitor {}: none\n", m.name);
    }
    format!("Windows on your test monitor {} (newest last, on top):\n{}\n", m.name, v.join("\n"))
}

/// The user's monitors (B-194): name, logical size and position in the screen layout the pointer
/// tools use, scale, refresh, which has the focus; turned-off ones at the end. `desc`: the EDID
/// name too (not without a grant). Agents' test monitors are left out (test_monitor lists them).
fn monitors_line(app: &App, desc: bool) -> String {
    let placed = crate::capture::outputs(app);
    let focused = crate::wmc::active_output(app);
    let mut on = Vec::new();
    let mut off = Vec::new();
    for o in crate::wmout::outputs(app) {
        if crate::capture::testmon::is_test(&o.name) {
            continue;
        }
        let name = if desc && !o.desc.is_empty() { format!("{} \"{}\"", o.name, o.desc) } else { o.name.clone() };
        if !o.enabled {
            off.push(format!("{name} (off)"));
            continue;
        }
        let mut s = name;
        match placed.iter().find(|p| p.name == o.name) {
            Some(p) => s.push_str(&format!(" {}x{} at {},{}, scale {}", p.w, p.h, p.x, p.y, p.scale)),
            None => s.push_str(&format!(" {}x{} px", o.w, o.h)),
        }
        s.push_str(&format!(", {:.0} Hz", o.hz));
        if focused.as_deref() == Some(o.name.as_str()) {
            s.push_str(", focused");
        }
        on.push(s);
    }
    on.extend(off);
    if on.is_empty() {
        return String::new();
    }
    format!("Monitors (logical size and position in the screen layout): {}\n", on.join("; "))
}

/// The parts of `v` that differ from `base` (None: equal). Arrays and scalars compare whole.
fn diff(v: &Json, base: &Json) -> Option<Json> {
    match (v, base) {
        (Json::Object(a), Json::Object(b)) => {
            let mut out = serde_json::Map::new();
            for (k, x) in a {
                match b.get(k) {
                    Some(y) => {
                        if let Some(d) = diff(x, y) {
                            out.insert(k.clone(), d);
                        }
                    }
                    None => {
                        out.insert(k.clone(), x.clone());
                    }
                }
            }
            (!out.is_empty()).then_some(Json::Object(out))
        }
        _ => (v != base).then(|| v.clone()),
    }
}

/// Audio as a few lines: devices (default marked), app streams.
fn audio_lines(a: &Json) -> String {
    let dev = |d: &Json| {
        format!(
            "{}{} \"{}\" {}%{}",
            if d["default"] == true { "* " } else { "" },
            d["name"].as_str().unwrap_or("?"),
            d["desc"].as_str().unwrap_or(""),
            d["percent"],
            if d["muted"] == true { " muted" } else { "" }
        )
    };
    let list = |k: &str| a[k].as_array().into_iter().flatten().map(dev).collect::<Vec<_>>().join("; ");
    let mut s = format!("Audio outputs (* default): {}\nAudio inputs: {}\n", list("outputs"), list("inputs"));
    let streams: Vec<String> = a["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            format!(
                "{} {}{} \"{}\" {}%{} → {}",
                t["id"],
                t["app"].as_str().unwrap_or("?"),
                if t["pinned"] == true { " (pinned)" } else { "" },
                t["media"].as_str().unwrap_or(""),
                t["percent"],
                if t["muted"] == true { " muted" } else { "" },
                t["output"].as_str().unwrap_or("?")
            )
        })
        .collect();
    if !streams.is_empty() {
        s.push_str(&format!("Audio streams: {}\n", streams.join("; ")));
    }
    s
}

/// One line: how many notifications and items, with the titles of the urgent ones.
fn notes_line(app: &App) -> String {
    let items = app.core.items.sorted();
    let notifs = items.iter().filter(|i| i.notif.is_some()).count();
    let needs: Vec<String> = items.iter().filter(|i| i.kind == crate::items::Kind::Needs).map(|i| format!("{:?}", i.title)).collect();
    let urgent: Vec<String> = items
        .iter()
        .filter(|i| i.urgency == crate::items::Urgency::Urgent && i.kind != crate::items::Kind::Needs)
        .map(|i| format!("{:?}", i.title))
        .collect();
    let mut s = format!("Notifications: {notifs}");
    if !urgent.is_empty() {
        s.push_str(&format!(" (urgent: {})", urgent.join(", ")));
    }
    if !needs.is_empty() {
        s.push_str(&format!("; needing attention: {}", needs.join(", ")));
    }
    if notifs + needs.len() > 0 {
        s.push_str(&format!(" (details: {READ_NOTES})"));
    }
    s.push('\n');
    s
}

pub(super) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "…" }
}

/// Notifications and items in full (the `notifications` read tool).
pub fn notifications(app: &App) -> String {
    let items = app.core.items.sorted();
    if items.is_empty() {
        return "no notifications and no items".into();
    }
    let mut out = String::new();
    for i in items.iter().take(30) {
        let kind = match (&i.notif, i.kind) {
            (Some(_), _) => "notification",
            (None, crate::items::Kind::Needs) => "needs attention",
            (None, crate::items::Kind::Notice) => "notice",
        };
        let urgency = match (&i.notif, i.urgency) {
            (Some(n), _) => format!("{:?}", n.level).to_lowercase(),
            (None, u) => format!("{u:?}").to_lowercase(),
        };
        let source = i.notif.as_ref().map_or(i.source.as_str(), |n| n.app.as_str());
        out.push_str(&format!(
            "- [{}] {kind} from {source:?} ({urgency}, {}{}): {:?}",
            i.id,
            crate::items::age(i.created),
            if i.read { ", read" } else { "" },
            i.title
        ));
        if !i.body.trim().is_empty() {
            out.push_str(&format!(" — {:?}", clip(i.body.trim(), 600)));
        }
        if let Some(n) = &i.notif {
            let acts: Vec<String> = n.actions.iter().map(|a| format!("{} ({:?})", a.key, a.label)).collect();
            if !acts.is_empty() {
                out.push_str(&format!("; actions: {}", acts.join(", ")));
            }
            if let Some(v) = n.value {
                out.push_str(&format!("; progress {v} %"));
            }
            if n.reply.is_some() {
                out.push_str("; can be replied to");
            }
        }
        out.push('\n');
    }
    if items.len() > 30 {
        out.push_str(&format!("… and {} more\n", items.len() - 30));
    }
    out
}

/// luneo's own surfaces: the panel, toasts.
fn ui_summary(app: &App) -> String {
    let pal = match app.ui.pal.open.as_deref() {
        Some(p) => format!(
            "open on {} (mode {}, input {:?})",
            p.output.as_deref().unwrap_or("?"),
            format!("{:?}", p.mode).to_lowercase(),
            p.query
        ),
        None => "closed".into(),
    };
    let toasts: Vec<String> = crate::ui::toast_ids(app)
        .iter()
        .filter_map(|id| app.core.items.all().iter().find(|i| &i.id == id))
        .map(|i| format!("{:?}", i.title))
        .collect();
    let toasts = if toasts.is_empty() { "none".to_string() } else { toasts.join(", ") };
    let rec = if crate::capture::video::running(app) { "; screen recording running" } else { "" };
    format!("luneo UI: panel {pal}; toasts on screen: {toasts}{rec}\n")
}
