//! What the search lists: apps, windows, the system menu, settings, actions, themes, clipboard, notes.

use super::*;

/// Installed applications (index refreshed on palette open / AI use).
pub fn app_list(app: &App) -> Vec<apps::Entry> {
    app.ui.pal.apps.apps.clone()
}

// ---------------------------------------------------------------------------------------------
// Entries

/// Open windows: the focused one first, then by age. A hidden app comes onto the active monitor.
pub(super) fn windows(app: &App) -> Vec<Entry> {
    let st = &app.core.wm;
    let kids = st.windows.iter().any(|w| crate::launch::is_terminal(&w.app_id)).then(crate::launch::children);
    st.windows
        .iter()
        .filter(|w| !w.app_id.is_empty() || !w.title.is_empty())
        .enumerate()
        .map(|(n, w)| {
            let place = match st.workspaces.iter().find(|i| i.id == w.workspace && !w.hidden) {
                Some(v) => format!("on {}", v.output),
                None => "hidden".to_string(),
            };
            let title = if w.title.is_empty() { w.app_id.clone() } else { w.title.clone() };
            let addr = format!("0x{:x}", w.id);
            // What runs in a terminal ("vim", "ssh host").
            let ident = kids.as_ref().filter(|_| w.pid > 0 && crate::launch::is_terminal(&w.app_id)).and_then(|k| crate::launch::identity(k, w.pid as i64));
            // A browser app by its site, not by Chrome's app id for luneo's extension.
            let class = crate::browser::site(app, w).unwrap_or_else(|| w.app_id.clone());
            let detail = match &ident {
                Some(i) => format!("{class} · {place} · {i}"),
                None => format!("{class} · {place}"),
            };
            let name = if w.hidden { "app.show" } else { "window.focus" };
            let run = Run::Call(Call { name: name.into(), params: json!({ "address": addr }) });
            let mut e = Entry::new(Kind::Window, format!("win:{}", w.app_id), title, detail, run)
                .hay(format!("{} {} {place} {}", w.app_id, w.title, ident.unwrap_or_default()));
            e.order = if w.id == st.focus.0 { 0 } else { n as i64 + 1 };
            let icon = app.ui.pal.apps.for_class(&w.app_id).map(|a| a.icon.clone()).filter(|i| !i.is_empty());
            e.icon = Some(app.images.icon(icon.as_deref().unwrap_or(&w.app_id.to_lowercase())));
            e
        })
        .collect()
}

pub(super) fn app_entries(st: &State, images: &crate::images::Images) -> Vec<Entry> {
    st.apps
        .apps
        .iter()
        .map(|a| {
            let detail = if !a.generic.is_empty() { a.generic.clone() } else { a.comment.clone() };
            let bin = apps::exec_line(&a.exec).split_whitespace().next().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
            let mut e = Entry::new(Kind::App, format!("app:{}", a.id), a.name.clone(), detail, Run::Call(launch(&a.id, None, true)))
                .hay(format!("{} {} {} {bin}", a.name, a.generic, a.keywords));
            e.icon = (!a.icon.is_empty()).then(|| images.icon(&a.icon));
            e
        })
        .collect()
}

/// `focus`: Enter on an app focuses its most recent window if it has one (launch-or-focus).
pub(super) fn launch(id: &str, action: Option<&str>, focus: bool) -> Call {
    let mut p = json!({ "id": id });
    if focus {
        p["focus"] = json!(true);
    }
    if let Some(a) = action {
        p["action"] = json!(a);
    }
    Call { name: "app.launch".into(), params: p }
}

pub(super) fn requires_params(schema: &Json) -> bool {
    schema.get("required").and_then(Json::as_array).is_some_and(|r| !r.is_empty())
}

/// Actions the system menu lists with their state (not repeated as plain action entries).
pub(super) const MENU_ACTIONS: &[&str] = &[
    "lock",
    "screensaver.show",
    "system.suspend",
    "system.hibernate",
    "system.logout",
    "system.restart_wm",
    "system.reboot",
    "system.shutdown",
    "notify.dnd",
    "idle.stay_awake",
    "display.nightlight",
    "display.scale",
    "display.mirror",
    "audio.output",
    "capture.start",
    "capture.edit",
];

pub(super) fn call(name: &str, params: Json) -> Run {
    Run::Call(Call { name: name.into(), params })
}

pub(super) fn on_off(b: bool) -> &'static str {
    if b { "on" } else { "off" }
}

/// Scale as shown: 1, 1.25, 1.6.
pub(super) fn scale_str(s: f64) -> String {
    let t = format!("{s:.2}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// System menu, in the order shown: power, toggles, audio output, displays.
pub(super) fn menu_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let mut add = |key: &str, title: String, detail: String, run: Run, hay: &str| {
        let mut e = Entry::new(Kind::Menu, format!("menu:{key}"), title.clone(), detail.clone(), run).hay(format!("{title} {detail} {hay}"));
        e.order = v.len() as i64;
        v.push(e);
    };
    add("lock", "Lock".into(), String::new(), call("lock", json!({})), "screen");
    add("saver", "Screensaver".into(), String::new(), call("screensaver.show", json!({})), "screen saver idle clock particles bildschirmschoner");
    add("suspend", "Suspend".into(), String::new(), call("system.suspend", json!({})), "sleep standby");
    if crate::lock::can(app, "CanHibernate").is_some_and(|c| c != "na" && c != "no") {
        add("hibernate", "Hibernate".into(), String::new(), call("system.hibernate", json!({})), "disk");
    }
    add("logout", "Log out".into(), String::new(), call("system.logout", json!({})), "logout exit session");
    add("restartwm", "Restart luneo-wm".into(), "Without logging out; closes every app".into(), call("system.restart_wm", json!({})), "restart reload compositor window manager wm session neu starten");
    add("reboot", "Restart".into(), String::new(), call("system.reboot", json!({})), "reboot");
    add("shutdown", "Shut down".into(), String::new(), call("system.shutdown", json!({})), "power off poweroff");
    let windows = app.core.wm.windows.len();
    add("setup", "Setup".into(), "All settings".into(), call("panel.show", json!({ "mode": "setup" })), "settings preferences configure options config");
    add("closeall", "Close all windows".into(), format!("{windows} open"), call("window.close_all", json!({})), "quit kill everything apps");
    if app.cap.wl.available() {
        let cap = |mode: &str, target: &str, delay: u32| call("capture.start", json!({ "mode": mode, "target": target, "delay": delay }));
        add("shot", "Screenshot".into(), "select".into(), cap("screenshot", "select", 0), "capture screen region window print");
        add("shot3", "Screenshot in 3 s".into(), "monitor".into(), cap("screenshot", "monitor", 3), "capture delay timer");
        add("shot5", "Screenshot in 5 s".into(), "monitor".into(), cap("screenshot", "monitor", 5), "capture delay timer");
        if crate::capture::edit::on() {
            add("edit", "Edit last screenshot".into(), String::new(), call("capture.edit", json!({})), "annotate draw arrow markup pixelate crop");
        }
        add("text", "Recognise text".into(), "select".into(), cap("text", "select", 0), "ocr text read copy capture");
        add("color", "Colour picker".into(), String::new(), cap("color", "select", 0), "color colour pick eyedropper hex");
        add("explain", "Explain screen region".into(), "select".into(), cap("explain", "select", 0), "ai what is this erklären explain capture");
        add("translate", "Translate screen region".into(), "select".into(), cap("translate", "select", 0), "ai übersetzen translate language capture");
    }
    let dnd = app.core.config.notify.dnd;
    add("dnd", "Do not disturb".into(), on_off(dnd).into(), call("notify.dnd", json!({ "on": !dnd })), "dnd notifications quiet");
    let awake = app.core.idle.stay_awake;
    add("awake", "Stay awake".into(), on_off(awake).into(), call("idle.stay_awake", json!({ "on": !awake })), "idle caffeine");
    if crate::system::nightlight_available(app) {
        let n = app.core.config.display.nightlight;
        add("nightlight", "Nightlight".into(), on_off(n).into(), call("display.nightlight", json!({ "on": !n })), "night light warm sunset");
    }
    if let Some(a) = &app.core.audio {
        let outs = a.outputs();
        let cur = outs.iter().find(|o| o.default).map_or_else(|| "none".to_string(), |o| short_desc(&o.desc));
        add("audio", "Audio output".into(), cur, Run::Menu("audio".into()), "sound speaker headphones sink device");
    }
    if let Some(b) = app.core.bluetooth.as_ref().filter(|b| b.adapter.is_some()) {
        add("bluetooth", "Bluetooth".into(), b.summary(), call("panel.show", json!({ "mode": "bluetooth" })), "bt devices headphones pair connect");
    }
    // Mirroring (B-156): with two monitors or more; the detail says what mirrors now.
    let all = crate::monitors::list(app);
    if all.iter().filter(|m| m.connected() && (m.placed() || !m.mirror.is_empty())).count() > 1 {
        let now: Vec<String> = all
            .iter()
            .filter(|m| !m.mirror.is_empty())
            .map(|m| format!("{} shows {}", m.name.as_deref().unwrap_or(""), m.mirror))
            .collect();
        let detail = if now.is_empty() { "off".to_string() } else { now.join(", ") };
        add("mirror", "Mirror displays".into(), detail, Run::Menu("mirror".into()), "mirror duplicate clone beamer projector presentation spiegeln monitor screen");
    }
    let mons = crate::system::monitors(app);
    for m in mons.iter().filter(|m| crate::system::is_internal(&m.name)) {
        add(
            &format!("scale:{}", m.name),
            format!("Scale {}", m.name),
            scale_str(m.scale),
            Run::Menu(format!("scale:{}", m.name)),
            "monitor screen size zoom",
        );
    }
    v
}

/// Sink description without the controller name: "Radeon … HDMI / DisplayPort 4 Output
/// [PL3493WQ] (Stereo)" → "PL3493WQ (HDMI / DisplayPort 4)", "Ryzen HD Audio Controller
/// Speaker" → "Speaker".
pub(super) fn short_desc(d: &str) -> String {
    let d = d.trim_end_matches(" (Stereo)").trim();
    if let (Some(a), Some(b)) = (d.find('['), d.rfind(']'))
        && a < b
    {
        let port = d[..a].rsplit("Controller ").next().unwrap_or("").trim().trim_end_matches(" Output");
        let name = &d[a + 1..b];
        return if port.is_empty() { name.to_string() } else { format!("{name} ({port})") };
    }
    match d.rsplit_once("Controller ") {
        Some((_, rest)) if !rest.trim().is_empty() => rest.trim().to_string(),
        _ => d.to_string(),
    }
}

/// Nerd Font glyph of a system menu entry.
pub(super) fn menu_glyph(key: &str) -> &'static str {
    match key.trim_start_matches("menu:").split(':').next().unwrap_or("") {
        "music" => "\u{f075a}",
        "lock" => "\u{f023}",
        "saver" => "\u{f017}",
        "suspend" => "\u{f186}",
        "hibernate" => "\u{f2dc}",
        "logout" => "\u{f08b}",
        "restartwm" => "\u{f2d2}",
        "reboot" => "\u{f021}",
        "shutdown" => "\u{f011}",
        "dnd" => "\u{f1f6}",
        "awake" => "\u{f0f4}",
        "nightlight" => "\u{f0eb}",
        "shot" | "shot3" | "shot5" => "\u{f030}",
        "text" => "\u{f031}",
        "color" => "\u{f1fb}",
        "audio" => "\u{f028}",
        "bluetooth" => "\u{f00af}",
        "btsearch" => "\u{f0349}",
        "network" => "\u{f05a9}",
        "agents" => "\u{f06a9}",
        "wifi" => "\u{f05a9}",
        "wifioff" => "\u{f05aa}",
        "mirror" => "\u{f24d}",
        "scale" => "\u{f108}",
        _ => "\u{f013}",
    }
}

/// Lists behind a menu entry.
pub(super) fn menu_sub(app: &App, id: &str) -> Vec<Entry> {
    let sub = |title: String, detail: &str, run: Run| Entry::new(Kind::Sub, "", title, detail, run);
    let mut v = Vec::new();
    if id == "audio" {
        if let Some(a) = &app.core.audio {
            for o in a.outputs() {
                v.push(sub(short_desc(&o.desc), if o.default { "current" } else { "" }, call("audio.output", json!({ "name": o.name }))));
            }
        }
    } else if id == "mirror" {
        let mons: Vec<crate::monitors::Mon> =
            crate::monitors::list(app).into_iter().filter(|m| m.placed() || !m.mirror.is_empty()).collect();
        for m in &mons {
            let Some(name) = &m.name else { continue };
            for of in mons.iter().filter(|o| o.name != m.name && o.placed()) {
                let Some(of) = &of.name else { continue };
                let on = m.mirror == *of;
                v.push(sub(format!("{name} shows {of}"), if on { "current" } else { "" }, call("display.mirror", json!({ "output": name, "of": of }))));
            }
        }
        for m in mons.iter().filter(|m| !m.mirror.is_empty()) {
            let Some(name) = &m.name else { continue };
            v.push(sub(format!("Stop mirroring on {name}"), "", call("display.mirror", json!({ "output": name }))));
        }
    } else if let Some(name) = id.strip_prefix("scale:")
        && let Ok(m) = crate::system::monitor(app, name)
    {
        for s in crate::system::SCALES {
            let s = crate::system::clean_scale(s, m.width, m.height);
            let cur = (m.scale - s).abs() < 0.005;
            v.push(sub(scale_str(s), if cur { "current" } else { "" }, call("display.scale", json!({ "output": name, "scale": s }))));
        }
    }
    v
}

pub(super) fn action_entries() -> Vec<Entry> {
    actions::list()
        .into_iter()
        .filter(|a| !a.name.starts_with("palette.") && !MENU_ACTIONS.contains(&a.name.as_str()))
        .map(|a| {
            let run = if requires_params(&a.params) {
                Run::Complete(format!("{} ", a.name))
            } else {
                Run::Call(Call { name: a.name.clone(), params: json!({}) })
            };
            Entry::new(Kind::Action, format!("act:{}", a.name), action_title(&a.summary), a.name.clone(), run)
                .hay(format!("{} {}", a.name.replace(['.', '_'], " "), a.summary))
        })
        .collect()
}

/// A row title from an action's summary, which is written for agents ("Open the panel; mode: all
/// (default), themes, …" → "Open the panel"): its first clause, at most 72 characters (Take 9 #46).
pub(super) fn action_title(summary: &str) -> String {
    let cut = [": ", "; ", " (", ". ", " – ", ", or "].iter().filter_map(|p| summary.find(p)).min().unwrap_or(summary.len());
    let t = summary[..cut].trim_end_matches(['.', ',', ':']).trim();
    if t.chars().count() <= 72 { t.to_string() } else { format!("{}…", t.chars().take(71).collect::<String>().trim_end()) }
}

/// Kinds whose haystack is long or not the user's own words (action summaries, thousands of browser
/// pages): a fuzzy hit spread over it is noise, so every query word must occur in it (Take 9 #46,
/// #66: "music Moebius FM" listed shopping pages and raw action texts).
pub(super) fn words_only(kind: Kind) -> bool {
    matches!(kind, Kind::Action | Kind::Bookmark | Kind::History)
}

/// Every word of `ql` (lowercase query) occurs in `hay` (any case).
pub(super) fn has_words(hay: &str, ql: &str) -> bool {
    let h = hay.to_lowercase();
    ql.split_whitespace().all(|w| h.contains(w))
}

/// Scalar config keys with their current values (theme.name handled as theme entries).
pub(super) fn config_keys(app: &App) -> Vec<(String, Json)> {
    let mut out = Vec::new();
    if let Json::Object(top) = json!(app.core.config) {
        for (sec, v) in top {
            let Json::Object(m) = v else { continue };
            for (k, v) in m {
                if matches!(v, Json::Bool(_) | Json::Number(_) | Json::String(_)) && !(sec == "theme" && k == "name") {
                    out.push((format!("{sec}.{k}"), v));
                }
            }
        }
    }
    out
}

pub(super) fn setting_entries(app: &App) -> Vec<Entry> {
    let mut v = Vec::new();
    let cur = app.core.config.theme.name.as_str();
    for name in crate::themes::list() {
        let name = name.as_str();
        let mut title = format!("Theme: {}{}", name[..1].to_uppercase(), &name[1..]);
        if name == cur {
            title.push_str(" (current)");
        }
        let run = Run::Call(Call { name: "config.set".into(), params: json!({ "key": "theme.name", "value": name }) });
        v.push(Entry::new(Kind::Setting, format!("theme:{name}"), title, "theme.name", run).hay(format!("theme {name} look style")));
    }
    let ai = &app.core.config.ai;
    let active = ai.active().map(|(n, _)| n.to_string());
    for (name, p) in &ai.providers {
        let mut title = format!("AI provider: {name}");
        if active.as_deref() == Some(name) {
            title.push_str(" (current)");
        }
        let run = Run::Call(Call { name: "config.set".into(), params: json!({ "key": "ai.provider", "value": name }) });
        v.push(Entry::new(Kind::Setting, format!("aiprov:{name}"), title, p.model.clone(), run).hay(format!("ai provider model llm {name} {}", p.model)));
        if p.key {
            v.push(
                Entry::new(Kind::Setting, format!("aikey:{name}"), format!("AI key: {name}"), "stored in the keyring", Run::SecretInput(name.clone()))
                    .hay(format!("ai api key token secret {name}")),
            );
        }
    }
    for (key, val) in config_keys(app) {
        let shown = match &val {
            Json::String(s) => s.clone(),
            v => v.to_string(),
        };
        let run = match val {
            Json::Bool(b) => Run::Call(Call { name: "config.set".into(), params: json!({ "key": key, "value": !b }) }),
            _ => Run::Complete(format!("{key} ")),
        };
        let hay = key.replace(['.', '_'], " ");
        v.push(Entry::new(Kind::Setting, format!("set:{key}"), key.clone(), shown, run).hay(hay));
    }
    v
}

pub(super) fn undo_entry(app: &mut App) -> Option<Entry> {
    app.core.journal.last()?;
    let effect = actions::undo(app, true).map(|r| r.effect).unwrap_or_else(|e| e.message);
    Some(Entry::new(Kind::Undo, "undo", format!("Undo: {effect}"), "undo last change", Run::Undo).hay(format!("undo revert {effect}")))
}

pub(super) fn build_base(app: &mut App) -> Vec<Entry> {
    match app.ui.pal.open.as_ref().map_or(Mode::All, |p| p.mode) {
        Mode::All => {}
        Mode::Themes => return theme_picker_entries(app),
        Mode::Clipboard => return clip_entries(app),
        Mode::Emoji => return emoji_entries(app),
        Mode::Menu => return menu_entries(app),
        Mode::History => return chatpick::history_entries(app),
        Mode::Models => return chatpick::model_entries(app),
        Mode::Keys => {
            let mut v = Vec::new();
            if let Some((_, (name, keys))) = app.ui.pal.open.as_ref().and_then(|p| p.help_from) {
                for (i, (k, what)) in keys.iter().enumerate() {
                    let mut e = Entry::new(Kind::Key, format!("view:{i}"), what.to_string(), k.to_string(), Run::None)
                        .hay(format!("{what} {k}"));
                    e.order = i as i64;
                    e.group = format!("In {name}");
                    v.push(e);
                }
            }
            let n = v.len() as i64;
            v.extend(key_entries(app, true).into_iter().map(|mut e| {
                e.order += n;
                if n > 0 {
                    e.group = "Everywhere".into();
                }
                e
            }));
            return v;
        }
        Mode::Setup => return Vec::new(),
        Mode::Bluetooth => return bt_entries(app),
        Mode::Audio => return audio_entries(app),
        Mode::Network => return net_entries(app, true),
        Mode::Music => return music_entries(app),
        Mode::Folder => return dirs::entries(app),
        Mode::Agents => {
            crate::agents::refresh_details(app);
            crate::agents::page_tick(app);
            return agent_app_entries(app);
        }
    }
    let mut v = windows(app);
    v.push(
        Entry::new(Kind::System, "menu:music", "Music", "search YouTube and play", call("panel.show", json!({ "mode": "music" })))
            .hay("music musik youtube player song lied"),
    );
    // The panel's own views, findable by name (they were only reachable by tile or key).
    for (mode, title, detail, hay) in [
        ("network", "Network", "Wi-Fi, wired, VPN: join, connect, forget", "network net wifi wlan wi-fi vpn netzwerk"),
        ("chats", "Chats", "WhatsApp: your chats, read and answer", "chats chat whatsapp messages nachrichten"),
        ("audio", "Audio", "outputs, inputs and the volume of each app", "audio sound volume mixer lautstärke ton"),
        ("clipboard", "Clipboard", "history of copied text and images", "clipboard clip history zwischenablage"),
        ("emoji", "Emoji", "pick and copy an emoji", "emoji emojis smiley"),
        ("keys", "Key binds", "every shortcut, Enter runs it", "keys shortcuts binds tasten kürzel"),
        ("agents", "Agents", "coding-agent sessions: who waits, jump in, a new one", "agents agent agenten sessions sitzungen claude opencode agy codex"),
    ] {
        v.push(Entry::new(Kind::System, format!("mode:{mode}"), title, detail, call("panel.show", json!({ "mode": mode }))).hay(hay));
    }
    v.extend(dirs::palette_entries(app));
    // Every Setup page by its name ("Keyboard layout", "Default apps"): a name typed in the
    // search must reach the page, not an action with a similar summary.
    let mut i = 0;
    while let Some((id, label)) = crate::setup::nav_info(i) {
        i += 1;
        v.push(
            Entry::new(Kind::System, format!("setup:{id}"), label, "Setup page", call("panel.show", json!({ "mode": "setup", "page": id })))
                .hay(format!("{label} setup settings einstellungen")),
        );
    }
    v.extend(chat_entries(app));
    v.extend(optional_entries());
    v.extend(page_entries(app));
    v.extend(app_entries(&app.ui.pal, &app.images));
    v.extend(action_entries());
    v.extend(menu_entries(app).into_iter().map(|e| Entry { kind: Kind::System, ..e }));
    v.extend(setting_entries(app));
    v.extend(undo_entry(app));
    v.extend(key_entries(app, false));
    v.extend(bt_devices(app, false));
    v.extend(drive_entries(app));
    v.extend(net_entries(app, false));
    v
}

/// Lookup rows as entries: described binds (Enter replays them) and, with `all`, the palette
/// prefixes and overlay keys too.
pub(super) fn key_entries(app: &App, all: bool) -> Vec<Entry> {
    let mut v = Vec::new();
    for g in &app.ui.card.lookup {
        for r in &g.rows {
            if r.combo.is_none() && !all {
                continue;
            }
            let keys = r.keys.join(" ");
            let run = r.combo.clone().map_or(Run::None, Run::Bind);
            let mut e = Entry::new(Kind::Key, format!("key:{}", r.name), r.name.clone(), keys.clone(), run)
                .hay(format!("{} {} {keys}", r.name, g.name));
            e.order = v.len() as i64;
            if all {
                e.detail = format!("{keys} · {}", g.name);
            }
            v.push(e);
        }
    }
    v
}

/// Search results arrived or the player started / stopped: refresh an open music mode.
/// Chats by name (B-116); Enter opens the chat. Message texts are not searched.
pub(super) fn chat_entries(app: &App) -> Vec<Entry> {
    let w = &app.core.whatsapp;
    w.chats
        .iter()
        .filter(|c| !c.name.is_empty())
        .take(400)
        .map(|c| {
            let name = if c.own { "You · notes to yourself".to_string() } else { c.name.clone() };
            let detail = match (c.unread, c.group) {
                (0, false) => "WhatsApp chat".to_string(),
                (0, true) => "WhatsApp group".to_string(),
                (n, _) => format!("WhatsApp · {n} unread"),
            };
            Entry::new(Kind::Chat, format!("chat:{}", c.id), name.clone(), detail, call("whatsapp.open", json!({ "chat": c.id })))
                .hay(format!("{name} whatsapp chat"))
        })
        .collect()
}

/// The optional apps that are on, and what they publish for the search.
pub(super) fn optional_entries() -> Vec<Entry> {
    // One that is only offered elsewhere (the editor) has no row.
    let opens = crate::optional::on().filter_map(|m| Some((m, m.actions.iter().find(|a| a.opens())?)));
    let apps = opens.map(|(m, a)| {
        let open = call(&format!("{}.{}", m.id, a.name), json!({}));
        let mut e = Entry::new(Kind::System, format!("app:{}", m.id), m.name.clone(), m.about.clone(), open).hay(format!("{} {}", m.name, m.words));
        e.glyph = Some(&m.glyph);
        e
    });
    let rows = crate::optional::entries().into_iter().map(|(m, p)| {
        let hay = format!("{} {} {}", p.title, p.title.replace(['\'', '’'], ""), p.words);
        let run = call(&format!("{}.{}", m.id, p.action), Json::Object(p.params));
        let mut e = Entry::new(Kind::Optional, format!("{}:{}", m.id, p.key), p.title, p.detail, run).hay(hay);
        e.glyph = Some(if p.glyph == "play" { "\u{f04b}" } else { &m.glyph });
        e.tag = Some(&m.id);
        e.group = m.name.clone();
        e
    });
    apps.chain(rows).collect()
}

/// The quick settings of the card: toggles, audio, network, Bluetooth. Enter runs a tile (the
/// audio, network and Bluetooth tiles open their mode); Space runs `alt` when there is one
/// (mute, Wi-Fi, Bluetooth power).
pub fn quick_entries(app: &App) -> Vec<Entry> {
    let order = ["menu:dnd", "menu:awake", "menu:nightlight", "menu:audio", "menu:network", "menu:bluetooth"];
    let mut v: Vec<Entry> = menu_entries(app).into_iter().filter(|e| order.contains(&e.key.as_str())).collect();
    if app.core.network.is_some() && app.core.sysbus.is_some() {
        let (detail, on) = network_summary(app);
        let mut e = Entry::new(Kind::Menu, "menu:network", "Network", detail, call("panel.show", json!({ "mode": "network" })));
        e.on = on;
        if let Some(n) = app.core.network.as_ref().filter(|n| n.radio.iface.is_some()) {
            e.alt = Some(call("network.wifi", json!({ "on": !n.radio.enabled })));
        }
        v.push(e);
    }
    v.sort_by_key(|e| order.iter().position(|k| *k == e.key));
    for e in &mut v {
        if e.detail == "on" {
            e.on = true;
        }
        match e.key.as_str() {
            "menu:audio" => {
                e.title = "Audio".into();
                if let Some(l) = app.core.audio.as_ref().and_then(|a| a.level(crate::audio::Target::Output)) {
                    e.detail = if l.muted { format!("muted · {}", e.detail) } else { format!("{} % · {}", l.percent, e.detail) };
                    e.alt = Some(call("audio.mute", json!({ "mute": !l.muted })));
                }
                e.run = call("panel.show", json!({ "mode": "audio" }));
            }
            "menu:bluetooth" => {
                if let Some(a) = app.core.bluetooth.as_ref().and_then(|b| b.adapter.as_ref()) {
                    e.alt = Some(call("bluetooth.power", json!({ "on": !a.powered })));
                    // Shows the connected device instead of "on".
                    e.on = a.powered;
                }
            }
            _ => {}
        }
    }
    v
}

/// Whether a quick setting opens a view of its own (drawn as a split button with ▾).
pub fn quick_opens(e: &Entry) -> bool {
    matches!(&e.run, Run::Menu(_)) || matches!(&e.run, Run::Call(c) if c.name == "panel.show")
}

/// Runs quick setting `i` (toggles stay in the card; audio, network and Bluetooth open their
/// mode in the main area). `toggle` (Space): the tile's quick toggle when it has one.
pub fn run_quick(app: &mut App, i: usize, toggle: bool) {
    let Some(mut e) = quick_entries(app).into_iter().nth(i) else { return };
    if toggle && let Some(alt) = e.alt.take() {
        e.run = alt;
    } else if (matches!(&e.run, Run::Menu(_)) || matches!(&e.run, Run::Call(c) if c.name == "panel.show"))
        && let Some(p) = app.ui.pal.open.as_mut()
    {
        p.area = Area::Main;
    }
    run(app, &e, false);
    draw(app);
}

/// Nerd Font glyph of a system menu entry (quick setting tiles).
pub fn entry_glyph(e: &Entry) -> &'static str {
    menu_glyph(&e.key)
}

pub(super) fn swatches(t: &Theme) -> Vec<luneo_render::Rgba> {
    let o = |c: luneo_render::Rgba| luneo_render::Rgba(c.0, c.1, c.2, 255);
    vec![o(t.surface), o(t.surface_hi), t.text, t.muted, t.accent, t.active, t.warn, t.ok]
}

/// Theme picker: every theme with its background and colours.
pub(super) fn theme_picker_entries(app: &App) -> Vec<Entry> {
    let mut v = setting_entries(app);
    v.retain(|e| e.key.starts_with("theme:"));
    for e in &mut v {
        let name = e.key.trim_start_matches("theme:").to_string();
        let Ok(def) = crate::themes::load(&name) else { continue };
        let mut cfg = app.core.config.clone();
        cfg.theme.name = name.clone();
        let Ok(t) = cfg.theme() else { continue };
        // No wallpapers any more (B-199): a theme shows as the luneo surface in its colours.
        e.preview = Some((Preview::Procedural(crate::background::procedural(&t)), swatches(&t)));
        e.kind = Kind::Theme;
        e.title = e.title.trim_start_matches("Theme: ").trim_end_matches(" (current)").to_string();
        e.detail = if name == app.core.config.theme.name {
            "current".into()
        } else if crate::theme::ThemeName::parse(&name).is_some() {
            String::new()
        } else {
            format!("{} based", def.base.as_str())
        };
    }
    v
}

/// Short age: "now", "5m", "3h", "2d".
pub(super) fn age(t: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    match now.saturating_sub(t) {
        0..60 => "now".into(),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// Clipboard history, newest first.
pub(super) fn clip_entries(app: &mut App) -> Vec<Entry> {
    use crate::clipboard::Kind as K;
    let list: Vec<crate::clipboard::Entry> = app.clip.entries().to_vec();
    list.into_iter()
        .enumerate()
        .map(|(i, c)| {
            let (title, pv, icon) = match c.kind {
                K::Text => {
                    let one: String = c.preview.split_whitespace().collect::<Vec<_>>().join(" ");
                    (one.chars().take(120).collect::<String>(), Preview::Text(c.preview.clone()), None)
                }
                K::Image => {
                    let path = app.clip.path(&c);
                    let t = match c.size {
                        Some((w, h)) => format!("Image {w}×{h}"),
                        None => "Image".into(),
                    };
                    (t, Preview::Contain(app.images.file_fit(&path, crate::images::Fit::Contain)), Some(app.images.file(&path)))
                }
            };
            let mut e = Entry::new(Kind::Clip, format!("clip:{}", c.id), title, age(c.time), Run::Clip(c.id)).hay(c.preview.clone());
            e.icon = icon;
            e.order = i as i64;
            e.preview = Some((pv, Vec::new()));
            e
        })
        .collect()
}

/// Every emoji with a large preview.
pub(super) fn emoji_entries(app: &mut App) -> Vec<Entry> {
    let _ = app;
    crate::emoji::load()
        .into_iter()
        .enumerate()
        .map(|(i, em)| {
            let mut e = Entry::new(Kind::Emoji, format!("emoji:{}", em.emoji), em.name.clone(), "", Run::Emoji(em.emoji.clone()))
                .hay(format!("{} {}", em.name, em.keywords));
            e.order = i as i64;
            e.emoji = Some(Box::new(EmojiExtra { name_de: em.name_de, words_de: em.words_de, words_en: em.words_en, tones: em.tones }));
            e.preview = Some((Preview::Emoji(em.emoji, em.name, em.group), Vec::new()));
            e
        })
        .collect()
}

/// The clipboard history changed while the palette is open: refresh its list.
pub fn clipboard_changed(app: &mut App) {
    if app.ui.pal.open.as_ref().is_none_or(|p| p.mode != Mode::Clipboard) {
        return;
    }
    let sel_key = app.ui.pal.open.as_ref().and_then(|p| selected(p).map(|e| e.key.clone()));
    let base = build_base(app);
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.base = base;
    }
    search(app);
    if let (Some(k), Some(p)) = (sel_key, app.ui.pal.open.as_mut())
        && let Some(i) = p.results.iter().position(|e| e.key == k)
    {
        p.sel = i;
        p.scroll = i.saturating_sub(p.rows.get().saturating_sub(1));
    }
    draw(app);
}

/// `@name`: the agent sessions whose name starts with it (`@` alone: all); Enter jumps into one
/// (B-189: luneo accompanies sessions, answers are given in the session itself).
pub(super) fn agent_entries(app: &App, rest: &str) -> Vec<Entry> {
    let name = rest.split_whitespace().next().unwrap_or("").to_lowercase();
    if app.core.agents.list.is_empty() {
        return vec![Entry::new(Kind::Action, "agent:none", "No agent session runs", "claude <project> opens one", Run::None)];
    }
    let out: Vec<Entry> = app
        .core
        .agents
        .list
        .iter()
        .filter(|s| s.name.to_lowercase().starts_with(&name) || crate::agents::project_of(s).to_lowercase().starts_with(&name))
        .enumerate()
        .map(|(i, s)| {
            let key = format!("agent:{}", s.pid);
            let call = Call { name: "session.jump".into(), params: json!({ "pid": s.pid }) };
            let sub = format!("{} · {} · {} · enter jumps in", s.agent.label(), s.phase.label(), s.dir);
            let mut e = Entry::new(Kind::Action, &key, s.name.clone(), sub, Run::Call(call));
            e.order = i as i64;
            e
        })
        .collect();
    if out.is_empty() {
        return vec![Entry::new(Kind::Action, "agent:none", format!("No session named {name}…"), "@ alone lists them", Run::None)];
    }
    out
}

/// The Agents app (B-189): running sessions (waiting first), today's ended ones, and a new
/// session per installed agent. Enter jumps in; the preview tells the details.
pub(super) fn agent_app_entries(app: &App) -> Vec<Entry> {
    use crate::agents::Phase;
    let now = crate::journal::now_ms();
    let ago = |ms: u64| {
        let s = now.saturating_sub(ms) / 1000;
        match s {
            0..60 => "under a minute".to_string(),
            60..3600 => format!("{} min", s / 60),
            _ => format!("{} h {} min", s / 3600, s / 60 % 60),
        }
    };
    let clock = |ms: u64| crate::panel::local_hm((ms / 1000) as i64, false);
    let mut v = Vec::new();
    let list = &app.core.agents.list;
    for (i, s) in list.iter().enumerate() {
        let state = match s.phase {
            Phase::NeedsYou => format!("waiting for you for {}", ago(s.since)),
            Phase::Working => format!("working for {}", ago(s.since)),
            Phase::Done => format!("done for {}", ago(s.since)),
            Phase::Background => format!("done for {}, a background job still runs", ago(s.since)),
            Phase::Other => "running".to_string(),
        };
        let step = match (&s.detail.activity, s.phase) {
            (Some((tool, target)), Phase::NeedsYou) => format!("asks: {tool} {target}"),
            (Some((tool, target)), _) => format!("{tool} {target}"),
            (None, _) => crate::agents::first_lines(&s.detail.last, 120).lines().next().unwrap_or("").to_string(),
        };
        let mon = crate::agents::monitor(app, s);
        let topic = crate::agents::topic(app, s);
        let mut lines = vec![
            format!("{}  ·  {}", s.agent.label(), state),
            format!("Folder: {}", s.dir),
            format!("Terminal: {}", if s.window.is_some() { "open (enter jumps in)" } else { "not found" }),
        ];
        if s.started > 0 {
            lines.push(format!("Started: {}", clock(s.started)));
        }
        if s.detail.context > 0 {
            lines.push(format!("Context: {}k tokens", s.detail.context / 1000));
        }
        if !s.detail.branch.is_empty() {
            lines.push(format!("Branch: {}", s.detail.branch));
        }
        lines.push(format!("Test monitor: {}", mon.clone().unwrap_or_else(|| "none".into())));
        if let Some((tool, target)) = &s.detail.activity {
            lines.push(String::new());
            lines.push(format!("{} {tool} {target}", if s.phase == Phase::NeedsYou { "Asks:" } else { "Now: " }));
        }
        if !s.detail.last.is_empty() {
            lines.push(String::new());
            lines.push(s.detail.last.clone());
        }
        let call = Call { name: "session.jump".into(), params: json!({ "pid": s.pid }) };
        let mut e = Entry::new(
            Kind::Action,
            format!("agent:{}", s.pid),
            match &topic {
                Some(t) => format!("{}  ·  {}  ·  {t}", crate::agents::project_of(s), s.agent.label()),
                None => format!("{}  ·  {}", crate::agents::project_of(s), s.agent.label()),
            },
            format!("{state}{}{step}", if step.is_empty() { "" } else { " · " }),
            Run::Call(call),
        );
        // The filter finds a session by what names it (project, folder, agent, its title), not by
        // what it last wrote (Take 10 #87).
        e = e.hay(format!("{} {} {} {} {}", crate::agents::project_of(s), s.dir, s.agent.label(), s.agent.command(), topic.as_deref().unwrap_or("")));
        e.warn = s.phase == Phase::NeedsYou;
        e.tag = Some("");
        e.glyph = Some(match s.phase {
            Phase::NeedsYou => "\u{f0026}",
            Phase::Working => "\u{f0954}",
            Phase::Done | Phase::Background => "\u{f012c}",
            Phase::Other => "\u{f0a7a}",
        });
        e.group = format!("Running · {}", list.len());
        let live = mon.as_deref().and_then(|m| crate::agents::thumb::live_size(app, m));
        let pic = match live {
            Some((w, h)) => Some((0, w, h)),
            None => mon.as_deref().and_then(|m| crate::agents::thumb::image(app, m)),
        };
        let live = live.and(mon.clone());
        let cap = format!("{} · live · tab: watch it", mon.unwrap_or_default());
        e.preview = Some((Preview::Session(lines.join("\n"), pic, cap, live), Vec::new()));
        e.order = i as i64;
        v.push(e);
    }
    let day = crate::panel::day_start_ms();
    // An agent that restarted itself in the same folder (agy after "trust this folder?") is one
    // session, not an ended one and a new one (Take 10 #94).
    let replaced = |e: &crate::agents::Ended| list.iter().any(|s| s.agent == e.agent && s.dir == e.dir && s.started + 60_000 >= e.at && s.started <= e.at + 60_000);
    let ended: Vec<&crate::agents::Ended> = app.core.agents.ended.iter().rev().filter(|e| e.at >= day && !replaced(e)).collect();
    let n0 = v.len();
    for (i, x) in ended.iter().enumerate() {
        let proj = x.dir.trim_end_matches('/').rsplit('/').next().unwrap_or(&x.dir).to_string();
        let ran = if x.started > 0 && x.at > x.started {
            let m = (x.at - x.started) / 60_000;
            if m < 60 { format!(" · ran {m} min") } else { format!(" · ran {} h {} min", m / 60, m % 60) }
        } else {
            String::new()
        };
        let mut lines = vec![format!("{} · ended {}{ran}", x.agent.label(), clock(x.at)), format!("Folder: {}", x.dir)];
        if !x.last.is_empty() {
            lines.push(String::new());
            lines.push(x.last.clone());
        }
        let mut e = Entry::new(Kind::Action, format!("ended:{i}"), format!("{proj}  ·  {}", x.agent.label()), format!("ended {}", clock(x.at)), Run::None);
        e.glyph = Some("\u{f0e1e}");
        e.tag = Some("");
        e.group = format!("Ended today · {}", ended.len());
        e.preview = Some((Preview::Text(lines.join("\n")), Vec::new()));
        e.order = (n0 + i) as i64;
        v.push(e);
    }
    // A new session: one row per installed agent, in the focused app's folder or the newest project.
    let dir = crate::agents::project_dirs(app).into_iter().next();
    let n1 = v.len();
    for (i, a) in crate::agents::Agent::ALL.into_iter().filter(|a| a.program().is_some()).enumerate() {
        let Some(d) = &dir else { break };
        let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let call = Call { name: "session.new".into(), params: json!({ "agent": a.command(), "dir": crate::wsdir::tilde(d) }) };
        let mut e = Entry::new(
            Kind::Action,
            format!("session:new:{}", a.command()),
            format!("New {} session in {name}", a.label()),
            format!("opens your terminal there · or type {} <project>", a.command()),
            Run::Call(call),
        );
        e.glyph = Some("\u{f0415}");
        e.tag = Some("");
        e.group = "New session".into();
        e.order = (n1 + i) as i64;
        v.push(e);
    }
    if v.is_empty() {
        v.push(Entry::new(Kind::Action, "agent:none", "No agent session runs", "no coding agent is installed", Run::None));
    }
    v
}

/// `claude [project]` / `opencode [project]` …: a new session of that agent in a project folder,
/// opened in the user's terminal (B-189).
pub(super) fn new_session_entries(app: &App, agent: crate::agents::Agent, rest: &[&str]) -> Vec<Entry> {
    if agent.program().is_none() {
        return Vec::new();
    }
    let want = rest.join(" ").to_lowercase();
    let dirs = crate::agents::project_dirs(app);
    dirs.iter()
        .filter(|d| want.is_empty() || d.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().starts_with(&want)))
        .take(if want.is_empty() { 3 } else { 6 })
        .enumerate()
        .map(|(i, d)| {
            let name = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let call = Call { name: "session.new".into(), params: json!({ "agent": agent.command(), "dir": crate::wsdir::tilde(d) }) };
            let mut e = Entry::new(
                Kind::Action,
                &format!("session:new:{}:{name}", agent.command()),
                format!("New {} session in {name}", agent.label()),
                format!("{} · opens your terminal there", crate::wsdir::tilde(d)),
                Run::Call(call),
            );
            e.order = i as i64;
            e
        })
        .collect()
}

/// `+ text`: a note pinned on the focused app (B-131, B-199 S4); `+` alone lists the app's
/// notes, Enter on one removes it (`luneo undo` brings it back).
pub(super) fn note_entries(app: &mut App, text: &str) -> Vec<Entry> {
    let key = crate::appinfo::focused_key(app);
    let Some(key) = key else {
        let mut e = Entry::new(Kind::Action, "note:off", "App notes", "no app to pin it on", Run::None);
        e.warn = true;
        return vec![e];
    };
    if !text.is_empty() {
        let call = Call { name: "app.note".into(), params: json!({ "text": text, "app": key }) };
        return vec![Entry::new(Kind::Action, "note:new", format!("Note: {text}"), format!("enter pins it on {key}"), Run::Call(call))];
    }
    let mut out =
        vec![Entry::new(Kind::Action, "note:new", format!("Pin a note on {key}"), "type the note after +, enter pins it", Run::None)];
    for (i, n) in crate::appinfo::notes::notes_of(app, &key).notes.iter().enumerate() {
        let call = Call { name: "app.unnote".into(), params: json!({ "id": n.id, "app": key }) };
        let mut e = Entry::new(Kind::Action, &format!("note:{}", n.id), n.text.clone(), "enter removes the note (luneo undo brings it back)", Run::Call(call));
        e.order = i as i64 + 1;
        out.push(e);
    }
    out
}
