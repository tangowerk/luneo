//! Focus effects (B-099): inactive windows turn grey and / or darker, the window that gets the
//! focus flashes briefly.
//!
//! Grey: Hyprland has no per-window colour filter, but it loads its window shader from
//! `~/.config/hypr/shaders/surface.frag` when that file exists. luneo writes a copy of the
//! installed Hyprland's own shader (`/usr/include/hyprland/src/render/shaders/surface.frag.inc`,
//! shipped with the hyprland package) in which the inactive-window dim mixes towards grey and
//! darkens by the configured amounts. luneo turns `decoration.dim_inactive` on with a fixed
//! `dim_strength` ([`DIM_REF`]) so the shader can tell how far a window's dim animation is
//! (Hyprland's fadeDim animates it smoothly). If the installed shader doesn't have the line luneo
//! patches, luneo removes its copy and reports it; a file luneo didn't write is never touched.
//!
//! Flash: a light layer surface over the newly focused window for `flash_ms`; Hyprland fades it
//! in and out (layer rule `luneo-flash`, namespace `luneo_flash`).

use std::path::PathBuf;
use std::time::Duration;

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use luneo_render::Rgba;
use serde_json::json;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};

/// dim_strength luneo sets while grey or dark is on; the shader divides by it.
pub const DIM_REF: f32 = 0.5;
const SOURCE: &str = "/usr/include/hyprland/src/render/shaders/surface.frag.inc";
const MARKER: &str = "// luneo: generated, do not edit (focus effects, Setup → Desktop)";
const TINT_LINE: &str = "pixColor.rgb = pixColor.rgb * tint;";
const TINT_MIRROR: &str = "mirrorColor.rgb = mirrorColor.rgb * tint;";

#[derive(Default)]
pub struct State {
    flash_timer: Option<RegistrationToken>,
    /// Why the shader isn't in place although grey / dark is on.
    pub error: Option<String>,
    /// Shader text last written (None: luneo's copy is absent).
    written: Option<String>,
}

fn shader_path() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("LUNEO_HYPR_DIR") {
        return Some(PathBuf::from(d).join("shaders/surface.frag"));
    }
    if std::env::var_os("LUNEO_CONFIG").is_some() {
        return None;
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("hypr/shaders/surface.frag"))
}

/// Whether grey or dark is on (then luneo sets dim_inactive / dim_strength).
pub fn active(app: &App) -> bool {
    let f = &app.core.config.focus;
    f.gray > 0 || f.dark > 0
}

/// The patched shader for `gray` / `dark` percent, from Hyprland's source text.
pub fn patch(source: &str, gray: u8, dark: u8) -> Result<String, String> {
    let body = source.trim().strip_prefix("R\"#(").and_then(|s| s.strip_suffix(")#\"")).ok_or("unexpected shader source format")?;
    if body.matches(TINT_LINE).count() != 1 {
        return Err("Hyprland's window shader changed (tint line not found)".into());
    }
    let (g, d) = (gray.min(100) as f32 / 100.0, dark.min(100) as f32 / 100.0);
    let fx = |v: &str| {
        format!(
            "{{ float luneoK = clamp((1.0 - tint.r) / {DIM_REF:.3}, 0.0, 1.0); \
             float luneoL = dot({v}.rgb, vec3(0.2126, 0.7152, 0.0722)); \
             {v}.rgb = mix({v}.rgb, vec3(luneoL), luneoK * {g:.3}) * (1.0 - luneoK * {d:.3}); }}"
        )
    };
    let mut out = body.replacen(TINT_LINE, &fx("pixColor"), 1);
    out = out.replacen(TINT_MIRROR, &fx("mirrorColor"), 1);
    // `#version` must stay the first line: the marker goes after it.
    let (first, rest) = out.split_once('\n').ok_or("empty shader")?;
    Ok(format!("{first}\n{MARKER}\n{rest}"))
}

/// Writes or removes luneo's shader copy to match the config. Returns whether the file changed
/// (Hyprland then needs a reload).
pub fn sync_shader(app: &mut App) -> bool {
    let Some(path) = shader_path() else { return false };
    let ours = |p: &PathBuf| std::fs::read_to_string(p).is_ok_and(|t| t.contains(MARKER));
    let exists = path.exists();
    if exists && !ours(&path) {
        app.ui.focusfx.error = active(app).then(|| format!("{} exists and isn't luneo's: left alone", path.display()));
        return false;
    }
    let want = if active(app) {
        let f = &app.core.config.focus;
        match std::fs::read_to_string(SOURCE).map_err(|e| format!("{SOURCE}: {e}")).and_then(|s| patch(&s, f.gray, f.dark)) {
            Ok(t) => {
                app.ui.focusfx.error = None;
                Some(t)
            }
            Err(e) => {
                eprintln!("luneod: focus effects: {e}");
                app.ui.focusfx.error = Some(e);
                None
            }
        }
    } else {
        app.ui.focusfx.error = None;
        None
    };
    let on_disk = std::fs::read_to_string(&path).ok();
    if want == on_disk {
        app.ui.focusfx.written = want;
        return false;
    }
    match &want {
        Some(t) => {
            if let Some(d) = path.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let tmp = path.with_extension("frag.luneo-tmp");
            if let Err(e) = std::fs::write(&tmp, t).and_then(|_| std::fs::rename(&tmp, &path)) {
                app.ui.focusfx.error = Some(format!("{}: {e}", path.display()));
                return false;
            }
        }
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
    app.ui.focusfx.written = want;
    true
}

/// The Hyprland settings the effects need, merged over the user's `[hypr]` table.
pub fn hypr_overrides(app: &App, user: &mut toml::Table) {
    if !active(app) {
        return;
    }
    let deco = user.entry("decoration").or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let Some(t) = deco.as_table_mut() {
        t.insert("dim_inactive".into(), toml::Value::Boolean(true));
        t.insert("dim_strength".into(), toml::Value::Float(DIM_REF as f64));
    }
}

/// The focus moved to window `addr`.
pub fn focused(app: &mut App, addr: &str) {
    let f = app.core.config.focus.clone();
    // An island flight hands over to the focused window by itself (B-131).
    if !f.flash || f.flash_pct == 0 || crate::islemap::running(app) {
        return;
    }
    let Some(h) = &app.core.hypr else { return };
    let Ok(cs) = h.clients() else { return };
    let Some(c) = cs.into_iter().find(|c| c.address == addr) else { return };
    let Some(m) = h.model.monitors.iter().find(|m| m.name == c.output) else { return };
    if !app.user_output_names().contains(&m.name) || c.size.0 <= 0 || c.size.1 <= 0 {
        return;
    }
    let (out, mx, my) = (m.name.clone(), m.x, m.y);
    if let Some(t) = app.ui.focusfx.flash_timer.take() {
        app.handle().remove(t);
        app.unmap(&Role::Flash);
    }
    let spec = Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::LEFT,
        size: (c.size.0 as u32, c.size.1 as u32),
        margin: [(c.at.1 - my) as i32, 0, 0, (c.at.0 - mx) as i32],
        keyboard: KeyboardInteractivity::None,
        input: false,
        // Not "luneo-…" (no animation there): Hyprland fades this one (layer rule luneo-flash).
        namespace: "luneo_flash",
        output: Some(out),
        tiny: true,
    };
    app.place(Role::Flash, spec);
    redraw(app);
    let tk = app.handle().insert_source(Timer::from_duration(Duration::from_millis(f.flash_ms.max(30) as u64)), |_, _, app: &mut App| {
        app.ui.focusfx.flash_timer = None;
        app.unmap(&Role::Flash);
        TimeoutAction::Drop
    });
    app.ui.focusfx.flash_timer = tk.ok();
}

/// Paints the flash (one light pixel stretched over the window).
pub fn redraw(app: &mut App) {
    let a = (255.0 * app.core.config.focus.flash_pct.min(100) as f32 / 100.0).round() as u8;
    app.present(&Role::Flash, |_, c, w, h| {
        c.rect(0.0, 0.0, w.max(1.0), h.max(1.0), Rgba(255, 255, 255, a));
        Default::default()
    });
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    let f = &app.core.config.focus;
    json!({
        "gray": f.gray, "dark": f.dark, "flash": f.flash, "flash_pct": f.flash_pct, "flash_ms": f.flash_ms,
        "shader": shader_path().map(|p| p.display().to_string()),
        "shader_written": app.ui.focusfx.written.is_some(),
        "error": app.ui.focusfx.error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_the_installed_shader() {
        let Ok(src) = std::fs::read_to_string(SOURCE) else { return };
        let out = patch(&src, 100, 20).unwrap();
        assert!(out.starts_with("#version"));
        assert!(out.contains(MARKER) && out.contains("luneoK") && !out.contains(TINT_LINE));
        assert!(patch("R\"#(#version 300 es\nvoid main() {}\n)#\"", 100, 0).is_err());
    }
}
