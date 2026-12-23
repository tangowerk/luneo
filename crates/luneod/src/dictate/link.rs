//! What dictation says to its service and in which language.

use serde_json::Value as Json;

use super::{ID, heard, lost, on};
use crate::app::App;
use crate::optional::link::{self, Service};

static EAR: Service = Service { id: ID, program: "luneo-ear", up: |_| {}, heard, lost };

/// Dictation was switched on or off, or a setting changed.
pub fn sync(app: &mut App) {
    if !on() {
        super::cancel(app);
    }
    link::sync(app, &EAR);
}

pub fn up(app: &App) -> bool {
    link::up(app, &EAR)
}

pub fn send(app: &mut App, v: Json) {
    link::send(app, &EAR, v);
}

pub fn ask(app: &mut App, v: Json, done: impl FnOnce(&mut App, Result<String, String>) + 'static) {
    link::ask(app, &EAR, v, done);
}

/// What is spoken: the setting `language`, else luneo's language as a code.
pub fn language(app: &App) -> String {
    let set = crate::optional::text(app, ID, "language").unwrap_or_default().trim().to_lowercase();
    if set.is_empty() { lang_code(&crate::capture::out::user_lang_code(app)) } else { set }
}

/// Two-letter code from `de`, `de_DE.UTF-8`, `German`/`Deutsch` (empty when unknown).
fn lang_code(v: &str) -> String {
    let l = v.trim().to_lowercase();
    let named = [
        ("deutsch", "de"),
        ("german", "de"),
        ("english", "en"),
        ("englisch", "en"),
        ("français", "fr"),
        ("french", "fr"),
        ("español", "es"),
        ("spanish", "es"),
        ("italiano", "it"),
        ("italian", "it"),
    ];
    if let Some((_, c)) = named.iter().find(|(n, _)| l == *n) {
        return c.to_string();
    }
    let code: String = l.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    if code.len() == 2 { code } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes() {
        assert_eq!(lang_code("de_DE.UTF-8"), "de");
        assert_eq!(lang_code("Deutsch"), "de");
        assert_eq!(lang_code("en"), "en");
        assert_eq!(lang_code("auto"), "");
    }
}
