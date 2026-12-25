//! Theme catalogue: the built-in themes plus user themes.
//!
//! A theme directory `<root>/<name>/` holds a `theme.toml`. Roots, first wins: `$XDG_CONFIG_HOME/luneo/themes`,
//! then `luneo/themes` in the XDG data dirs. `theme.toml`:
//!
//! ```toml
//! base = "ember"            # built-in theme the tokens apply to
//! accent = "#ff8800"        # any token of [theme.overrides]
//!
//! [palette]                 # app colours (see apptheme.rs), on top of the base's palette
//! red = "#ff5555"
//! ```
//!
//! `background = …` of older theme files is accepted and ignored: the background is the frame's colour (2026-12-19).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::theme::{self, Theme, ThemeName, Token};

/// Largest theme.toml read.
const MAX_TOML: u64 = 64 * 1024;

/// A theme by name: its base and the tokens on top (theme.toml, without the config's overrides).
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    pub name: String,
    pub base: ThemeName,
    pub tokens: Vec<(String, Token)>,
    /// `background` of an older theme.toml: read, shown nowhere.
    pub background: Option<String>,
    /// App palette entries from theme.toml's `[palette]` (on top of the base theme's palette).
    pub palette: Vec<(String, String)>,
}

impl Def {
    pub fn build(&self) -> Result<Theme, String> {
        let mut t = *theme::theme(self.base);
        for (k, v) in &self.tokens {
            theme::apply_override(&mut t, k, v).map_err(|e| format!("theme {}: {e}", self.name))?;
        }
        Ok(t)
    }
}

/// Theme roots, first wins.
pub fn roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let cfg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    if let Some(c) = cfg {
        v.push(c.join("luneo/themes"));
    }
    v.extend(crate::notify::data_dirs().into_iter().map(|d| d.join("luneo/themes")));
    v
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// All theme names: built-ins first, then user themes (with a theme.toml) by name.
pub fn list() -> Vec<String> {
    let mut v: Vec<String> = ThemeName::ALL.iter().map(|t| t.as_str().to_string()).collect();
    let mut user = Vec::new();
    for root in roots() {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if valid_name(&name) && !v.contains(&name) && !user.contains(&name) && e.path().join("theme.toml").is_file() {
                user.push(name);
            }
        }
    }
    user.sort();
    v.extend(user);
    v
}

/// Loads a theme by name (a user theme.toml shadows nothing: built-in names are built-in, their
/// theme.toml may only set `background`).
pub fn load(name: &str) -> Result<Def, String> {
    let file = valid_name(name)
        .then(|| roots().into_iter().map(|r| r.join(name).join("theme.toml")).find(|p| p.is_file()))
        .flatten();
    if let Some(base) = ThemeName::parse(name) {
        let own = match base {
            ThemeName::Ember => Some("city.jpg".to_string()),
            ThemeName::Lunar | ThemeName::Glass | ThemeName::Wopr => Some("procedural".to_string()),
        };
        let background = file.and_then(|f| parse_toml(&f).ok()).and_then(|d| d.background).or(own);
        return Ok(Def { name: name.into(), base, tokens: Vec::new(), background, palette: Vec::new() });
    }
    let file = file.ok_or_else(|| format!("theme.name: unknown theme {name:?} ({})", list().join(", ")))?;
    let mut d = parse_toml(&file)?;
    d.name = name.into();
    d.build()?;
    Ok(d)
}

fn parse_toml(file: &Path) -> Result<Def, String> {
    let e = |m: String| format!("{}: {m}", file.display());
    let meta = std::fs::metadata(file).map_err(|x| e(x.to_string()))?;
    if meta.len() > MAX_TOML {
        return Err(e("too large".into()));
    }
    let text = std::fs::read_to_string(file).map_err(|x| e(x.to_string()))?;
    let table: BTreeMap<String, toml::Value> = toml::from_str(&text).map_err(|x| e(x.to_string().trim().to_string()))?;
    let mut base = ThemeName::Ember;
    let mut background = None;
    let mut tokens = Vec::new();
    let mut palette = Vec::new();
    for (k, v) in table {
        match (k.as_str(), &v) {
            ("palette", toml::Value::Table(t)) => {
                for (pk, pv) in t {
                    let s = pv.as_str().ok_or_else(|| e(format!("palette.{pk}: expected a string")))?;
                    crate::apptheme::check_entry(pk, s).map_err(e)?;
                    palette.push((pk.clone(), s.to_string()));
                }
            }
            ("base", toml::Value::String(s)) => {
                base = ThemeName::parse(s).ok_or_else(|| e(format!("base: expected ember, lunar, glass or wopr, got {s:?}")))?
            }
            ("background", toml::Value::String(s)) => background = Some(s.clone()),
            ("base" | "background" | "palette", _) => return Err(e(format!("{k}: expected a string"))),
            _ => {
                let t = theme::token(&v).ok_or_else(|| e(format!("{k}: unsupported value type")))?;
                tokens.push((k, t));
            }
        }
    }
    Ok(Def { name: String::new(), base, tokens, background, palette })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_theme_and_backgrounds() {
        let dir = std::env::temp_dir().join(format!("luneo-themes-{}", std::process::id()));
        let t = dir.join("luneo/themes/dusk");
        std::fs::create_dir_all(t.join("backgrounds")).unwrap();
        std::fs::write(t.join("theme.toml"), "base = \"lunar\"\nbackground = \"b.png\"\naccent = \"#ff8800\"\n[palette]\nred = \"#ff0000\"\n").unwrap();
        std::fs::write(t.join("backgrounds/a.jpg"), b"x").unwrap();
        std::fs::write(t.join("backgrounds/b.png"), b"x").unwrap();
        std::fs::write(t.join("backgrounds/notes.txt"), b"x").unwrap();
        // SAFETY: tests in this module are the only ones touching these variables.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::set_var("XDG_STATE_HOME", dir.join("state"));
        }
        assert!(list().contains(&"dusk".to_string()));
        let d = load("dusk").unwrap();
        assert_eq!(d.base, ThemeName::Lunar);
        assert_eq!(d.build().unwrap().accent, theme::parse_color("#ff8800").unwrap());
        assert_eq!(d.palette, vec![("red".to_string(), "#ff0000".to_string())]);
        assert!(load("nope").is_err());
        assert!(load("../x").is_err());
        std::fs::write(t.join("theme.toml"), "base = \"lunar\"\naccent = \"red\"\n").unwrap();
        assert!(load("dusk").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
