//! Theme catalogue: the built-in themes plus user themes, and each theme's backgrounds.
//!
//! A theme directory `<root>/<name>/` holds an optional `theme.toml` and `backgrounds/`. Roots,
//! first wins: `$XDG_CONFIG_HOME/luneo/themes`, then `luneo/themes` in the XDG data dirs (where
//! the built-in themes' images are installed). `theme.toml`:
//!
//! ```toml
//! base = "ember"            # built-in theme the tokens apply to
//! background = "city.jpg"   # default background: a file in backgrounds/, or "procedural"
//! accent = "#ff8800"        # any token of [theme.overrides]
//!
//! [palette]                 # app colours (see apptheme.rs), on top of the base's palette
//! red = "#ff5555"
//! ```
//!
//! A directory named like a built-in theme without `theme.toml` only adds backgrounds to it.
//! The background last picked per theme lives in `$XDG_STATE_HOME/luneo/backgrounds.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::theme::{self, Theme, ThemeName, Token};

/// Image files a background may be (what the image worker decodes).
const IMAGE_EXT: &[&str] = &["jpg", "jpeg", "png", "svg"];
/// Largest theme.toml read.
const MAX_TOML: u64 = 64 * 1024;

/// A theme by name: its base and the tokens on top (theme.toml, without the config's overrides).
#[derive(Clone, Debug, PartialEq)]
pub struct Def {
    pub name: String,
    pub base: ThemeName,
    pub tokens: Vec<(String, Token)>,
    /// Default background from theme.toml (file name in backgrounds/ or "procedural").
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

/// Background images of a theme, from all roots (first root's file wins per name), by name.
pub fn backgrounds(name: &str) -> Vec<PathBuf> {
    if !valid_name(name) {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut v = Vec::new();
    for root in roots() {
        let Ok(rd) = std::fs::read_dir(root.join(name).join("backgrounds")) else { continue };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| IMAGE_EXT.contains(&x.to_ascii_lowercase().as_str())))
            .collect();
        files.sort();
        for f in files {
            if seen.insert(f.file_name().map(|n| n.to_os_string())) {
                v.push(f);
            }
        }
    }
    v.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    v
}

/// What a background choice names: a file or the procedural backdrop.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    File(PathBuf),
    Procedural,
}

impl Pick {
    pub fn parse(s: &str) -> Pick {
        if s == "procedural" { Pick::Procedural } else { Pick::File(crate::background::expand(s)) }
    }
    pub fn as_string(&self) -> String {
        match self {
            Pick::File(p) => p.to_string_lossy().into_owned(),
            Pick::Procedural => "procedural".into(),
        }
    }
}

/// The background a theme shows: last pick (if still there), else theme.toml's, else its first
/// image, else procedural.
pub fn background_for(def: &Def) -> Pick {
    if let Some(p) = picks().get(&def.name).map(|s| Pick::parse(s))
        && (p == Pick::Procedural || matches!(&p, Pick::File(f) if f.is_file()))
    {
        return p;
    }
    let files = backgrounds(&def.name);
    if let Some(b) = &def.background {
        if b == "procedural" {
            return Pick::Procedural;
        }
        if let Some(f) = files.iter().find(|f| f.file_name().is_some_and(|n| n == b.as_str())) {
            return Pick::File(f.clone());
        }
    }
    files.into_iter().next().map_or(Pick::Procedural, Pick::File)
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("luneo/backgrounds.json")
}

/// Last picked background per theme.
pub fn picks() -> BTreeMap<String, String> {
    std::fs::read_to_string(state_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Remembers the background picked for a theme.
pub fn save_pick(theme: &str, pick: &Pick) -> Result<(), String> {
    let mut m = picks();
    m.insert(theme.to_string(), pick.as_string());
    let path = state_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&m).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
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
        assert_eq!(backgrounds("dusk").len(), 2);
        assert_eq!(background_for(&d), Pick::File(t.join("backgrounds/b.png")));
        save_pick("dusk", &Pick::Procedural).unwrap();
        assert_eq!(background_for(&d), Pick::Procedural);
        assert!(load("nope").is_err());
        assert!(load("../x").is_err());
        std::fs::write(t.join("theme.toml"), "base = \"lunar\"\naccent = \"red\"\n").unwrap();
        assert!(load("dusk").is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
