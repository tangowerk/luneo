//! What the pre-w8 migration still needs from luneo's former Hyprland defaults (the generated
//! Hyprland config went in W9-1): `[hypr.input]` defaults and the `[hypr.motion]` reader.

use toml::{Table, Value};

/// luneo's former `[hypr.input]` defaults (assets/hypr/defaults.toml until W9-1): the values a
/// Hyprland session ran with when the user set none.
const HYPR_INPUT: &str = r#"
repeat_rate = 40
repeat_delay = 250
numlock_by_default = true

[touchpad]
clickfinger_behavior = true
scroll_factor = 0.4
"#;

/// luneo's former Hyprland defaults' `[hypr.input]`.
pub fn hypr_input() -> Option<&'static Table> {
    static D: std::sync::OnceLock<Option<Table>> = std::sync::OnceLock::new();
    D.get_or_init(|| toml::from_str::<Table>(HYPR_INPUT).ok()).as_ref()
}

/// The simple animation settings of `[hypr.motion]` (Setup → Animations until W9): a style and a
/// tempo set the durations, `fade` switched fading.
#[derive(Clone, Debug, PartialEq)]
pub struct Motion {
    /// off | calm | normal | brisk | playful
    pub style: String,
    /// 0.5 … 2: higher is faster.
    pub tempo: f64,
    pub fade: bool,
}

const STYLES: [&str; 5] = ["off", "calm", "normal", "brisk", "playful"];

impl Motion {
    pub fn from(v: Option<&Value>) -> Motion {
        let t = v.and_then(Value::as_table);
        let get = |k: &str| t.and_then(|t| t.get(k));
        Motion {
            style: get("style").and_then(Value::as_str).filter(|s| STYLES.contains(s)).unwrap_or("normal").to_string(),
            tempo: get("tempo").and_then(|v| v.as_float().or(v.as_integer().map(|i| i as f64))).unwrap_or(1.0).clamp(0.5, 2.0),
            fade: get("fade").and_then(Value::as_bool).unwrap_or(true),
        }
    }

    /// Duration factor of the style (Hyprland's speed was a duration in 100 ms).
    pub fn factor(&self) -> f64 {
        let style = match self.style.as_str() {
            "calm" => 1.5,
            "brisk" => 0.6,
            "playful" => 1.2,
            _ => 1.0,
        };
        style / self.tempo
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_motion_parse() {
        let i = hypr_input().unwrap();
        assert_eq!(i["touchpad"]["scroll_factor"].as_float(), Some(0.4));
        let m = Motion::from(None);
        assert_eq!((m.style.as_str(), m.tempo, m.fade), ("normal", 1.0, true));
        let t: Table = toml::from_str("style = \"calm\"\ntempo = 3\nfade = false").unwrap();
        let m = Motion::from(Some(&Value::Table(t)));
        assert_eq!((m.style.as_str(), m.tempo, m.fade), ("calm", 2.0, false));
        assert_eq!(m.factor(), 0.75);
        let t: Table = toml::from_str("style = \"wild\"").unwrap();
        assert_eq!(Motion::from(Some(&Value::Table(t))).style, "normal");
    }
}
