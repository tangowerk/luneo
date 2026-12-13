//! luneo.toml `[[window_rule]]` (W8): windows matched by app_id (X11: class) and title get an
//! island, an output, fullscreen, floating or a size when they are placed. A title that changes
//! during the first `LATE` (as Hyprland's initial title: many apps set their real title only after
//! mapping) is matched again and what changed is applied then.

use std::time::Duration;

use luneo_wmconf::WmConfig;

/// How long after placement a title change is matched again.
pub const LATE: Duration = Duration::from_millis(1000);
/// How long luneod's island routing must not move a window a rule put on its island.
pub const KEEP: Duration = Duration::from_millis(2000);

/// What the matching rules say: the first enabled rule that sets an effect decides it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effects {
    pub island: Option<String>,
    pub output: Option<String>,
    pub fullscreen: Option<bool>,
    pub floating: Option<bool>,
    pub size: Option<(i32, i32)>,
    /// Names of the rules that matched (log).
    pub names: Vec<String>,
}

impl Effects {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

pub fn effects(cfg: &WmConfig, app_id: &str, title: &str) -> Effects {
    let mut e = Effects::default();
    for r in cfg.rules_for(app_id, title) {
        e.island = e.island.take().or_else(|| r.island.clone());
        e.output = e.output.take().or_else(|| r.output.clone());
        e.fullscreen = e.fullscreen.or(r.fullscreen);
        e.floating = e.floating.or(r.floating);
        e.size = e.size.or(r.size.map(|s| (s.w as i32, s.h as i32)));
        e.names.push(r.name.clone());
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
[[window_rule]]
name = "wow-fullscreen-ultrawide"
match = { app_id = "steam_app_battlenet", title = "World of Warcraft" }
output = "desc:iiyama Corporation PL3493WQ"
fullscreen = true

[[window_rule]]
name = "pip"
match = { title = "Picture.in.picture|Bild im Bild" }
floating = true
size = "480x270"

[[window_rule]]
name = "chats"
match = { app_id = "(?i)signal|whatsapp" }
island = "chat"

[[window_rule]]
name = "chats-big"
match = { app_id = "signal" }
island = "elsewhere"
size = "1200x900"

[[window_rule]]
name = "off"
enabled = false
match = { app_id = ".*" }
fullscreen = false
"#;

    #[test]
    fn first_rule_decides_each_effect() {
        let cfg = luneo_wmconf::parse(CFG).unwrap();
        let wow = effects(&cfg, "steam_app_battlenet", "World of Warcraft");
        assert_eq!(wow.output.as_deref(), Some("desc:iiyama Corporation PL3493WQ"));
        assert_eq!(wow.fullscreen, Some(true));
        assert_eq!(wow.names, ["wow-fullscreen-ultrawide"]);
        // Whole-string match: the launcher's other titles don't count; the disabled rule never.
        assert!(effects(&cfg, "steam_app_battlenet", "World of Warcraft Launcher").is_empty());
        assert!(effects(&cfg, "steam_app_battlenet", "Battle.net").is_empty());
        let sig = effects(&cfg, "signal", "Signal");
        assert_eq!((sig.island.as_deref(), sig.size), (Some("chat"), Some((1200, 900))));
        assert_eq!(sig.names, ["chats", "chats-big"]);
        let pip = effects(&cfg, "firefox", "Picture-in-picture");
        assert_eq!((pip.floating, pip.size, pip.fullscreen), (Some(true), Some((480, 270)), None));
        assert!(effects(&cfg, "kitty", "").is_empty());
    }
}
