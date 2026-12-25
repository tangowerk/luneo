//! luneo.toml `[[window_rule]]` (W8): windows matched by app_id (X11: class) and title get
//! an output, fullscreen, floating or a size when they are placed. A title that changes
//! during the first `LATE` (the initial title: many apps set their real title only after
//! mapping) is matched again and what changed is applied then.

use std::time::Duration;

use luneo_wmconf::WmConfig;

/// How long after placement a title change is matched again.
pub const LATE: Duration = Duration::from_millis(1000);

/// What the matching rules say: the first enabled rule that sets an effect decides it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Effects {
    pub output: Option<String>,
    pub fullscreen: Option<bool>,
    pub floating: Option<bool>,
    pub size: Option<(i32, i32)>,
    pub super_keys: Option<luneo_wmconf::SuperKeys>,
    pub tearing: Option<bool>,
    pub blur: Option<bool>,
    /// Names of the rules that matched (log).
    pub names: Vec<String>,
}

impl Effects {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// After a late title change: whether to apply the output rule now (it changed).
pub fn late_output(old: &Effects, new: &Effects) -> bool {
    new.output.is_some() && new.output != old.output
}

pub fn effects(cfg: &WmConfig, app_id: &str, title: &str) -> Effects {
    let mut e = Effects::default();
    for r in cfg.rules_for(app_id, title) {
        e.output = e.output.take().or_else(|| r.output.clone());
        e.fullscreen = e.fullscreen.or(r.fullscreen);
        e.floating = e.floating.or(r.floating);
        e.size = e.size.or(r.size.map(|s| (s.w as i32, s.h as i32)));
        e.super_keys = e.super_keys.or(r.super_keys);
        e.tearing = e.tearing.or(r.tearing);
        e.blur = e.blur.or(r.blur);
        e.names.push(r.name.clone());
    }
    // luneo's own windows (B-155): the capture editor and the agents' test monitor previews float
    // above their workspace at their own size, unless a user rule says otherwise.
    if BUILTIN_FLOAT.contains(&app_id) && e.floating.is_none() {
        e.floating = Some(true);
        e.names.push(format!("built-in {app_id}"));
    }
    e
}

/// App ids that float by default (luneod's luneo-edit and preview windows).
const BUILTIN_FLOAT: [&str; 2] = ["luneo-edit", "luneo-preview"];

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: &str = r#"
[[window_rule]]
name = "wow-fullscreen-ultrawide"
match = { app_id = "steam_app_battlenet", title = "World of Warcraft" }
output = "desc:Example Corp PL0000"
fullscreen = true

[[window_rule]]
name = "pip"
match = { title = "Picture.in.picture|Bild im Bild" }
floating = true
size = "480x270"

[[window_rule]]
name = "chats"
match = { app_id = "(?i)signal|whatsapp" }
workspace = "chat"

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
    fn luneo_windows_float_unless_a_rule_says_no() {
        let cfg = luneo_wmconf::parse("").unwrap();
        assert_eq!(effects(&cfg, "luneo-edit", "x").floating, Some(true));
        assert_eq!(effects(&cfg, "luneo-preview", "").floating, Some(true));
        assert_eq!(effects(&cfg, "foot", "").floating, None);
        let cfg = luneo_wmconf::parse("[[window_rule]]\nname = \"e\"\nmatch = { app_id = \"luneo-edit\" }\nfloating = false\n").unwrap();
        assert_eq!(effects(&cfg, "luneo-edit", "").floating, Some(false));
    }

    #[test]
    fn first_rule_decides_each_effect() {
        let cfg = luneo_wmconf::parse(CFG).unwrap();
        let wow = effects(&cfg, "steam_app_battlenet", "World of Warcraft");
        assert_eq!(wow.output.as_deref(), Some("desc:Example Corp PL0000"));
        assert_eq!(wow.fullscreen, Some(true));
        assert_eq!(wow.names, ["wow-fullscreen-ultrawide"]);
        // Whole-string match: the launcher's other titles don't count; the disabled rule never.
        assert!(effects(&cfg, "steam_app_battlenet", "World of Warcraft Launcher").is_empty());
        assert!(effects(&cfg, "steam_app_battlenet", "Battle.net").is_empty());
        let sig = effects(&cfg, "signal", "Signal");
        assert_eq!(sig.size, Some((1200, 900)));
        assert_eq!(sig.names, ["chats", "chats-big"]);
        let pip = effects(&cfg, "firefox", "Picture-in-picture");
        assert_eq!((pip.floating, pip.size, pip.fullscreen), (Some(true), Some((480, 270)), None));
        assert!(effects(&cfg, "kitty", "").is_empty());
    }

    #[test]
    fn late_output_only_when_it_changed() {
        let out = Effects { output: Some("DP-2".into()), ..Effects::default() };
        assert!(late_output(&Effects::default(), &out));
        assert!(!late_output(&out, &out));
        assert!(!late_output(&out, &Effects::default()));
    }
}
