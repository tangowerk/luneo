//! Limited grants for external agents (B-187): what a connection's grant covers.
//!
//! `read` sees (screens, OCR, waits, accessibility, window list, clipboard, notifications) and
//! changes nothing; `testmonitor` sees and drives only the connection's own test monitor (programs
//! start there); `app` / `window` see and drive only the windows of one app (new dialogs and windows
//! of its process tree included) or one window and its dialogs; `desktop` is the whole desktop.
//! The agent asks for a scope (`luneo mcp --scope`, `access:request`); the user may only lower it in
//! the dialog. Without any grant desktop_state gives the structure only (no titles).

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::wmc::Window;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Read,
    TestMonitor,
    /// All windows of one app, by app id.
    App(String),
    /// One window (address `0x…`) and its dialogs.
    Window(String),
    Desktop,
}

/// The internal tool of `access:request`.
pub const ACCESS: &str = "access_request";

/// Tools that only look (MCP readOnlyHint), allowed under `read`.
fn reads(tool: &str) -> bool {
    super::surface::reads(tool)
}

/// Picture tools that take an image id instead of a place.
const IMAGE_TOOLS: &[&str] = &["screen_zoom", "screen_ocr", "screen_save", "screen_compare", "image_annotate"];
/// Picture tools that take a monitor or a window.
const PLACE_TOOLS: &[&str] = &["screen_capture", "screen_wait", "screen_contact_sheet", "screen_record"];
/// Tools that run nothing of their own (the steps of a sequence are checked one by one).
const NEUTRAL: &[&str] = &["wait", "sequence", ACCESS];

impl Scope {
    pub const ACCESS_TOOL: &'static str = ACCESS;

    /// `read`, `testmonitor`, `app:<app id>`, `window:<address>`, `desktop`.
    pub fn parse(s: &str) -> Result<Scope, String> {
        let s = s.trim();
        let (kind, arg) = match s.split_once(':') {
            Some((k, a)) => (k.trim(), Some(a.trim())),
            None => (s, None),
        };
        match (kind, arg) {
            ("read", None) => Ok(Scope::Read),
            ("testmonitor" | "test_monitor", None) => Ok(Scope::TestMonitor),
            ("desktop", None) => Ok(Scope::Desktop),
            ("app", Some(a)) if !a.is_empty() => Ok(Scope::App(a.to_string())),
            ("window", Some(w)) if w.starts_with("0x") && w.len() > 2 => Ok(Scope::Window(w.to_string())),
            ("app", _) => Err("scope app needs the app id: app:<app id> (desktop_state lists them)".into()),
            ("window", _) => Err("scope window needs the address: window:0x… (from desktop_state)".into()),
            _ => Err(format!("scope {s:?}: read, testmonitor, app:<app id>, window:<address> or desktop")),
        }
    }

    /// From an `access:request` call: `scope`, with `app` / `window` as separate parameters too.
    pub fn from_args(args: &Json) -> Result<Scope, String> {
        let s = args["scope"].as_str().ok_or("scope missing: read, testmonitor, app, window or desktop")?;
        match s.trim() {
            "app" => Scope::parse(&format!("app:{}", args["app"].as_str().unwrap_or(""))),
            "window" => Scope::parse(&format!("window:{}", args["window"].as_str().unwrap_or(""))),
            s => Scope::parse(s),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Scope::Read => "read".into(),
            Scope::TestMonitor => "testmonitor".into(),
            Scope::App(a) => format!("app:{a}"),
            Scope::Window(w) => format!("window:{w}"),
            Scope::Desktop => "desktop".into(),
        }
    }

    /// What the dialog says the agent may do.
    pub fn label(&self, app: &App) -> String {
        match self {
            Scope::Read => "see the screen (read only)".into(),
            Scope::TestMonitor => "use its own test monitor and run programs there as you".into(),
            Scope::App(a) => format!("use {a} (its windows only)"),
            Scope::Window(w) => match window(app, w) {
                Some(x) => format!("use the window {} \"{}\"", x.app_id, x.title.chars().take(40).collect::<String>()),
                None => format!("use window {w}"),
            },
            Scope::Desktop => "control the desktop".into(),
        }
    }

    /// A few words for the panel's agents column ("luneo: test monitor").
    pub fn short(&self) -> String {
        match self {
            Scope::Read => "luneo: reads screen".into(),
            Scope::TestMonitor => "luneo: test monitor".into(),
            Scope::App(a) => format!("luneo: {a}"),
            Scope::Window(_) => "luneo: one window".into(),
            Scope::Desktop => "luneo: desktop".into(),
        }
    }

    /// The dialog's details: what the scope covers.
    pub fn detail(&self) -> &'static str {
        match self {
            Scope::Read => "screenshots, OCR, accessibility, window titles, clipboard and notifications; no input, no changes",
            Scope::TestMonitor => "its own invisible test monitor; programs it starts there run as you, with your files and network (not sandboxed); nothing of your screens, settings or devices",
            Scope::App(_) => "screenshots of and input into that app's windows only (its dialogs too); nothing else",
            Scope::Window(_) => "screenshots of and input into that window and its dialogs only; nothing else",
            Scope::Desktop => {
                "screen, mouse, keyboard, apps and commands, notifications, messages, settings and the clipboard, without further questions (autostart, binds, templates, the terminal, default apps, Claude Code hooks, AI, dictation and WhatsApp settings still ask)"
            }
        }
    }

    /// Strictly narrower scopes the user may pick instead in the dialog (Tab).
    pub fn narrower(&self) -> Vec<Scope> {
        match self {
            Scope::Desktop => vec![Scope::TestMonitor, Scope::Read],
            _ => Vec::new(),
        }
    }

    /// Whether this scope already allows everything `other` would.
    pub fn covers(&self, app: &App, other: &Scope) -> bool {
        match (self, other) {
            (a, b) if a == b => true,
            (Scope::Desktop, _) => true,
            (Scope::App(a), Scope::Window(w)) => window(app, w).is_some_and(|x| &x.app_id == a),
            _ => false,
        }
    }

    /// Whether the agent may see (and, beyond `read`, drive) window `w`.
    pub fn sees(&self, app: &App, w: &Window) -> bool {
        match self {
            Scope::Read | Scope::Desktop => true,
            // Its test monitor's windows are in no window list (own_test_window, B-194).
            Scope::TestMonitor => false,
            Scope::App(a) => {
                &w.app_id == a || app.core.wm.windows.iter().any(|o| &o.app_id == a && descends(w.pid, o.pid))
            }
            Scope::Window(addr) => {
                let Some(main) = window(app, addr) else { return false };
                main.id == w.id || (w.floating && w.pid == main.pid && w.pid > 0)
            }
        }
    }

    pub fn sees_addr(&self, app: &App, addr: &str) -> bool {
        window(app, addr).is_some_and(|w| self.sees(app, w))
    }

    /// Whether notification texts and the clipboard are open to it.
    pub fn private_reads(&self) -> bool {
        matches!(self, Scope::Read | Scope::Desktop)
    }

    /// Whether the agent sees everything on the user's screens (window titles, panel, settings).
    pub fn whole_view(&self) -> bool {
        matches!(self, Scope::Read | Scope::Desktop)
    }
}

/// Whether `addr` is a window on the agent's own test monitor (B-194).
pub fn own_test_window(app: &App, client: u64, addr: &str) -> bool {
    let Some(m) = crate::capture::testmon::of_client(app, client) else { return false };
    app.core.wm.test_windows.iter().any(|t| t.output == m.name && crate::wmc::addr(t.id) == addr)
}

/// luneo-wm's window by address `0x…`.
pub fn window<'a>(app: &'a App, addr: &str) -> Option<&'a Window> {
    let id = u32::from_str_radix(addr.trim().strip_prefix("0x")?, 16).ok()?;
    app.core.wm.windows.iter().find(|w| w.id == id)
}

/// Whether process `pid` is `root` or started by it (parent chain, at most 32 steps).
fn descends(pid: i32, root: i32) -> bool {
    if pid <= 0 || root <= 0 {
        return false;
    }
    let mut p = pid;
    for _ in 0..32 {
        if p == root {
            return true;
        }
        match parent(p) {
            Some(q) if q > 1 && q != p => p = q,
            _ => return false,
        }
    }
    false
}

fn parent(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// What the user may pick in the grant dialog for an agent asking for `asked`: it and the
/// narrower ones; a connection that already has a grant and asks for more gets yes or no (a lower
/// pick could take away what it has).
pub fn options(app: &App, client: u64, asked: &Scope) -> Vec<Scope> {
    let mut all = vec![asked.clone()];
    if !app.cap.agent.grants.contains_key(&client) {
        all.extend(asked.narrower());
    }
    all
}

/// The narrowest scope a call needs (the dialog's proposal when the agent named none).
pub fn needed(app: &App, tool: &str, args: &Json) -> Scope {
    if reads(tool) {
        return Scope::Read;
    }
    if tool == crate::capture::testmon::TOOL {
        return Scope::TestMonitor;
    }
    if tool == ACCESS {
        return Scope::from_args(args).unwrap_or(Scope::Desktop);
    }
    let _ = app;
    Scope::Desktop
}

fn refuse(app: &App, scope: &Scope, tool: &str, why: &str) -> Result<(), String> {
    let _ = app;
    Err(format!(
        "not allowed with your access ({}): {tool} {why}. Ask for more with access:request (the user decides)",
        scope.name()
    ))
}

/// Whether `scope` allows calling `tool` with `args` (input tools: their target is checked again
/// once a ref is resolved, `check_input`).
pub fn check(app: &App, client: u64, scope: &Scope, tool: &str, args: &Json) -> Result<(), String> {
    if NEUTRAL.contains(&tool) || matches!(scope, Scope::Desktop) {
        return Ok(());
    }
    match scope {
        Scope::Read => {
            if reads(tool) {
                return Ok(());
            }
            refuse(app, scope, tool, "changes something")
        }
        Scope::TestMonitor => {
            let own = crate::capture::testmon::of_client(app, client).map(|m| m.name.clone());
            let mine = |o: Option<&str>| o.is_some() && o == own.as_deref();
            // A window on its test monitor (luneo_wm_v1 v27 test_window, B-194).
            let mine_win = |w: Option<&str>| w.is_some_and(|w| own_test_window(app, client, w));
            if tool == crate::capture::testmon::TOOL || crate::capture::control::is_tool(tool) {
                return Ok(());
            }
            if PLACE_TOOLS.contains(&tool) {
                let target = args["target"].as_str().unwrap_or(if args["window"].is_string() { "window" } else { "monitor" });
                if target == "monitor" && mine(args["output"].as_str()) || target == "window" && mine_win(args["window"].as_str()) {
                    return Ok(());
                }
                return refuse(app, scope, tool, "works on your test monitor only: pass output=<its name> (test_monitor status)");
            }
            if IMAGE_TOOLS.contains(&tool) {
                return image_ok(app, args, |src| match src {
                    crate::capture::agent::Src::Output(n) => mine(Some(n)),
                    crate::capture::agent::Src::Window(w) => mine_win(Some(w)),
                })
                .or_else(|e| refuse(app, scope, tool, &e));
            }
            if matches!(tool, "window_tree" | "window_find" | "window_act" | "window_close") {
                let w = args["window"].as_str().or_else(|| args["address"].as_str());
                if mine_win(w) {
                    return Ok(());
                }
                return refuse(app, scope, tool, "works on your test monitor's windows only: pass window=<address> (desktop_state lists them)");
            }
            if tool == "exec" {
                let ws = match args.get("monitor").unwrap_or(&args["workspace"]) {
                    Json::String(s) => Some(s.trim().to_string()),
                    _ => None,
                };
                if mine(ws.as_deref()) {
                    return Ok(());
                }
                return refuse(app, scope, tool, "starts programs on your test monitor only: pass monitor=<its name>");
            }
            refuse(app, scope, tool, "reaches beyond your test monitor")
        }
        Scope::App(_) | Scope::Window(_) => {
            if crate::capture::control::is_tool(tool) {
                return Ok(());
            }
            if PLACE_TOOLS.contains(&tool) {
                let target = args["target"].as_str().unwrap_or(if args["window"].is_string() { "window" } else { "monitor" });
                if target == "window" && args["window"].as_str().is_some_and(|w| scope.sees_addr(app, w)) {
                    return Ok(());
                }
                return refuse(app, scope, tool, "works on your allowed windows only: pass window=<address>");
            }
            if IMAGE_TOOLS.contains(&tool) {
                return image_ok(app, args, |src| matches!(src, crate::capture::agent::Src::Window(w) if scope.sees_addr(app, w)))
                    .or_else(|e| refuse(app, scope, tool, &e));
            }
            if matches!(tool, "window_tree" | "window_find" | "window_act" | "window_focus") {
                let w = args["window"].as_str().or_else(|| args["address"].as_str());
                if w.is_some_and(|w| scope.sees_addr(app, w)) {
                    return Ok(());
                }
                return refuse(app, scope, tool, "works on your allowed windows only: pass window=<address>");
            }
            refuse(app, scope, tool, "reaches beyond your allowed windows")
        }
        Scope::Desktop => Ok(()),
    }
}

/// The picture an image tool works on is one the scope may see (`file` inputs aren't pictures of
/// the desktop).
fn image_ok(app: &App, args: &Json, ok: impl Fn(&crate::capture::agent::Src) -> bool) -> Result<(), String> {
    let id = args["image"].as_u64().or_else(|| app.cap.agent.last_image());
    let Some(id) = id else {
        return if args["file"].is_string() { Ok(()) } else { Err("needs an image id".into()) };
    };
    if args["file"].is_string() && args["image"].is_null() {
        return Ok(());
    }
    let src = app.cap.agent.image(id).map(|i| i.map.src.clone()).ok_or_else(|| format!("no image {id}"))?;
    for r in [args["reference_image"].as_u64()].into_iter().flatten() {
        let rs = app.cap.agent.image(r).map(|i| i.map.src.clone()).ok_or_else(|| format!("no image {r}"))?;
        if !ok(&rs) {
            return Err(format!("image {r} shows something outside your access"));
        }
    }
    if ok(&src) { Ok(()) } else { Err(format!("image {id} shows something outside your access: capture what you may see and pass its image id")) }
}

/// Input tools once their place is known (refs resolved): every point lands in an allowed window
/// (app / window) or on the agent's own test monitor; keys go to an allowed window.
pub fn check_input(app: &App, client: u64, scope: &Scope, tool: &str, args: &Json) -> Result<(), String> {
    if matches!(scope, Scope::Desktop) {
        return Ok(());
    }
    let land = crate::capture::control::landing(app, client, tool, args).map_err(|e| format!("not done: {e}"))?;
    match scope {
        Scope::Read => refuse(app, scope, tool, "is input"),
        Scope::TestMonitor => {
            if land.release || land.test.is_some() {
                return Ok(());
            }
            refuse(app, scope, tool, if keys(tool) { "goes outside your test monitor: pass output=<its name>" } else { "lands outside your test monitor" })
        }
        Scope::App(_) | Scope::Window(_) => {
            if land.release {
                return Ok(());
            }
            if land.test.is_some() {
                return refuse(app, scope, tool, "lands on a test monitor");
            }
            if !land.wins.is_empty() && land.wins.iter().all(|w| w.as_deref().is_some_and(|w| scope.sees_addr(app, w))) {
                return Ok(());
            }
            refuse(app, scope, tool, if keys(tool) { "goes to a window outside your access: pass window=<address> of an allowed one" } else { "lands outside your allowed windows" })
        }
        Scope::Desktop => Ok(()),
    }
}

fn keys(tool: &str) -> bool {
    matches!(tool, "key_press" | "type_text" | "key_down")
}

/// The `access` tool (MCP group access, op request).
pub fn tool() -> Json {
    json!({
        "name": ACCESS,
        "description": "Ask the user for another access for this connection (asked on screen; they may grant less, never more). scope: read (look only: screen, OCR, accessibility, titles, clipboard, notifications), testmonitor (only your test monitor; exec monitor=<its name>), app (app = app id: its windows only), window (window = address: it and its dialogs), desktop (everything). project and reason are required: the user decides knowing what for. Without scope: your current access.",
        "inputSchema": { "type": "object", "properties": {
            "scope": { "type": "string", "enum": ["read", "testmonitor", "app", "window", "desktop"] },
            "app": { "type": "string" },
            "window": { "type": "string" },
            "project": { "type": "string", "description": "the project you work in" },
            "reason": { "type": "string", "description": "one short sentence: what you need it for" },
        } },
    })
}

/// The access line of desktop_state and `access:request` without scope.
pub fn status(app: &App, client: u64) -> String {
    match app.cap.agent.grants.get(&client) {
        Some(g) => format!("Your access: {}: {}.", g.scope.name(), g.scope.label(app)),
        None => "Your access: none yet (desktop_state shows the structure only, no titles; ask with access:request giving scope, project and reason).".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_names() {
        for s in ["read", "testmonitor", "desktop", "app:firefox", "window:0x2a"] {
            assert_eq!(Scope::parse(s).unwrap().name(), s);
        }
        assert_eq!(Scope::parse("test_monitor").unwrap(), Scope::TestMonitor);
        assert!(Scope::parse("app").is_err());
        assert!(Scope::parse("window:12").is_err());
        assert!(Scope::parse("root").is_err());
        let a = json!({ "scope": "app", "app": "org.gnome.Nautilus" });
        assert_eq!(Scope::from_args(&a).unwrap(), Scope::App("org.gnome.Nautilus".into()));
    }

    #[test]
    fn only_desktop_lowers() {
        assert_eq!(Scope::Desktop.narrower(), vec![Scope::TestMonitor, Scope::Read]);
        assert!(Scope::Read.narrower().is_empty());
        assert!(Scope::App("x".into()).narrower().is_empty());
    }

    #[test]
    fn read_tools_are_annotated_read_only() {
        for t in ["screen_capture", "window_tree", "clipboard_read", "notifications"] {
            assert!(reads(t), "{t}");
        }
        for t in ["mouse_click", "exec", "config_set", "clipboard_set"] {
            assert!(!reads(t), "{t}");
        }
    }

    #[test]
    fn descends_from_itself_only_with_real_pids() {
        let me = std::process::id() as i32;
        assert!(descends(me, me));
        assert!(!descends(0, me));
        assert!(descends(me, parent(me).unwrap()));
    }
}
