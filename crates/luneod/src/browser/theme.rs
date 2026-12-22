//! Websites in luneo's colours (`[theme] browser`): the extension puts a small style sheet into every
//! page, below the page's own (origin USER: a site that styles its scroll bars or selection keeps its
//! look). Chrome's new tab page takes its colour from a policy (apptheme.rs, root helper).

use serde_json::json;

use crate::app::App;

/// The style sheet for an accent colour (`#rrggbb`). Translucent on purpose: it has to work on light
/// and dark pages.
fn css(accent: &str) -> String {
    let mix = |pct: u32| format!("color-mix(in srgb, {accent} {pct}%, transparent)");
    // Half grey: a very light accent (lunar) stays visible on a white page, a dark one on black.
    let bar = |pct: u32| format!("color-mix(in srgb, color-mix(in srgb, {accent}, #808080) {pct}%, transparent)");
    format!(
        ":root {{ accent-color: {accent}; }}\n\
         :focus-visible {{ outline-color: {accent}; }}\n\
         ::selection {{ background-color: {}; }}\n\
         ::-webkit-scrollbar {{ width: 12px; height: 12px; }}\n\
         ::-webkit-scrollbar-track, ::-webkit-scrollbar-corner {{ background-color: transparent; }}\n\
         ::-webkit-scrollbar-thumb {{ background-color: {}; background-clip: padding-box; border: 3px solid transparent; border-radius: 6px; }}\n\
         ::-webkit-scrollbar-thumb:hover {{ background-color: {}; }}\n",
        mix(40),
        bar(75),
        bar(100)
    )
}

/// Tells the extension the style sheet, or none, if it changed since it was last told.
pub fn sync(app: &mut App) {
    if !app.ui.browser.connected {
        return;
    }
    let want = if crate::apptheme::browser_on(app) { crate::apptheme::accent(app).map(|a| css(&a)) } else { None };
    if app.ui.browser.theme.as_ref() == Some(&want) {
        return;
    }
    super::cmd(app, json!({ "cmd": "theme", "css": want }));
    app.ui.browser.theme = Some(want);
}

#[cfg(test)]
mod tests {
    #[test]
    fn css_has_the_accent() {
        let c = super::css("#e68e0d");
        assert!(c.starts_with(":root { accent-color: #e68e0d; }"));
        assert_eq!(c.matches('{').count(), c.matches('}').count());
        assert!(c.contains("color-mix(in srgb, #e68e0d 40%, transparent)"));
    }
}
