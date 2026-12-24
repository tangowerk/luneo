//! Chrome as luneo's page engine (B-199 step 4, SPEC "B-199 step 4 Chrome"): luneo's extension
//! (assets/browser-ext, installed by Chrome policy) gives every tab a window of its own without Chrome's
//! tab strip and toolbar; luneo shows each as an app. The extension talks to luneod through
//! Native Messaging: Chrome starts `luneo` (browserhost.rs), which relays its messages as
//! `browser.event` requests and luneod's `browser.cmd` events back.
//!
//! luneod knows the extension's tabs (url, title, favicon, opener) and which luneo-wm window shows
//! each: the extension names the Chrome window it made for a tab, luneo-wm reports a new window
//! with the extension's app id (`chrome-<id>-<profile>`); they are matched in order (title first).
//! The engine side stays neutral (an adapter): other browsers could speak the same messages.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::app::App;

pub mod addr;
pub mod keys;
pub mod launch;
pub mod links;
pub mod pages;
pub mod tabs;
pub mod theme;
pub mod warm;

pub use tabs::{close_tab, cycle, open_tab, tabs_of, window_of_tab};
use tabs::{group_of, join, tab_gone};

/// The Native Messaging host's name (the extension asks for it).
pub const HOST: &str = "dev.luneo.browser";
const MANIFEST: &str = include_str!("../../../assets/browser-ext/manifest.json");
/// The extension's id (from the project key, scripts/sign-browser-ext.sh).
pub const ID: &str = "ghjmeofjflljpjkmemmpnddemjbmfjja";

#[derive(Default)]
pub struct State {
    /// The id of the extension that said hello (an older, hand-loaded copy has its own).
    pub ext: Option<String>,
    /// The extension is connected (its last hello).
    connected: bool,
    /// The IPC clients the extension's Native Messaging hosts talk through: when the last one goes
    /// (Chrome ended), the extension is gone too.
    hosts: std::collections::HashSet<u64>,
    /// This luneod's version was asked for already (no loop if Chrome keeps an old copy).
    update_asked: bool,
    /// A hand-loaded copy was told to remove itself.
    retired: bool,
    pub tabs: BTreeMap<i64, Tab>,
    /// Chrome windows made for tabs, not yet matched with a luneo-wm window (oldest first).
    pending: Vec<i64>,
    /// Chrome window → luneo-wm window.
    wins: HashMap<i64, u32>,
    /// luneo-wm windows already laid over their opener's app.
    parented: Vec<u32>,
    /// Website apps with more than one tab (B-217).
    pub groups: Vec<Group>,
    pub keys: keys::State,
    pub addr: addr::State,
    pub pages: pages::State,
    pub warm: warm::State,
    pub launch: launch::State,
    /// The style sheet for websites the extension was told last (theme.rs; inner None: none).
    theme: Option<Option<String>>,
}

/// A website app's tabs (B-217, SPEC "B-217 tabs"): luneo-wm shows one, luneo draws the rest as
/// rows in the frame's browser block.
#[derive(Clone, Debug, Default)]
pub struct Group {
    /// Chrome tab ids in the order shown.
    pub tabs: Vec<i64>,
    /// The app's place key: its first tab's site (it keeps its place whatever tab shows).
    pub key: String,
}

#[derive(Clone, Debug, Default)]
pub struct Tab {
    pub window: i64,
    pub url: String,
    pub title: String,
    pub favicon: String,
    pub loading: bool,
    /// The tab it was born from (a link in a new tab, window.open): it lies over that one's app.
    pub opener: Option<i64>,
    /// The size it wants over its opener (the page's own for window.open, else a medium one).
    pub size: Option<(u32, u32)>,
    /// A tab of its opener's app (a link in a new tab, Ctrl+T), not a window over it (B-217).
    pub tabbed: bool,
    /// Opened in the background (middle click): its app keeps showing the tab it showed.
    pub background: bool,
    /// Goes to the end of its app's tabs (Ctrl+T), not right after its opener.
    pub append: bool,
    /// It plays sound.
    pub audible: bool,
}

fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

/// Where older luneods put the extension to load by hand (developer mode, until 0.7.1).
pub fn ext_dir() -> PathBuf {
    data_home().join("luneo/browser-ext")
}

/// FNV-1a: a stable name for a file's content.
pub(crate) fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf29ce484222325, |h, c| (h ^ *c as u64).wrapping_mul(0x100000001b3))
}

fn write_if_changed(path: &Path, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The version of the extension this luneod belongs to.
fn built() -> String {
    serde_json::from_str::<Json>(MANIFEST).ok().and_then(|m| m["version"].as_str().map(String::from)).unwrap_or_default()
}

/// The Native Messaging host manifests for Google Chrome and Chromium (user level). Origins already
/// in one stay: a hand-loaded copy must still reach luneod to be told to go (`retire`).
fn install_hosts() -> Result<(), String> {
    // `luneo` lies next to luneod.
    let luneo = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo"))).unwrap_or_else(|| PathBuf::from("luneo"));
    // A guest desktop (LUNEO_GUEST) shares the user's config folder: its hosts stay in its own data.
    let base = if std::env::var_os("LUNEO_GUEST").is_some() { ext_dir().join("hosts") } else { config_home() };
    for browser in ["google-chrome", "chromium"] {
        let path = base.join(browser).join("NativeMessagingHosts").join(format!("{HOST}.json"));
        let mut origins = vec![format!("chrome-extension://{ID}/")];
        let old = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Json>(&t).ok()).unwrap_or_default();
        for o in old["allowed_origins"].as_array().into_iter().flatten().filter_map(Json::as_str) {
            if !origins.iter().any(|x| x == o) {
                origins.push(o.to_string());
            }
        }
        let host = json!({
            "name": HOST,
            "description": "luneo: shows browser tabs as apps",
            "path": luneo,
            "type": "stdio",
            "allowed_origins": origins,
        });
        write_if_changed(&path, &serde_json::to_string_pretty(&host).unwrap_or_default())?;
    }
    Ok(())
}

/// The policy installs the extension (a guest's test browser has one of its own: LUNEO_BROWSER_POLICY).
fn managed() -> bool {
    luneo_proto::doctor::browser_policy() || (crate::guest() && std::env::var_os("LUNEO_BROWSER_POLICY").is_some())
}

/// A copy loaded by hand before the policy existed (its own id) would work on the same tabs as the
/// managed one: its folder gets a last version that removes itself, and it is told to load it.
fn retire(app: &mut App) {
    if std::mem::replace(&mut app.ui.browser.retired, true) {
        return;
    }
    let dir = ext_dir();
    let done = std::fs::read_to_string(dir.join("manifest.json")).map_err(|e| e.to_string()).and_then(|t| {
        let mut m: Json = serde_json::from_str(&t).map_err(|e| e.to_string())?;
        let (head, n) = m["version"].as_str().and_then(|v| v.rsplit_once('.')).ok_or("no version")?;
        m["version"] = json!(format!("{head}.{}", n.parse::<u32>().map_err(|e| e.to_string())? + 1));
        m["background"]["service_worker"] = json!("sw-retire.js");
        write_if_changed(&dir.join("sw-retire.js"), "chrome.management.uninstallSelf();\n")?;
        write_if_changed(&dir.join("manifest.json"), &serde_json::to_string_pretty(&m).unwrap_or_default())
    });
    match done {
        Ok(()) => {
            eprintln!("luneod: browser: the hand-loaded extension makes way for the managed one");
            cmd(app, json!({ "cmd": "reload-extension" }));
        }
        Err(e) => eprintln!("luneod: browser: the hand-loaded extension stays: {e}"),
    }
}

/// At start: the browser finds luneo's Native Messaging host.
pub fn setup(app: &mut App) {
    pages::setup(app);
    app.ui.browser.ext = Some(ID.into());
    if let Err(e) = install_hosts() {
        eprintln!("luneod: browser extension: {e}");
    }
}

/// Tells the extension whether tabs are apps (`desktop.browser_apps`): after its hello and when the
/// setting changes. Off, or without a luneod, it does nothing.
pub fn tell_active(app: &mut App) {
    let on = app.core.config.desktop.browser_apps;
    cmd(app, json!({ "cmd": "active", "on": on }));
    if !on {
        let st = &mut app.ui.browser;
        st.tabs.clear();
        st.groups.clear();
        st.pending.clear();
        st.wins.clear();
        crate::frame::touch(app);
    }
}

/// Deletes Chrome's browsing history through the extension and luneod's copy of it (Setup →
/// Privacy, B-201). False: the extension isn't connected, Chrome's history stays.
pub fn clear_history(app: &mut App) -> bool {
    app.ui.browser.pages.history.clear();
    crate::palette::pages_changed(app);
    if !app.ui.browser.connected {
        return false;
    }
    cmd(app, json!({ "cmd": "clear-history" }));
    true
}

/// Sends a command to the extension.
pub fn cmd(app: &mut App, c: Json) {
    crate::ipc::broadcast(app, "browser.cmd", c);
}

/// A message from the extension (relayed by `luneo`).
pub fn event(app: &mut App, client: u64, msg: Json) {
    // Only a live client: lines read before a failed write dropped it still arrive here.
    if crate::ipc::alive(app, client) {
        app.ui.browser.hosts.insert(client);
    }
    let own = msg["origin"].as_str().is_none_or(|o| o.contains(ID));
    if !own && managed() {
        retire(app);
        return;
    }
    if pages::event(app, &msg) {
        return;
    }
    let st = &mut app.ui.browser;
    let tab_of = |v: &Json| Tab {
        window: v["window"].as_i64().unwrap_or(-1),
        url: v["url"].as_str().unwrap_or("").to_string(),
        title: v["title"].as_str().unwrap_or("").to_string(),
        favicon: v["favicon"].as_str().unwrap_or("").to_string(),
        loading: v["loading"].as_bool().unwrap_or(false),
        opener: v["opener"].as_i64(),
        size: v["size"].as_array().and_then(|a| Some((a.first()?.as_u64()? as u32, a.get(1)?.as_u64()? as u32))),
        tabbed: v["tabbed"].as_bool().unwrap_or(false),
        background: v["background"].as_bool().unwrap_or(false),
        append: v["append"].as_bool().unwrap_or(false),
        audible: v["audible"].as_bool().unwrap_or(false),
    };
    match msg["type"].as_str().unwrap_or("") {
        "hello" => {
            st.connected = true;
            if let Some(id) = msg["id"].as_str() {
                st.ext = Some(id.to_string());
            }
            tell_active(app);
            app.ui.browser.theme = None;
            theme::sync(app);
            // Chrome looks for updates every few hours only: an older one is told to look now.
            let old = msg["version"].as_str().unwrap_or("") != built();
            if old && !std::mem::replace(&mut app.ui.browser.update_asked, true) {
                cmd(app, json!({ "cmd": "update" }));
            }
            launch::connected(app);
        }
        "tabs" => {
            st.tabs = msg["tabs"].as_array().into_iter().flatten().filter_map(|t| Some((t["tab"].as_i64()?, tab_of(t)))).collect();
            let tabs = &st.tabs;
            st.groups.iter_mut().for_each(|g| g.tabs.retain(|t| tabs.contains_key(t)));
            st.groups.retain(|g| !g.tabs.is_empty());
            // Windows shown before luneod heard of them wait for their luneo-wm window too.
            let mut ws: Vec<i64> = st.tabs.values().map(|t| t.window).filter(|w| !st.wins.contains_key(w)).collect();
            ws.sort();
            ws.dedup();
            for w in ws {
                if !st.pending.contains(&w) {
                    st.pending.push(w);
                }
            }
        }
        "tab" => {
            if let Some(id) = msg["tab"].as_i64() {
                let mut t = tab_of(&msg);
                if t.size.is_none() {
                    t.size = st.tabs.get(&id).and_then(|o| o.size);
                }
                // A window Chrome made itself (window.open with a size, told with its size) waits for
                // its luneo-wm window too; other tabs' windows come with "window" (a tab may still be
                // in a tabbed window here).
                let sized = msg["size"].is_array();
                if sized && t.window >= 0 && !st.wins.contains_key(&t.window) && !st.pending.contains(&t.window) {
                    st.pending.push(t.window);
                }
                st.tabs.insert(id, t);
            }
        }
        "window" => {
            if let Some(w) = msg["window"].as_i64()
                && !st.wins.contains_key(&w)
                && !st.pending.contains(&w)
            {
                st.pending.push(w);
            }
            if let (Some(tab), Some(w)) = (msg["tab"].as_i64(), msg["window"].as_i64())
                && let Some(t) = st.tabs.get_mut(&tab)
            {
                t.window = w;
            }
        }
        "closed" => {
            if let Some(id) = msg["tab"].as_i64() {
                let gone = st.tabs.remove(&id);
                // Its popups close with it (the author, step 4 grill); its tabs stay (B-217).
                let kids: Vec<i64> = st.tabs.iter().filter(|(_, t)| t.opener == Some(id) && !t.tabbed).map(|(k, _)| *k).collect();
                for k in kids {
                    crate::ipc::broadcast(app, "browser.cmd", json!({ "cmd": "close", "tab": k }));
                }
                tab_gone(app, id, gone);
            }
            let st = &mut app.ui.browser;
            if let Some(w) = msg["window"].as_i64()
                && !st.tabs.values().any(|t| t.window == w)
            {
                st.wins.remove(&w);
                st.pending.retain(|p| *p != w);
            }
        }
        "update" => eprintln!("luneod: browser extension: update: {} {}", msg["status"].as_str().unwrap_or("?"), msg["version"].as_str().unwrap_or("")),
        "error" => eprintln!("luneod: browser extension: {}: {}", msg["where"].as_str().unwrap_or("?"), msg["message"].as_str().unwrap_or("?")),
        _ => {}
    }
    match_windows(app);
    crate::frame::touch(app);
    // The panel names browser apps by their site: again once a tab is known or changed.
    if crate::card::is_open(app) {
        crate::card::refresh(app);
    }
}

/// Whether a luneo-wm window is one of the extension's (`chrome-<id>-<profile>`).
pub fn is_browser(app: &App, w: &crate::wmc::Window) -> bool {
    let Some(rest) = w.app_id.strip_prefix("chrome-") else { return false };
    match &app.ui.browser.ext {
        Some(id) => rest.starts_with(id.as_str()),
        None => false,
    }
}

/// Pairs Chrome windows made for tabs with luneo-wm windows of the extension: a window whose
/// title is the tab's first, else in the order they came.
fn match_windows(app: &mut App) {
    let taken: Vec<u32> = app.ui.browser.wins.values().copied().collect();
    let mut free: Vec<(u32, String)> = app
        .core
        .wm
        .windows
        .iter()
        .filter(|w| is_browser(app, w) && !taken.contains(&w.id))
        .map(|w| (w.id, w.title.clone()))
        .collect();
    free.sort_by_key(|f| f.0);
    let st = &mut app.ui.browser;
    let mut left = Vec::new();
    for cw in std::mem::take(&mut st.pending) {
        let title = st.tabs.values().find(|t| t.window == cw).map(|t| t.title.clone()).unwrap_or_default();
        let at = free.iter().position(|(_, t)| !title.is_empty() && *t == title).or(if free.is_empty() { None } else { Some(0) });
        match at {
            Some(i) => {
                let (id, _) = free.remove(i);
                st.wins.insert(cw, id);
            }
            None => left.push(cw),
        }
    }
    st.pending = left;
    parent_popups(app);
}

/// A tab born from a tab joins its opener's app as a tab (a link in a new tab, Ctrl+T; B-217);
/// a window the page opened at a size of its own (window.open) lies over that app.
fn parent_popups(app: &mut App) {
    let st = &app.ui.browser;
    let mut todo = Vec::new();
    for (id, t) in &st.tabs {
        let (Some(win), Some(op)) = (st.wins.get(&t.window), t.opener) else { continue };
        let Some((pw, ourl)) = st.tabs.get(&op).and_then(|o| Some((*st.wins.get(&o.window)?, o.url.clone()))) else { continue };
        if *win != pw && !st.parented.contains(win) {
            todo.push((*id, *win, op, pw, ourl, t.clone()));
        }
    }
    for (id, w, op, p, ourl, t) in todo {
        app.ui.browser.parented.push(w);
        if t.tabbed {
            join(&mut app.ui.browser, id, op, t.append, format!("web:{}", host(&ourl)));
            crate::wmc::set_tab(app, w, p, !t.background);
        } else {
            crate::wmc::set_parent(app, w, p, t.size.unwrap_or((0, 0)));
        }
    }
}

/// The window model changed: new browser windows are paired, gone ones forgotten.
pub fn wm_changed(app: &mut App) {
    let alive: Vec<u32> = app.core.wm.windows.iter().map(|w| w.id).collect();
    app.ui.browser.wins.retain(|_, id| alive.contains(id));
    app.ui.browser.parented.retain(|id| alive.contains(id));
    if !app.ui.browser.pending.is_empty() {
        match_windows(app);
    }
    addr::wm_changed(app);
    keys::sync(app);
}

/// The tab a luneo-wm window shows.
pub fn tab_of(app: &App, id: u32) -> Option<(i64, &Tab)> {
    let st = &app.ui.browser;
    let cw = st.wins.iter().find(|(_, w)| **w == id).map(|(c, _)| *c)?;
    st.tabs.iter().find(|(_, t)| t.window == cw).map(|(k, t)| (*k, t))
}

/// A URL's host without `www.`.
pub fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split(':').next().unwrap_or(host);
    host.strip_prefix("www.").unwrap_or(host)
}

/// What a page is called in the list: its site, a local file by its name.
fn site_of(url: &str) -> String {
    if let Some(path) = url.strip_prefix("file://") {
        return path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("file").to_string();
    }
    match host(url) {
        "" | "newtab" | "new-tab-page" => "New tab".to_string(),
        h => h.to_string(),
    }
}

/// A browser app's site (None: no browser app, or its tab is not known yet).
pub fn site(app: &App, w: &crate::wmc::Window) -> Option<String> {
    let (_, t) = tab_of(app, w.id).filter(|_| is_browser(app, w))?;
    Some(site_of(&t.url))
}

/// An app's identity in the list: the site, its page title below. An app with tabs keeps its
/// first tab's site and icon; below: the shown tab's title and how many tabs it has.
pub fn identity(app: &App, w: &crate::wmc::Window) -> Option<(String, String, Option<String>)> {
    let (_, t) = tab_of(app, w.id).filter(|_| is_browser(app, w))?;
    let mut sub = t.title.clone();
    let mut url = t.url.as_str();
    if let Some(g) = group_of(app, w.id).filter(|g| g.tabs.len() > 1) {
        let st = &app.ui.browser;
        if let Some(first) = g.tabs.first().and_then(|f| st.tabs.get(f)) {
            url = first.url.as_str();
        }
        if g.tabs.iter().any(|k| st.tabs.get(k).is_some_and(|t| t.audible)) {
            sub = format!("♪ {sub}");
        }
        sub = format!("{sub} · {} tabs", g.tabs.len());
    } else if t.audible {
        sub = format!("♪ {sub}");
    }
    // The site's icon from Chrome (B-199 step 4b), else the site's letter.
    let icon = pages::icon_path(app, url).map(|p| p.to_string_lossy().into_owned());
    Some((site_of(url), sub, icon))
}

/// The place key of a browser app: its site (an app with tabs: its first tab's).
pub fn place_key(app: &App, w: &crate::wmc::Window) -> Option<String> {
    let (_, t) = tab_of(app, w.id).filter(|_| is_browser(app, w))?;
    if let Some(g) = group_of(app, w.id) {
        return Some(g.key.clone());
    }
    Some(format!("web:{}", host(&t.url)))
}

/// What a typed address means (None: no address): `https://…` as it is, `example.org/x` or
/// `localhost:8080` with a scheme put in front.
pub fn address(q: &str) -> Option<String> {
    let q = q.trim();
    if q.is_empty() || q.contains(char::is_whitespace) {
        return None;
    }
    if q.starts_with("http://") || q.starts_with("https://") || q.starts_with("file://") || q.starts_with("chrome://") {
        return Some(q.to_string());
    }
    let h = host(q);
    if h == "localhost" || h.parse::<std::net::Ipv4Addr>().is_ok() {
        return Some(format!("http://{q}"));
    }
    // Without a scheme only common endings count: `notes.txt` is a file someone looks for.
    let (name, tld) = h.rsplit_once('.')?;
    (!name.is_empty() && TLDS.contains(&tld.to_ascii_lowercase().as_str())).then(|| format!("https://{q}"))
}

const TLDS: [&str; 40] = [
    "com", "org", "net", "de", "at", "ch", "eu", "io", "dev", "app", "ai", "co", "uk", "fr", "nl", "it", "es", "be", "se", "no",
    "dk", "fi", "pl", "cz", "us", "ca", "au", "jp", "info", "edu", "gov", "me", "tv", "gg", "so", "xyz", "online", "site", "tech",
    "page",
];

/// The browser luneo starts (first installed).
fn program() -> Option<&'static str> {
    let path = std::env::var("PATH").unwrap_or_default();
    ["google-chrome-stable", "google-chrome", "chromium"].into_iter().find(|p| path.split(':').any(|d| Path::new(d).join(p).is_file()))
}

/// An IPC client went: when it was the extension's last host, Chrome is gone (links then start it).
pub fn client_gone(app: &mut App, client: u64) {
    let st = &mut app.ui.browser;
    if st.hosts.remove(&client) && st.hosts.is_empty() && st.connected {
        st.connected = false;
        eprintln!("luneod: browser: extension gone");
    }
}

/// luneo's extension is connected (its last hello) and tabs are apps.
pub fn connected(app: &App) -> bool {
    app.ui.browser.connected && app.core.config.desktop.browser_apps
}

/// Opens `url` as a new app: through the extension, else by starting the browser with it (the
/// extension gives its tab a window of its own once it runs).
pub fn open(app: &mut App, url: &str) -> Result<(), String> {
    // Chrome lets no extension open a local file ("Cannot navigate to a file URL without local file access").
    if url.starts_with("file:") {
        return start(app, url);
    }
    if connected(app) {
        cmd(app, json!({ "cmd": "open", "url": url }));
        return Ok(());
    }
    if launch::wait(app, url) {
        return Ok(());
    }
    start(app, url)
}

/// Starts the browser itself with `url` (a tabbed window first; the extension takes its tab out).
fn start(app: &mut App, url: &str) -> Result<(), String> {
    // LUNEO_BROWSER: the browser's command line (tests: a throwaway profile). A guest desktop
    // never starts the user's own browser.
    let mut argv: Vec<String> = match std::env::var("LUNEO_BROWSER").ok().filter(|s| !s.trim().is_empty()) {
        Some(cmd) => cmd.split_whitespace().map(String::from).collect(),
        None if std::env::var_os("LUNEO_GUEST").is_some() => return Err("guest: set LUNEO_BROWSER to start a browser".into()),
        None => vec![program().unwrap_or("xdg-open").to_string()],
    };
    argv.push(url.to_string());
    crate::spawn::spawn_launch(app, &crate::spawn::session_argv(&argv), None).map(|_| ())
}

/// A command for the tab browser app `id` shows (back, forward, reload, stop, close).
pub fn tab_cmd(app: &mut App, id: u32, what: &str) {
    if let Some((tab, _)) = tab_of(app, id) {
        cmd(app, json!({ "cmd": what, "tab": tab }));
    }
}

/// The focused app's tab goes to `url` (Enter in the address).
pub fn navigate(app: &mut App, id: u32, url: &str) -> bool {
    let Some((tab, _)) = tab_of(app, id) else { return false };
    cmd(app, json!({ "cmd": "navigate", "tab": tab, "url": url }));
    true
}

/// Introspection.
pub fn state(app: &App) -> Json {
    let st = &app.ui.browser;
    json!({
        "extension": st.ext,
        "connected": st.connected,
        "tabs": st.tabs.iter().map(|(id, t)| json!({ "tab": id, "window": t.window, "url": t.url, "title": t.title, "opener": t.opener, "size": t.size,
            "tabbed": t.tabbed, "background": t.background, "audible": t.audible,
            "app": st.wins.get(&t.window).map(|w| format!("0x{w:x}")) })).collect::<Vec<_>>(),
        "groups": st.groups.iter().map(|g| json!({ "key": g.key, "tabs": g.tabs })).collect::<Vec<_>>(),
        "pending": st.pending,
        "keys": st.keys.bound,
        "bookmarks": st.pages.bookmarks.len(),
        "history": st.pages.history.len(),
        "downloads": st.pages.downloads.len(),
        "warm": warm::state(app),
        "address": addr::state(app),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The signed package belongs to the sources (scripts/sign-browser-ext.sh ran after a change).
    #[test]
    fn extension_is_signed() {
        let worker = include_str!("../../../assets/browser-ext/sw.js");
        let hash = fnv(format!("{MANIFEST}{worker}").as_bytes());
        let signed = include_str!("../../../assets/browser-ext/dist/source.hash");
        assert_eq!(signed.trim(), format!("{hash:016x} {}", built()), "run scripts/sign-browser-ext.sh");
        assert!(include_str!("../../../assets/browser-ext/dist/update.xml").contains(ID));
        assert!(include_str!("../../../contrib/browser/luneo.json").contains(ID));
    }

    #[test]
    fn addresses() {
        assert_eq!(address("github.com").as_deref(), Some("https://github.com"));
        assert_eq!(address("en.wikipedia.org/wiki/Moon").as_deref(), Some("https://en.wikipedia.org/wiki/Moon"));
        assert_eq!(address("localhost:8080").as_deref(), Some("http://localhost:8080"));
        assert_eq!(address("https://x.y/z").as_deref(), Some("https://x.y/z"));
        assert_eq!(address("firefox"), None);
        assert_eq!(address("v1.2"), None);
        assert_eq!(address("notes.txt"), None);
        assert_eq!(address("Heise.DE"), Some("https://Heise.DE".into()));
        assert_eq!(address("two words.com"), None);
    }

    #[test]
    fn hosts() {
        assert_eq!(host("https://www.github.com/a?b"), "github.com");
        assert_eq!(host("http://user@example.org:8080/x"), "example.org");
        assert_eq!(host("chrome://newtab/"), "newtab");
        assert_eq!(site_of("chrome://newtab/"), "New tab");
        assert_eq!(site_of("file:///home/user/a/notes.html"), "notes.html");
    }
}
