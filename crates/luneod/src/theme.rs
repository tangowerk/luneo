//! Themes live in the renderer crate (shared with luneo-lock); this adapts config values.

pub use luneo_render::theme::*;

/// The config value as an override token (None: a type no token takes).
pub fn token(v: &toml::Value) -> Option<Token> {
    match v {
        toml::Value::String(s) => Some(Token::Str(s.clone())),
        toml::Value::Integer(i) => Some(Token::Num(*i as f64)),
        toml::Value::Float(f) => Some(Token::Num(*f)),
        toml::Value::Boolean(b) => Some(Token::Flag(*b)),
        _ => None,
    }
}
