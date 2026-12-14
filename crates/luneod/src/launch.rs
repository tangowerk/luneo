//! Bind helpers (M10): launch-or-focus and "open here" (the focused terminal's directory).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::app::App;

/// Window classes of terminals whose shell directory "open here" uses.
const TERMINALS: &[&str] =
    &["foot", "footclient", "alacritty", "kitty", "com.mitchellh.ghostty", "org.wezfurlong.wezterm", "xterm", "konsole"];

/// Process ids by parent (from /proc).
pub fn children() -> HashMap<i64, Vec<i64>> {
    let mut map: HashMap<i64, Vec<i64>> = HashMap::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return map };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i64>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // Field 4 after the parenthesised command name (which may contain spaces).
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 1..]) else { continue };
        if let Some(ppid) = rest.split_whitespace().nth(1).and_then(|s| s.parse::<i64>().ok()) {
            map.entry(ppid).or_default().push(pid);
        }
    }
    map
}

pub(crate) fn comm(pid: i64) -> String {
    std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Terminal helpers that are not what runs in it (kitty's `kitten __watch_conf__` is newer
/// than the shell).
fn helper(pid: i64) -> bool {
    comm(pid).starts_with("kitten")
}

/// The newest process along the chain below `pid` (skipping terminal helpers): the shell, or
/// what runs in it.
pub(crate) fn leaf(kids: &HashMap<i64, Vec<i64>>, pid: i64) -> Vec<i64> {
    let mut chain = vec![pid];
    let mut cur = pid;
    for _ in 0..16 {
        let Some(next) = kids.get(&cur).and_then(|k| k.iter().copied().filter(|p| !helper(*p)).max()) else { break };
        cur = next;
        chain.push(cur);
    }
    chain
}

pub(crate) fn cwd(pid: i64) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

/// Working directory of the newest leaf process below `pid` (the shell, or what runs in it).
fn leaf_cwd(pid: i64) -> Option<PathBuf> {
    leaf(&children(), pid).into_iter().rev().find_map(cwd).filter(|d| d.is_dir())
}

/// The class pattern of `terminal-tag` in assets/hypr/defaults.toml (a test keeps them equal).
const TERMINAL_TAG_CLASS: &str = r"(Alacritty|kitty|com.mitchellh.ghostty|foot|org\.codeberg\.dnkl\.foot|wezterm|TUI\..*)";

/// Whether a window of this class carries Hyprland's `terminal` tag: the `terminal-tag` rule of the
/// defaults (unless `[[hypr.window_rule]]` of that name replaces or disables it) or a rule of the
/// user's that adds the tag by class. luneo-wm has no tags and asks this instead (desktop.key);
/// `rules` is `[hypr] window_rule` of luneo.toml.
pub fn has_terminal_tag(class: &str, rules: Option<&toml::Value>) -> bool {
    let full = |pat: &str| regex_lite::Regex::new(&format!("^(?:{pat})$")).is_ok_and(|r| r.is_match(class));
    let rules = rules.and_then(toml::Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let named = |r: &toml::Value| r.get("name").and_then(toml::Value::as_str) == Some("terminal-tag");
    let mut tagged = !rules.iter().any(named) && full(TERMINAL_TAG_CLASS);
    for r in rules.iter().filter(|r| r.get("enabled").and_then(toml::Value::as_bool) != Some(false)) {
        let adds = r.get("tag").and_then(toml::Value::as_str).is_some_and(|t| t.trim_start_matches('+') == "terminal");
        let pat = r.get("match").and_then(|m| m.get("class")).and_then(toml::Value::as_str);
        if adds && pat.is_some_and(full) {
            tagged = true;
        }
    }
    tagged || is_terminal(class)
}

pub fn is_terminal(class: &str) -> bool {
    TERMINALS.contains(&class.to_lowercase().as_str())
}

/// What a terminal window is working on (M11b, B-012): "Claude Code · <dir>" when a Claude Code
/// session runs anywhere below it, else the directory of the newest process in it. `kids` from
/// `children()` (read once per refresh).
pub fn identity(kids: &HashMap<i64, Vec<i64>>, pid: i64) -> Option<String> {
    let short = |d: &std::path::Path| {
        let s = d.to_string_lossy().to_string();
        match std::env::var("HOME") {
            Ok(h) if !h.is_empty() && s.starts_with(&h) => format!("~{}", &s[h.len()..]),
            _ => s,
        }
    };
    let mut stack = vec![(pid, 0)];
    while let Some((p, depth)) = stack.pop() {
        if p != pid && comm(p) == "claude" {
            return cwd(p).map(|d| format!("Claude Code · {}", short(&d)));
        }
        if depth < 12 {
            stack.extend(kids.get(&p).into_iter().flatten().map(|k| (*k, depth + 1)));
        }
    }
    leaf(kids, pid).into_iter().rev().find_map(cwd).filter(|d| d.is_dir()).map(|d| short(&d))
}

/// The focused terminal's directory, if a terminal has the focus.
pub fn focused_dir(app: &App) -> Option<PathBuf> {
    if crate::wmc::on(app) {
        let st = &app.core.wm;
        let w = st.windows.iter().find(|w| w.id == st.focus.0 && w.pid > 0 && is_terminal(&w.app_id))?;
        return leaf_cwd(w.pid as i64);
    }
    let h = app.core.hypr.as_ref()?;
    let addr = h.model.active_window.as_ref()?.address.clone();
    let c = h.clients().ok()?.into_iter().find(|c| c.address == addr)?;
    if !TERMINALS.contains(&c.class.to_lowercase().as_str()) || c.pid <= 0 {
        return None;
    }
    leaf_cwd(c.pid)
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// What `run` did.
pub enum Done {
    Focused(String),
    Restored(String),
    Started(Option<PathBuf>),
}

/// Focuses (or restores, if minimized) the most recently focused mapped window whose class
/// `matches`; `None` when there is none.
/// `new_if_focused`: None when that window has the focus already (the caller starts another).
pub fn focus_existing(app: &mut App, matches: impl Fn(&App, &str) -> bool, new_if_focused: bool, dry: bool) -> Result<Option<Done>, String> {
    if crate::wmc::on(app) {
        // luneo-wm: by app_id (X11: class); focusing a minimized window brings it back.
        let st = &app.core.wm;
        let Some(w) = crate::wmc::recent_window(st, |id| matches(app, id)) else { return Ok(None) };
        if new_if_focused && st.focus.0 == w.id {
            return Ok(None);
        }
        let label = format!("{} \"{}\"", w.app_id, w.title);
        let (id, minimized) = (w.id, w.minimized);
        if !dry {
            crate::wmc::focus_window_for(app, id);
        }
        return Ok(Some(if minimized { Done::Restored(label) } else { Done::Focused(label) }));
    }
    let h = app.core.hypr.as_ref().ok_or("no Hyprland connection")?;
    let found = h
        .clients()?
        .into_iter()
        .filter(|c| c.mapped && matches(app, &c.class))
        .min_by_key(|c| if c.focus_history < 0 { i64::MAX } else { c.focus_history });
    let Some(c) = found else { return Ok(None) };
    // Its window has the focus already: start another one instead.
    if new_if_focused && c.focus_history == 0 && c.workspace.name != crate::minimize::WS {
        return Ok(None);
    }
    let label = format!("{} \"{}\"", c.class, c.title);
    if c.workspace.name == crate::minimize::WS {
        if !dry {
            crate::minimize::restore(app, Some(&c.address), false)?;
        }
        return Ok(Some(Done::Restored(label)));
    }
    if !dry {
        h.dispatch(&format!("hl.dsp.focus({{ window = \"address:{}\" }})", c.address))?;
    }
    Ok(Some(Done::Focused(label)))
}

/// Focuses (or restores) the most recent window whose class matches `focus`, else starts
/// `command`, in the focused terminal's directory when `here` is set.
pub fn run(app: &mut App, command: &str, focus: Option<&str>, here: bool, dry: bool) -> Result<Done, String> {
    if let Some(pat) = focus {
        let re = regex_lite::Regex::new(pat).map_err(|e| format!("focus pattern: {e}"))?;
        if let Some(done) = focus_existing(app, |_, class| re.is_match(class), false, dry)? {
            return Ok(done);
        }
    }
    let dir = if here { focused_dir(app) } else { None };
    let command = &crate::spawn::terminal_cmd(command);
    if !dry {
        let line = match (&dir, here) {
            (Some(d), _) => format!("cd {} && exec {command}", sh_quote(&d.to_string_lossy())),
            (None, true) => format!("cd && exec {command}"),
            (None, false) => command.to_string(),
        };
        crate::ui::exec(app, &line)?;
    }
    Ok(Done::Started(dir))
}

#[cfg(test)]
mod tests {
    #[test]
    fn terminal_tag_follows_the_rule_in_the_defaults() {
        let defaults = include_str!("../../../assets/hypr/defaults.toml");
        let pat = format!("class = '{TERMINAL_TAG_CLASS}'");
        assert!(defaults.contains(&pat), "TERMINAL_TAG_CLASS differs from terminal-tag in assets/hypr/defaults.toml");
        for c in ["kitty", "foot", "org.codeberg.dnkl.foot", "wezterm", "TUI.btop", "Alacritty"] {
            assert!(has_terminal_tag(c, None), "{c}");
        }
        for c in ["firefox", "TUI", "my-kitty", "footprint"] {
            assert!(!has_terminal_tag(c, None), "{c}");
        }
    }

    #[test]
    fn user_rules_add_replace_or_disable_the_tag() {
        let rules = |s: &str| s.parse::<toml::Table>().unwrap().remove("window_rule").unwrap();
        let add = rules("[[window_rule]]\nname = 'mine'\ntag = '+terminal'\nmatch = { class = 'my-term.*' }");
        assert!(has_terminal_tag("my-term-2", Some(&add)));
        assert!(has_terminal_tag("kitty", Some(&add)), "defaults stay");
        let other = rules("[[window_rule]]\nname = 'x'\ntag = '+big'\nmatch = { class = 'my-term.*' }");
        assert!(!has_terminal_tag("my-term", Some(&other)));
        let replaced = rules("[[window_rule]]\nname = 'terminal-tag'\ntag = '+terminal'\nmatch = { class = 'only-this' }");
        assert!(has_terminal_tag("only-this", Some(&replaced)));
        assert!(!has_terminal_tag("TUI.btop", Some(&replaced)), "replaced rule: no default pattern");
        let off = rules("[[window_rule]]\nname = 'terminal-tag'\nenabled = false");
        assert!(!has_terminal_tag("TUI.btop", Some(&off)));
    }

    use super::*;

    #[test]
    fn leaf_cwd_follows_newest_child() {
        let mut child = crate::spawn::command("sh").arg("-c").arg("cd /tmp && sleep 5").spawn().unwrap();
        // The shell needs a moment to cd and start sleep: poll (bounded) instead of one fixed wait.
        let want = Some(std::path::PathBuf::from("/tmp"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut d = leaf_cwd(std::process::id() as i64);
        while d != want && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
            d = leaf_cwd(std::process::id() as i64);
        }
        child.kill().ok();
        child.wait().ok();
        assert_eq!(d, want);
    }
}
