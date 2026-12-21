//! Links through luneo (Setup → Default apps, `desktop.fast_links`, default on; KC 2026-12-21):
//! with Chrome as the web browser, http and https links from other apps go to `luneo url`, which
//! hands them to luneo's extension (page on screen ~65 ms after the click instead of ~145 ms for
//! a new `google-chrome-stable` process); without luneod or the extension it starts Chrome itself.
//!
//! luneo writes a hidden `luneo-links.desktop` and makes it the default of
//! `x-scheme-handler/http` and `https` only: `text/html` and the Setup row keep the browser. Off,
//! another browser chosen, or Chrome gone: the two schemes go back to the `text/html` app.
//! A guest desktop leaves the user's lists alone (only with `LUNEO_LINKS_TEST` and its own
//! XDG_CONFIG_HOME / XDG_DATA_HOME).

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::app::App;

pub const ID: &str = "luneo-links.desktop";
const SCHEMES: [&str; 2] = ["x-scheme-handler/http", "x-scheme-handler/https"];

fn allowed() -> bool {
    std::env::var_os("LUNEO_GUEST").is_none() || std::env::var_os("LUNEO_LINKS_TEST").is_some()
}

/// Chrome or Chromium (luneo's extension runs only there).
fn is_chrome(id: &str) -> bool {
    id.starts_with("google-chrome") || id.starts_with("chromium") || id == "com.google.Chrome.desktop"
}

fn file() -> PathBuf {
    let data = match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"),
    };
    data.join("applications").join(ID)
}

fn entry() -> String {
    let bin = crate::binds::luneo_bin();
    format!(
        "[Desktop Entry]\nType=Application\nName=luneo links\nComment=Opens web links in Chrome through luneo\n\
         Exec={bin} url %u\nNoDisplay=true\nMimeType=x-scheme-handler/http;x-scheme-handler/https;\n"
    )
}

/// Brings the http/https defaults in line with the setting and the chosen browser (luneod start,
/// a config change, a browser chosen in Setup).
pub fn sync(app: &mut App) {
    if !allowed() {
        return;
    }
    let browser = crate::setup_apps::current(app, "text/html");
    let ours = |app: &App| SCHEMES.iter().any(|m| crate::setup_apps::current(app, m).as_deref() == Some(ID));
    let want = app.core.config.desktop.fast_links && browser.as_deref().is_some_and(is_chrome);
    if want {
        let f = file();
        let text = entry();
        if std::fs::read_to_string(&f).ok().as_deref() != Some(text.as_str()) {
            if let Some(d) = f.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            if let Err(e) = std::fs::write(&f, text) {
                eprintln!("luneod: links: {}: {e}", f.display());
                return;
            }
        }
        if SCHEMES.iter().all(|m| crate::setup_apps::current(app, m).as_deref() == Some(ID)) {
            return;
        }
        let set: BTreeMap<String, Option<String>> = SCHEMES.iter().map(|m| (m.to_string(), Some(ID.to_string()))).collect();
        match crate::setup_apps::write(&set) {
            Ok(_) => eprintln!("luneod: links: http/https open through luneo ({})", browser.unwrap_or_default()),
            Err(e) => eprintln!("luneod: links: {e}"),
        }
    } else if ours(app) {
        // Back to the browser (none: the schemes' own entries go, the system's apply).
        let set: BTreeMap<String, Option<String>> = SCHEMES.iter().map(|m| (m.to_string(), browser.clone())).collect();
        match crate::setup_apps::write(&set) {
            Ok(_) => eprintln!("luneod: links: http/https back to {}", browser.as_deref().unwrap_or("the system default")),
            Err(e) => eprintln!("luneod: links: {e}"),
        }
    }
}

/// Opens an http(s) `url` through luneo's extension when it is connected (luneo's own links:
/// chats, notifications, Setup); false: the caller opens it its own way.
pub fn via_extension(app: &mut App, url: &str) -> bool {
    let web = url.starts_with("http://") || url.starts_with("https://");
    web && super::connected(app) && super::open(app, url).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_ids() {
        assert!(is_chrome("google-chrome.desktop"));
        assert!(is_chrome("chromium.desktop"));
        assert!(!is_chrome("firefox.desktop"));
        assert!(!is_chrome(ID));
    }
}
