//! Chrome's launcher entry without its tabbed window: Chrome would open a window with tab strip and
//! toolbar, and the extension takes the tab out only after its settle time (400 ms, sw.js), so that
//! window flashed up first. Connected, the extension makes the plain window itself. Chrome not
//! running yet: the warm one (warm.rs, no window) starts and the page opens once its extension says
//! hello; if it doesn't within [`WAIT`], the browser starts the ordinary way.

use std::time::Duration;

use calloop::timer::{TimeoutAction, Timer};

use crate::app::App;

/// Chrome's new tab page (what its launcher entry opens).
const BLANK: &str = "chrome://newtab/";
/// How long a page waits for the extension of a Chrome that is starting.
const WAIT: Duration = Duration::from_millis(2500);

#[derive(Default)]
pub struct State {
    /// Pages waiting for the extension's hello.
    waiting: Vec<String>,
    /// Counts the waits: an older timer leaves a newer one alone.
    turn: u32,
}

/// Whether a launcher entry (its Exec line and the action chosen) just opens a new window of the
/// browser luneo drives. Entries with switches (another profile, incognito) start as they are.
pub fn handles(exec: &str, action: Option<&str>) -> bool {
    super::program().is_some_and(|p| plain(exec, p)) && matches!(action, None | Some("new-window"))
}

fn plain(exec: &str, program: &str) -> bool {
    let mut words = exec.split_whitespace().filter(|w| !w.starts_with('%'));
    let Some(first) = words.next() else { return false };
    let bin = first.trim_matches('"').rsplit('/').next().unwrap_or("");
    let family = |b: &str| b.strip_suffix("-stable").unwrap_or(b).to_string();
    words.next().is_none() && family(bin) == family(program)
}

/// A new, empty browser window through the extension. False: the caller starts the browser.
pub fn blank(app: &mut App) -> bool {
    if super::connected(app) {
        return super::open(app, BLANK).is_ok();
    }
    wait(app, BLANK)
}

/// Ctrl+N in a browser app: a new browser window, the ordinary way when there is no other.
pub fn window(app: &mut App) {
    if !blank(app)
        && let Err(e) = super::start(app, BLANK)
    {
        eprintln!("luneod: browser: {e}");
    }
}

/// The extension isn't connected: `url` waits for it when a warm Chrome is starting (or starts
/// now) and the extension is loaded in it.
pub fn wait(app: &mut App, url: &str) -> bool {
    if !app.core.config.desktop.browser_apps {
        return false;
    }
    // The test profile of a guest isn't among the user's: there the timeout decides.
    if std::env::var_os("LUNEO_GUEST").is_none() && !luneo_proto::doctor::browser_ext_loaded(super::ID) {
        return false;
    }
    if !super::warm::now(app, WAIT) {
        return false;
    }
    let st = &mut app.ui.browser.launch;
    st.waiting.push(url.to_string());
    st.turn += 1;
    let turn = st.turn;
    let _ = app.handle().insert_source(Timer::from_duration(WAIT), move |_, _, app: &mut App| {
        if app.ui.browser.launch.turn == turn {
            for url in std::mem::take(&mut app.ui.browser.launch.waiting) {
                eprintln!("luneod: browser: no extension after {} ms, starting the browser itself", WAIT.as_millis());
                if let Err(e) = super::start(app, &url) {
                    eprintln!("luneod: browser: {e}");
                }
            }
        }
        TimeoutAction::Drop
    });
    true
}

/// The extension said hello: the waiting pages open.
pub fn connected(app: &mut App) {
    for url in std::mem::take(&mut app.ui.browser.launch.waiting) {
        let _ = super::open(app, &url);
    }
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn plain_entries() {
        assert!(plain("/usr/bin/google-chrome-stable %U", "google-chrome-stable"));
        assert!(plain("google-chrome", "google-chrome-stable"));
        assert!(plain("/usr/bin/chromium %U", "chromium"));
        assert!(!plain("/usr/bin/chromium %U", "google-chrome-stable"), "the other browser");
        assert!(!plain("/usr/bin/google-chrome-stable --incognito", "google-chrome-stable"));
        assert!(!plain("/usr/bin/google-chrome-beta %U", "google-chrome-stable"));
        assert!(!plain("/usr/bin/flatpak run com.google.Chrome", "google-chrome-stable"));
        assert!(!plain("", "chromium"));
    }
}
