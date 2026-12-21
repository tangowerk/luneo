//! Chrome as luneo's page engine (B-199 step 4, SPEC "B-199 step 4 Chrome"): luneo's extension
//! (assets/browser-ext, built into luneod) gives every tab a window of its own without Chrome's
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
pub mod links;
pub mod pages;
pub mod warm;

/// The Native Messaging host's name (the extension asks for it).
pub const HOST: &str = "dev.luneo.browser";
const MANIFEST: &str = include_str!("../../../assets/browser-ext/manifest.json");
const WORKER: &str = include_str!("../../../assets/browser-ext/sw.js");

#[derive(Default)]
pub struct State {
    /// The extension's id (from its key, made once per user).
    pub ext: Option<String>,
    /// The extension is connected (its last hello).
    connected: bool,
    /// The IPC clients the extension's Native Messaging hosts talk through: when the last one goes
    /// (Chrome ended), the extension is gone too.
    hosts: std::collections::HashSet<u64>,
    /// The version luneod wrote (`install_files`): an older one running is told to reload.
    built: Option<String>,
    /// A reload was asked for this version already (no loop if Chrome keeps an old copy).
    reload_asked: Option<String>,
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

/// Where luneod puts the extension (with this user's key in its manifest).
pub fn ext_dir() -> PathBuf {
    data_home().join("luneo/browser-ext")
}

fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

/// A Chrome extension id: the first 16 bytes of the public key's SHA-256, each nibble as a–p.
fn ext_id(digest: &[u8]) -> String {
    digest.iter().take(16).flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect()
}

fn run(cmd: &mut std::process::Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{cmd:?}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

/// The key's public half (DER) and the id it gives; the key is made the first time.
fn key(dir: &Path) -> Result<(String, String), String> {
    let pem = dir.join("key.pem");
    if !pem.exists() {
        run(crate::spawn::command("openssl").args(["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out"]).arg(&pem))?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&pem, std::fs::Permissions::from_mode(0o600));
    }
    let der = run(crate::spawn::command("openssl").args(["pkey", "-pubout", "-outform", "DER", "-in"]).arg(&pem))?;
    let tmp = dir.join(".pub.der");
    std::fs::write(&tmp, &der).map_err(|e| e.to_string())?;
    let digest = run(crate::spawn::command("openssl").args(["dgst", "-sha256", "-binary"]).arg(&tmp));
    let _ = std::fs::remove_file(&tmp);
    Ok((base64(&der), ext_id(&digest?)))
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

/// The extension in its folder (manifest with this user's key) and the Native Messaging host
/// manifests for Google Chrome and Chromium. Returns the extension's id and version.
fn install_files() -> Result<(String, String), String> {
    let dir = ext_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (public, id) = key(&dir)?;
    let mut m: Json = serde_json::from_str(MANIFEST).map_err(|e| e.to_string())?;
    m["key"] = json!(public);
    // Chromium keeps an unpacked extension's worker script cached by its name and refuses one
    // whose version did not rise: a new worker gets a new name and the next version.
    let hash = fnv(format!("{MANIFEST}{WORKER}").as_bytes());
    let worker = format!("sw-{hash:016x}.js");
    m["background"]["service_worker"] = json!(worker);
    let stamp = dir.join("build");
    let (old, n) = std::fs::read_to_string(&stamp)
        .ok()
        .and_then(|s| {
            let (h, n) = s.trim().split_once(' ')?;
            Some((u64::from_str_radix(h, 16).ok()?, n.parse::<u32>().ok()?))
        })
        .unwrap_or((0, 0));
    let n = if old == hash { n } else { n + 1 };
    write_if_changed(&stamp, &format!("{hash:016x} {n}\n"))?;
    let version = format!("{}.{n}", m["version"].as_str().unwrap_or("0.1"));
    m["version"] = json!(version);
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("sw") && n.ends_with(".js") && n != worker {
            let _ = std::fs::remove_file(e.path());
        }
    }
    write_if_changed(&dir.join(&worker), WORKER)?;
    write_if_changed(&dir.join("manifest.json"), &serde_json::to_string_pretty(&m).unwrap_or_default())?;
    // `luneo` lies next to luneod.
    let luneo = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("luneo"))).unwrap_or_else(|| PathBuf::from("luneo"));
    let host = json!({
        "name": HOST,
        "description": "luneo: shows browser tabs as apps",
        "path": luneo,
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{id}/")],
    });
    let text = serde_json::to_string_pretty(&host).unwrap_or_default();
    // A guest desktop (LUNEO_GUEST) shares the user's config folder: its hosts stay in its own data.
    let base = if std::env::var_os("LUNEO_GUEST").is_some() { dir.join("hosts") } else { config_home() };
    for browser in ["google-chrome", "chromium"] {
        write_if_changed(&base.join(browser).join("NativeMessagingHosts").join(format!("{HOST}.json")), &text)?;
    }
    Ok((id, version))
}

/// At start: the extension's files are in place (made once, then kept in step with luneod).
pub fn setup(app: &mut App) {
    pages::setup(app);
    match install_files() {
        Ok((id, version)) => {
            app.ui.browser.ext = Some(id);
            app.ui.browser.built = Some(version);
        }
        Err(e) => eprintln!("luneod: browser extension: {e}"),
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
            // Chrome keeps an unpacked extension as it loaded it: an older one reloads itself from
            // the files luneod wrote (once per version; a copy that doesn't know "reload" ignores it).
            let running = msg["version"].as_str().unwrap_or("").to_string();
            if let Some(built) = st.built.clone()
                && running != built
                && st.reload_asked.as_deref() != Some(built.as_str())
            {
                st.reload_asked = Some(built);
                crate::ipc::broadcast(app, "browser.cmd", json!({ "cmd": "reload-extension" }));
            }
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
                // Its popups close with it (KC, step 4 grill); its tabs stay (B-217).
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
        "error" => eprintln!("luneod: browser extension: {}: {}", msg["where"].as_str().unwrap_or("?"), msg["message"].as_str().unwrap_or("?")),
        _ => {}
    }
    match_windows(app);
    crate::frame::touch(app);
    // The start page names browser apps by their site: again once a tab is known or changed.
    if crate::card::is_open(app) {
        crate::overview::refresh(app);
        crate::card::refresh(app);
    }
    crate::card::shadow::touch(app);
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

/// Tab `tab` joins the app of tab `op`: right after it and the tabs it opened before (a link), or
/// at the end (`append`, Ctrl+T). An app without tabs yet gets its group, keyed by its site.
fn join(st: &mut State, tab: i64, op: i64, append: bool, key: String) {
    let gi = match st.groups.iter().position(|g| g.tabs.contains(&op)) {
        Some(i) => i,
        None => {
            st.groups.push(Group { tabs: vec![op], key });
            st.groups.len() - 1
        }
    };
    let tabs = &st.tabs;
    let g = &mut st.groups[gi];
    g.tabs.retain(|t| *t != tab);
    let at = if append {
        g.tabs.len()
    } else {
        let mut i = g.tabs.iter().position(|t| *t == op).map_or(g.tabs.len(), |i| i + 1);
        while i < g.tabs.len() && tabs.get(&g.tabs[i]).and_then(|t| t.opener) == Some(op) {
            i += 1;
        }
        i
    };
    g.tabs.insert(at, tab);
}

/// A tab closed: it leaves its app's tabs. When it was the one shown, its neighbour shows (the
/// next, at the end the one before), as in Chrome.
fn tab_gone(app: &mut App, id: i64, gone: Option<Tab>) {
    let st = &mut app.ui.browser;
    let Some(gi) = st.groups.iter().position(|g| g.tabs.contains(&id)) else { return };
    let at = st.groups[gi].tabs.iter().position(|t| *t == id).unwrap_or(0);
    st.groups[gi].tabs.remove(at);
    if st.groups[gi].tabs.is_empty() {
        st.groups.remove(gi);
        return;
    }
    let shown = gone.and_then(|t| st.wins.get(&t.window).copied()).is_some_and(|w| app.core.wm.apps.contains(&w));
    if shown {
        let g = &app.ui.browser.groups[gi];
        let next = g.tabs[at.min(g.tabs.len() - 1)];
        if let Some(w) = window_of_tab(app, next) {
            crate::wmc::show_tab(app, w);
        }
    }
}

/// The luneo-wm window showing Chrome tab `tab`.
pub fn window_of_tab(app: &App, tab: i64) -> Option<u32> {
    let st = &app.ui.browser;
    st.wins.get(&st.tabs.get(&tab)?.window).copied()
}

/// The tabs of the app luneo-wm window `win` belongs to (shown or hidden tab), in order: Chrome tab
/// id and luneo-wm window (None while Chrome's window isn't matched yet). Empty: no tabs.
pub fn tabs_of(app: &App, win: u32) -> Vec<(i64, Option<u32>)> {
    let Some((tab, _)) = tab_of(app, win) else { return Vec::new() };
    let st = &app.ui.browser;
    let Some(g) = st.groups.iter().find(|g| g.tabs.contains(&tab)) else { return Vec::new() };
    g.tabs.iter().map(|t| (*t, window_of_tab(app, *t))).collect()
}

/// Shows the app's next (`dir` 1) or previous (-1) tab, round (Ctrl+Tab, Ctrl+Shift+Tab).
pub fn cycle(app: &mut App, win: u32, dir: i32) {
    let tabs = tabs_of(app, win);
    let Some(at) = tabs.iter().position(|(_, w)| *w == Some(win)) else { return };
    let n = tabs.len() as i32;
    if n < 2 {
        return;
    }
    let next = tabs[(at as i32 + dir).rem_euclid(n) as usize].1;
    if let Some(w) = next {
        crate::wmc::show_tab(app, w);
    }
}

/// Closes the tab luneo-wm window `win` shows (Ctrl+W, a row's ×): its neighbour shows first, so
/// the app doesn't jump to another tab on the way. The last tab closes the app.
pub fn close_tab(app: &mut App, win: u32) {
    let tabs = tabs_of(app, win);
    if let Some(at) = tabs.iter().position(|(_, w)| *w == Some(win))
        && app.core.wm.apps.contains(&win)
        && tabs.len() > 1
    {
        let next = if at + 1 < tabs.len() { at + 1 } else { at - 1 };
        if let Some(w) = tabs[next].1 {
            crate::wmc::show_tab(app, w);
        }
    }
    tab_cmd(app, win, "close");
}

/// Opens `url` as a new tab at the end of the app of window `win` (Ctrl+T, Enter), shown.
pub fn open_tab(app: &mut App, win: u32, url: &str) -> Result<(), String> {
    match tab_of(app, win) {
        Some((tab, _)) if app.ui.browser.connected => {
            cmd(app, json!({ "cmd": "open", "url": url, "opener": tab }));
            Ok(())
        }
        _ => open(app, url),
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

/// The group of the tab a window shows.
fn group_of(app: &App, w: u32) -> Option<&Group> {
    let (tab, _) = tab_of(app, w)?;
    app.ui.browser.groups.iter().find(|g| g.tabs.contains(&tab))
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

/// luneo's extension is connected (its last hello).
pub fn connected(app: &App) -> bool {
    app.ui.browser.connected
}

/// Opens `url` as a new app: through the extension, else by starting the browser with it (the
/// extension gives its tab a window of its own once it runs).
pub fn open(app: &mut App, url: &str) -> Result<(), String> {
    if app.ui.browser.connected {
        cmd(app, json!({ "cmd": "open", "url": url }));
        return Ok(());
    }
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

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
    }

    #[test]
    fn ids_use_a_to_p() {
        assert_eq!(ext_id(&[0x01, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 9]), "abpoaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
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
