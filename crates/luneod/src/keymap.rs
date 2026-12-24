//! The seat's keymap, compiled on demand (setup → Keys): the unshifted keysym of every key code,
//! to turn a recorded key press into Hyprland's key name and to label `code:N` keys (ß, ´, ^ on
//! a German layout).

use std::collections::HashMap;

use smithay_client_toolkit::seat::keyboard::Keysym;
use xkbcommon::xkb;

/// Whether libxkbcommon can build a keymap from `[input]`'s names. luneo-wm keeps its keymap when it can't, but falls
/// back to the default one (US) at its next start.
pub fn known(i: &luneo_wmconf::Input) -> bool {
    // xkbcommon's binding panics on a NUL.
    if [&i.kb_layout, &i.kb_variant, &i.kb_options, &i.kb_model].iter().any(|s| s.contains('\0')) {
        return false;
    }
    let options = (!i.kb_options.is_empty()).then(|| i.kb_options.clone());
    let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(&ctx, "", &i.kb_model, &i.kb_layout, &i.kb_variant, options, xkb::KEYMAP_COMPILE_NO_FLAGS).is_some()
}

pub struct Layout {
    /// xkb key code → level-1 keysym of the first layout.
    syms: HashMap<u32, Keysym>,
}

impl Layout {
    pub fn compile(text: &str) -> Option<Layout> {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let km = xkb::Keymap::new_from_string(&ctx, text.to_string(), xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS)?;
        let mut syms = HashMap::new();
        km.key_for_each(|km, code| {
            if let Some(&s) = km.key_get_syms_by_level(code, 0, 0).first() {
                syms.insert(code.raw(), s);
            }
        });
        Some(Layout { syms })
    }

    pub fn sym(&self, code: u32) -> Option<Keysym> {
        self.syms.get(&code).copied()
    }

    /// The key code whose unshifted symbol is `name` (case-insensitive; the lowest code wins).
    pub fn code_of(&self, name: &str) -> Option<u32> {
        let want = name.to_lowercase();
        let mut found: Option<u32> = None;
        for (&c, &s) in &self.syms {
            if xkb::keysym_get_name(s).to_lowercase() == want && found.is_none_or(|f| c < f) {
                found = Some(c);
            }
        }
        found
    }
}

fn is_modifier(name: &str) -> bool {
    matches!(
        name,
        "Shift_L" | "Shift_R" | "Control_L" | "Control_R" | "Alt_L" | "Alt_R" | "Super_L" | "Super_R" | "Meta_L" | "Meta_R"
            | "Hyper_L" | "Hyper_R" | "ISO_Level3_Shift" | "ISO_Level5_Shift" | "Caps_Lock" | "Num_Lock" | "Mode_switch"
    )
}

/// Keysym names Hyprland binds by name; everything else (punctuation, umlauts, dead keys) is
/// bound by code, which doesn't depend on the layout's keysym naming (SPEC 2026-12-04).
fn by_name(name: &str) -> bool {
    let b = name.as_bytes();
    (b.len() == 1 && b[0].is_ascii_alphanumeric())
        || (name.starts_with('F') && name.len() <= 3 && name[1..].chars().all(|c| c.is_ascii_digit()) && name.len() > 1)
        || name.starts_with("XF86")
        || name.starts_with("KP_")
        || matches!(
            name,
            "Return" | "space" | "Tab" | "Escape" | "BackSpace" | "Delete" | "Insert" | "Home" | "End" | "Prior" | "Next" | "Left"
                | "Right" | "Up" | "Down" | "Print" | "Pause" | "Scroll_Lock" | "Menu"
        )
}

/// Hyprland's key name for a pressed key (`ev_code`: evdev code, 0 when synthetic): "W", "Return",
/// "XF86AudioMute" or "code:20". None for a lone modifier.
pub fn bind_key(layout: Option<&Layout>, ev_code: u32, sym: Keysym) -> Option<String> {
    let xkb_code = ev_code + 8;
    let base = layout.filter(|_| ev_code != 0).and_then(|l| l.sym(xkb_code)).unwrap_or(sym);
    let name = xkb::keysym_get_name(base);
    if is_modifier(&name) || is_modifier(&xkb::keysym_get_name(sym)) {
        return None;
    }
    if by_name(&name) {
        return Some(if name.len() == 1 { name.to_uppercase() } else { name });
    }
    if ev_code == 0 {
        return None;
    }
    Some(format!("code:{xkb_code}"))
}

/// Display text of a keysym on a key cap.
fn sym_label(s: Keysym) -> String {
    let name = xkb::keysym_get_name(s);
    let dead = match name.as_str() {
        "dead_circumflex" => "^",
        "dead_acute" => "´",
        "dead_grave" => "`",
        "dead_tilde" => "~",
        "dead_diaeresis" => "¨",
        _ => "",
    };
    if !dead.is_empty() {
        return dead.into();
    }
    let u = xkb::keysym_to_utf8(s);
    let u = u.trim_end_matches('\0');
    if !u.is_empty() && !u.chars().any(char::is_control) && u != " " {
        // Letters as on the key cap; ß stays ß (its upper case is "SS").
        let up = u.to_uppercase();
        return if up.chars().count() == u.chars().count() { up } else { u.to_string() };
    }
    name
}

/// Label of a Hyprland key name: `code:20` becomes the layout's symbol.
pub fn key_label(layout: Option<&Layout>, key: &str) -> String {
    if let Some(n) = key.strip_prefix("code:").and_then(|n| n.trim().parse::<u32>().ok()) {
        return layout.and_then(|l| l.sym(n)).map(sym_label).unwrap_or_else(|| key.to_string());
    }
    crate::lookup::key_chip(key)
}

/// A physical id of a Hyprland key name, so `code:20` and `ssharp` count as the same key.
pub fn key_id(layout: Option<&Layout>, key: &str) -> String {
    if let Some(n) = key.strip_prefix("code:").and_then(|n| n.trim().parse::<u32>().ok()) {
        return format!("#{n}");
    }
    match layout.and_then(|l| l.code_of(key)) {
        Some(c) => format!("#{c}"),
        None => key.to_lowercase(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn unknown_keymaps_are_refused() {
        let layout = |l: &str| luneo_wmconf::Input { kb_layout: l.into(), ..Default::default() };
        assert!(known(&layout("de")) && known(&layout("us,de")));
        assert!(!known(&layout("xx-nope")) && !known(&layout("\0de")));
    }

    #[test]
    fn names() {
        assert_eq!(bind_key(None, 0, Keysym::w), Some("W".into()));
        assert_eq!(bind_key(None, 0, Keysym::Return), Some("Return".into()));
        assert_eq!(bind_key(None, 0, Keysym::Super_L), None);
        assert_eq!(bind_key(None, 0, Keysym::F12), Some("F12".into()));
        assert_eq!(bind_key(None, 0, Keysym::XF86_AudioMute), Some("XF86AudioMute".into()));
        // Punctuation without a keymap: by code.
        assert_eq!(bind_key(None, 12, Keysym::ssharp), Some("code:20".into()));
        assert_eq!(bind_key(None, 0, Keysym::ssharp), None);
    }

    pub(crate) fn german() -> Layout {
        let ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let km = xkb::Keymap::new_from_names(&ctx, "", "", "de", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS).expect("de keymap");
        Layout::compile(&km.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).expect("compile")
    }

    #[test]
    fn german_layout() {
        let l = german();
        assert_eq!(key_label(Some(&l), "code:20"), "ß");
        assert_eq!(key_label(Some(&l), "code:21"), "´");
        assert_eq!(key_label(Some(&l), "code:49"), "^");
        assert_eq!(key_label(Some(&l), "code:19"), "0");
        // Shift+1 records the key's unshifted name, ß by code, z/y as on the layout.
        assert_eq!(bind_key(Some(&l), 2, Keysym::exclam), Some("1".into()));
        assert_eq!(bind_key(Some(&l), 12, Keysym::question), Some("code:20".into()));
        assert_eq!(bind_key(Some(&l), 21, Keysym::z), Some("Z".into()));
        assert_eq!(key_id(Some(&l), "ssharp"), key_id(Some(&l), "code:20"));
    }
}
