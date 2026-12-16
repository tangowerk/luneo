//! luneo.toml `[[window_rule]]` (W8): windows matched by app_id (X11: class) and title get an
//! island, an output, fullscreen, floating or a size when they are placed. A title that changes
//! during the first `LATE` (the initial title: many apps set their real title only after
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
    pub super_keys: Option<luneo_wmconf::SuperKeys>,
    /// Names of the rules that matched (log).
    pub names: Vec<String>,
}

impl Effects {
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// Whether the output rule applies: an island rule wins over it, but only for a window that really
/// goes on an island (`on_island`; a floating dialog doesn't, so it keeps its output).
pub fn output_applies(fx: &Effects, on_island: bool) -> bool {
    fx.output.is_some() && !(fx.island.is_some() && on_island)
}

/// After a late title change: whether to apply the output rule now. When it changed, or when an
/// island rule that held it back no longer matches.
pub fn late_output(old: &Effects, new: &Effects, on_island: bool) -> bool {
    output_applies(new, on_island) && (new.output != old.output || !output_applies(old, on_island))
}

pub fn effects(cfg: &WmConfig, app_id: &str, title: &str) -> Effects {
    let mut e = Effects::default();
    for r in cfg.rules_for(app_id, title) {
        e.island = e.island.take().or_else(|| r.island.clone());
        e.output = e.output.take().or_else(|| r.output.clone());
        e.fullscreen = e.fullscreen.or(r.fullscreen);
        e.floating = e.floating.or(r.floating);
        e.size = e.size.or(r.size.map(|s| (s.w as i32, s.h as i32)));
        e.super_keys = e.super_keys.or(r.super_keys);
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
        assert_eq!(wow.output.as_deref(), Some("desc:Example Corp PL0000"));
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

    fn fx(island: Option<&str>, output: Option<&str>) -> Effects {
        Effects { island: island.map(Into::into), output: output.map(Into::into), ..Effects::default() }
    }

    #[test]
    fn island_rule_holds_the_output_back_only_on_an_island() {
        let both = fx(Some("games"), Some("DP-2"));
        assert!(!output_applies(&both, true));
        // A floating dialog gets no island: the output still counts.
        assert!(output_applies(&both, false));
        assert!(output_applies(&fx(None, Some("DP-2")), true));
        assert!(!output_applies(&fx(Some("games"), None), false));
    }

    #[test]
    fn late_output_when_the_island_rule_goes() {
        let both = fx(Some("games"), Some("DP-2"));
        let out = fx(None, Some("DP-2"));
        // A later title drops the island rule: the held-back output applies now.
        assert!(late_output(&both, &out, true));
        // Same output, still held back / already applied: nothing to do.
        assert!(!late_output(&both, &both, true));
        assert!(!late_output(&out, &out, true));
        // A new output; an island rule appearing holds it back.
        assert!(late_output(&Effects::default(), &out, true));
        assert!(!late_output(&Effects::default(), &both, true));
        assert!(late_output(&Effects::default(), &both, false));
    }
}
