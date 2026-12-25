//! Names of actions: `noun.verb`, the noun singular and from docs/glossary.md. Names from before 2026-12-25 stay usable (key
//! binds, scripts, the journal); they are translated as a call comes in, before any rule about names looks at it.

use serde::{Deserialize, Deserializer};

/// Old name → name.
pub const OLD: &[(&str, &str)] = &[
    ("dictate.start", "dictation.start"),
    ("dictate.stop", "dictation.stop"),
    ("dictate.cancel", "dictation.cancel"),
    ("dictate.last", "dictation.last"),
    ("dictate.undo", "dictation.undo"),
    ("desktop.agents", "session.list"),
    ("agents.claude_limits", "agent.limits"),
    ("apps.default", "app.default"),
    ("window.folder", "app.folder"),
    ("window.pip", "app.pip"),
    ("item.add", "notify.add"),
    ("item.remove", "notify.remove"),
    ("item.clear", "notify.clear"),
    ("keys.bind", "keyboard.bind"),
    ("keys.list", "keyboard.binds"),
    ("display.kbd_backlight", "keyboard.backlight"),
    ("desktop.key", "clipboard.key"),
    ("display.brightness", "monitor.brightness"),
    ("display.nightlight", "monitor.nightlight"),
    ("display.scale", "monitor.scale"),
    ("display.mirror", "monitor.mirror"),
    ("display.mirror_toggle", "monitor.mirror_toggle"),
    ("display.network_test", "monitor.network_test"),
    ("wm.outputs", "monitor.set"),
    ("wm.beam", "monitor.beam"),
    ("wm.rules", "window.rules"),
    ("desktop.undo", "system.undo"),
    ("desktop.zoom", "system.zoom"),
    ("desktop.latency", "system.latency"),
    ("idle.stay_awake", "system.stay_awake"),
    ("screensaver.show", "system.screensaver"),
    ("lock", "system.lock"),
];

/// The name an action has now.
pub fn current(name: &str) -> &str {
    OLD.iter().find(|(old, _)| *old == name).map_or(name, |(_, new)| new)
}

/// For `#[serde(deserialize_with)]`: a name as it is now.
pub fn action<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(current(&String::deserialize(d)?).to_string())
}
