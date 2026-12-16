//! Focus effects (B-099, B-152): windows without the focus grey and/or darker, the window that
//! gets the focus lights up briefly. luneo-wm draws all of it from `[focus]` (crates/wm look.rs,
//! wmconf `Focus`); luneod keeps the keys (Setup → Desktop) and reports them.

use serde_json::json;

use crate::app::App;

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    let f = &app.core.config.focus;
    json!({
        "gray": f.gray, "dark": f.dark, "flash": f.flash, "flash_pct": f.flash_pct, "flash_ms": f.flash_ms,
    })
}
