//! Apps whose code is still a part of luneod (`[inside]` in app.toml): what of luneod belongs to them. While one is
//! off its actions are refused and unlisted, its views, Setup pages and key binds are gone, and the settings that keep
//! something running read as off ([`mask`]), so luneod ends it the way it does when the user turns that setting off.

use serde::Deserialize;
use serde_json::Value as Json;

use super::{Manifest, all, is_on, known, wanted};
use crate::app::App;
use crate::palette::Mode;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Inside {
    /// Actions: a name, a prefix ("music."), or a name with a parameter ("capture.start mode=record").
    #[serde(default)]
    actions: Vec<String>,
    /// Views (`panel.show mode=…`).
    #[serde(default)]
    modes: Vec<String>,
    /// Setup pages.
    #[serde(default)]
    pages: Vec<String>,
    /// Sections of luneo.toml (the search offers their settings).
    #[serde(default)]
    sections: Vec<String>,
    /// Beginnings of `luneo …` commands in key binds.
    #[serde(default)]
    commands: Vec<String>,
}

impl Inside {
    pub(super) fn check(&self) -> Result<(), String> {
        for a in &self.actions {
            let name = a.split(' ').next().unwrap_or("");
            let hit = |d: &crate::actions::Def| if name.ends_with('.') { d.name.starts_with(name) } else { d.name == name };
            if !crate::actions::all().any(hit) || a.split(' ').skip(1).any(|p| !p.contains('=')) {
                return Err(format!("inside: action {a:?}"));
            }
        }
        if let Some(m) = self.modes.iter().find(|m| Mode::parse(m).is_none()) {
            return Err(format!("inside: mode {m:?}"));
        }
        if let Some(p) = self.pages.iter().find(|p| !crate::setup::has_page(p)) {
            return Err(format!("inside: page {p:?}"));
        }
        Ok(())
    }

    /// Whether the whole action is the app's.
    fn action(&self, name: &str) -> bool {
        self.actions.iter().any(|a| if a.ends_with('.') { name.starts_with(a.as_str()) } else { a == name })
    }

    fn mode(&self, mode: Mode) -> bool {
        self.modes.iter().any(|m| Mode::parse(m) == Some(mode))
    }

    fn page(&self, id: &str) -> bool {
        self.pages.iter().any(|p| p == id)
    }

    fn call(&self, name: &str, params: &Json) -> bool {
        let text = |k: &str| params[k].as_str().unwrap_or("");
        let with = |a: &String| {
            let mut w = a.split(' ');
            w.next() == Some(name) && w.clone().count() > 0 && w.filter_map(|p| p.split_once('=')).all(|(k, v)| same(name, k, &params[k], v))
        };
        self.action(name)
            || self.actions.iter().any(with)
            || matches!(name, "panel.show" | "panel.toggle") && (Mode::parse(text("mode")).is_some_and(|m| self.mode(m)) || self.page(text("page")))
    }

    fn command(&self, line: &str) -> bool {
        let line = line.trim().strip_prefix("run ").unwrap_or(line.trim());
        let starts = |c: &str| line.strip_prefix(c).is_some_and(|r| r.is_empty() || r.starts_with(' '));
        let view = line.strip_prefix("panel ").map(|r| r.trim_start_matches("show ").trim_start_matches("toggle ")).and_then(|r| Mode::parse(r.split(' ').next()?));
        self.commands.iter().any(|c| starts(c)) || line.split(' ').next().is_some_and(|w| self.action(w)) || view.is_some_and(|m| self.mode(m))
    }
}

/// Whether parameter `k` says `want` (a capture mode has several names).
fn same(action: &str, k: &str, v: &Json, want: &str) -> bool {
    let v = v.as_str().map_or_else(|| v.to_string(), String::from);
    v == want || action == "capture.start" && k == "mode" && crate::capture::Mode::parse(&v).is_some_and(|m| Some(m) == crate::capture::Mode::parse(want))
}

/// The first app that is off and owns what `f` looks for. None until the config was read.
fn off(f: impl Fn(&Inside) -> bool) -> Option<&'static Manifest> {
    if !known() {
        return None;
    }
    all().iter().find(|m| m.inside.as_ref().is_some_and(&f) && !is_on(&m.id))
}

/// Whether part `id` of luneod may do something: it is on, or its app.toml isn't there.
pub fn part(id: &str) -> bool {
    !known() || is_on(id) || !all().iter().any(|m| m.id == id)
}

/// The app that is off and owns this call.
pub fn gone_call(name: &str, params: &Json) -> Option<&'static Manifest> {
    off(|i| i.call(name, params))
}

pub fn gone_action(name: &str) -> bool {
    off(|i| i.action(name)).is_some()
}

pub fn gone_mode(mode: Mode) -> bool {
    off(|i| i.mode(mode)).is_some()
}

pub fn gone_page(id: &str) -> bool {
    off(|i| i.page(id)).is_some()
}

pub fn gone_section(name: &str) -> bool {
    off(|i| i.sections.iter().any(|s| s == name)).is_some()
}

/// Whether a key bind's `luneo = "…"` belongs to an app that is off.
pub fn gone_command(line: &str) -> bool {
    off(|i| i.command(line)).is_some()
}

/// Settings of the parts that are off, as if the user had turned them off. Only in luneod's memory: the file keeps
/// what it says, and it counts again once the app is on.
pub fn mask(cfg: &mut crate::config::Config) {
    let off: Vec<&str> = all().iter().filter(|m| m.inside.is_some() && !wanted(cfg, m)).map(|m| &*m.id).collect();
    for id in off {
        match id {
            "ai" => {
                cfg.ai.providers.clear();
                cfg.ai.provider.clear();
            }
            "dictation" => cfg.dictation.enabled = false,
            "video" => cfg.stream.enabled = false,
            _ => {}
        }
    }
}

/// A part was switched on or off: what the settings don't end by themselves.
pub(super) fn switched(app: &mut App, m: &'static Manifest, on: bool) {
    let Some(i) = &m.inside else { return };
    if !on {
        for mode in i.modes.iter().filter_map(|m| Mode::parse(m)).filter(|m| crate::pages::is_open(app, *m)).collect::<Vec<_>>() {
            crate::pages::close(app, mode);
        }
    }
    match (&*m.id, on) {
        ("agents", _) => crate::agents::switched(app, on),
        ("music", false) => {
            crate::music::stop(app);
        }
        ("dictation", false) => {
            crate::dictate::cancel(app);
        }
        ("ai", false) => crate::ai::cancel(app),
        ("video", false) if crate::capture::video::running(app) => {
            crate::capture::video::stop(app);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn inside(id: &str) -> &'static Inside {
        all().iter().find(|m| m.id == id).and_then(|m| m.inside.as_ref()).unwrap()
    }

    #[test]
    fn owns_calls() {
        let (ai, video, agents, music) = (inside("ai"), inside("video"), inside("agents"), inside("music"));
        assert!(ai.call("panel.ask", &Json::Null) && !ai.call("panel.show", &json!({})));
        assert!(ai.call("dictate.start", &json!({ "ai": true })) && !ai.call("dictate.start", &json!({})));
        assert!(ai.call("panel.show", &json!({ "mode": "setup", "page": "ai" })));
        assert!(video.call("capture.start", &json!({ "mode": "video" })) && !video.call("capture.start", &json!({ "mode": "screenshot" })));
        assert!(!video.action("capture.start"), "screenshots stay");
        assert!(agents.call("session.new", &json!({})) && !agents.call("agent.stop", &Json::Null));
        assert!(music.call("panel.toggle", &json!({ "mode": "yt" })) && !music.call("media.control", &json!({})));
    }

    #[test]
    fn owns_binds() {
        let (ai, dictation, video, music) = (inside("ai"), inside("dictation"), inside("video"), inside("music"));
        assert!(ai.command("dictate ai Menu") && ai.command("run panel.ask") && !ai.command("dictate start Menu"));
        assert!(dictation.command("dictate start less") && video.command("record pause") && !video.command("capture"));
        assert!(music.command("panel music") && music.command("panel show music") && !music.command("panel"));
    }

    #[test]
    fn masks_what_is_off() {
        let mut cfg = crate::config::Config::parse("[app.ai]\non = false\n[app.dictation]\non = true\n[app.video]\non = false\n[dictation]\nenabled = true\n[stream]\nenabled = true\n").unwrap();
        mask(&mut cfg);
        assert!(cfg.ai.active().is_none() && cfg.dictation.enabled && !cfg.stream.enabled);
    }
}
