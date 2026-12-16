//! luneo-wm's own key bindings (A-09): the combinations luneo-wm runs itself before any binding
//! luneod registers over luneo_wm_v1 (crates/wm input.rs `builtin`). One list for both sides:
//! luneo-wm matches keys against it, luneod leaves these combinations out of its key lookup (a
//! bind of luneod's on one of them never runs) and can show them as luneo-wm's own.

/// Modifier bits as luneo_wm_v1 sends them (`bind`, `test_key`).
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 4;
pub const MOD_ALT: u32 = 8;
pub const MOD_SUPER: u32 = 64;

/// What a builtin bind listens to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Keysyms of the key's base level (Latin letters in either case).
    Sym(&'static [u32]),
    /// An XKB keycode, whatever the layout puts there; `typed` are the keysyms that key usually
    /// gives (grave on US, dead_circumflex on German keyboards), for luneod's lookup, which knows
    /// a bind by its keysym name.
    Code { code: u32, typed: &'static [u32] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinBind {
    /// MOD_* bits, exactly (no extra modifier).
    pub mods: u32,
    pub key: Key,
    /// The combination as luneo.toml writes keys ("SUPER + Left").
    pub keys: &'static str,
    /// luneo-wm's action: go-left/right/up/down/next/prev/1…9, swap-left/right/up/down/master,
    /// send-1…9, screen-left/right, send-screen-left/right, grid, map, terminal, quit, split-toggle.
    pub action: &'static str,
    /// For a cheat sheet.
    pub desc: &'static str,
    /// Only in the nested split test bed (`LUNEO_WM_SPLIT=2`): elsewhere the keys pass on.
    pub test_bed: bool,
    /// Passes a shortcuts inhibitor (a VM or remote desktop in front): the ways out.
    pub rescue: bool,
}

const LEFT: u32 = 0xff51;
const UP: u32 = 0xff52;
const RIGHT: u32 = 0xff53;
const DOWN: u32 = 0xff54;
const RETURN: u32 = 0xff0d;
const ESCAPE: u32 = 0xff1b;
const TAB: u32 = 0xff09;
const ISO_LEFT_TAB: u32 = 0xfe20;
/// XKB keycode of the key left of 1 (evdev 41 + 8).
pub const KEY_GRAVE_XKB: u32 = 41 + 8;
/// grave, asciicircum, dead_circumflex, dead_grave.
const GRAVE_TYPED: &[u32] = &[0x60, 0x5e, 0xfe52, 0xfe50];

const fn b(mods: u32, key: Key, keys: &'static str, action: &'static str, desc: &'static str) -> BuiltinBind {
    BuiltinBind { mods, key, keys, action, desc, test_bed: false, rescue: false }
}

const fn sym(s: &'static [u32]) -> Key {
    Key::Sym(s)
}

const SUPER: u32 = MOD_SUPER;
const SUPER_SHIFT: u32 = MOD_SUPER | MOD_SHIFT;
const SUPER_ALT: u32 = MOD_SUPER | MOD_ALT;

/// luneo-wm's own keys, in the order luneo-wm checks them.
pub const BUILTIN_BINDS: &[BuiltinBind] = &[
    b(SUPER_ALT, sym(&[LEFT]), "SUPER + ALT + Left", "screen-left", "Focus the output on the left"),
    b(SUPER_ALT, sym(&[RIGHT]), "SUPER + ALT + Right", "screen-right", "Focus the output on the right"),
    b(SUPER_ALT | MOD_SHIFT, sym(&[LEFT]), "SUPER + ALT + SHIFT + Left", "send-screen-left", "Send the window to the output on the left"),
    b(SUPER_ALT | MOD_SHIFT, sym(&[RIGHT]), "SUPER + ALT + SHIFT + Right", "send-screen-right", "Send the window to the output on the right"),
    b(SUPER_ALT, sym(&[UP]), "SUPER + ALT + Up", "screen-up", "Focus the output above"),
    b(SUPER_ALT, sym(&[DOWN]), "SUPER + ALT + Down", "screen-down", "Focus the output below"),
    b(SUPER_ALT | MOD_SHIFT, sym(&[UP]), "SUPER + ALT + SHIFT + Up", "send-screen-up", "Send the window to the output above"),
    b(SUPER_ALT | MOD_SHIFT, sym(&[DOWN]), "SUPER + ALT + SHIFT + Down", "send-screen-down", "Send the window to the output below"),
    BuiltinBind {
        test_bed: true,
        ..b(MOD_SUPER | MOD_CTRL | MOD_ALT, sym(&[0x6f]), "SUPER + CTRL + ALT + O", "split-toggle", "Unplug or plug in LUNEO-2 (test bed)")
    },
    b(SUPER, sym(&[LEFT]), "SUPER + Left", "go-left", "Focus the window on the left"),
    b(SUPER, sym(&[RIGHT]), "SUPER + Right", "go-right", "Focus the window on the right"),
    b(SUPER, sym(&[UP]), "SUPER + Up", "go-up", "Focus the window above"),
    b(SUPER, sym(&[DOWN]), "SUPER + Down", "go-down", "Focus the window below"),
    b(SUPER_SHIFT, sym(&[LEFT]), "SUPER + SHIFT + Left", "swap-left", "Swap the window with its left neighbour"),
    b(SUPER_SHIFT, sym(&[RIGHT]), "SUPER + SHIFT + Right", "swap-right", "Swap the window with its right neighbour"),
    b(SUPER_SHIFT, sym(&[UP]), "SUPER + SHIFT + Up", "swap-up", "Swap the window with the one above"),
    b(SUPER_SHIFT, sym(&[DOWN]), "SUPER + SHIFT + Down", "swap-down", "Swap the window with the one below"),
    b(MOD_SUPER | MOD_CTRL, sym(&[RETURN]), "SUPER + CTRL + Return", "swap-master", "Make the window the master"),
    BuiltinBind { rescue: true, ..b(MOD_CTRL | MOD_ALT, sym(&[RETURN]), "CTRL + ALT + Return", "terminal", "Open a terminal") },
    BuiltinBind { rescue: true, ..b(SUPER_SHIFT, sym(&[ESCAPE]), "SUPER + SHIFT + Escape", "quit", "Leave the session") },
    b(SUPER, sym(&[TAB]), "SUPER + Tab", "go-next", "Next workspace with windows"),
    b(SUPER_SHIFT, sym(&[TAB, ISO_LEFT_TAB]), "SUPER + SHIFT + Tab", "go-prev", "Previous workspace with windows"),
    b(SUPER, sym(&[0x6c]), "SUPER + L", "layout-next", "Next workspace layout: master, grid, dwindle, columns"),
    b(SUPER, Key::Code { code: KEY_GRAVE_XKB, typed: GRAVE_TYPED }, "SUPER + code:49", "map", "The map of all workspaces"),
    b(SUPER, sym(&[0x31]), "SUPER + 1", "go-1", "Workspace 1"),
    b(SUPER, sym(&[0x32]), "SUPER + 2", "go-2", "Workspace 2"),
    b(SUPER, sym(&[0x33]), "SUPER + 3", "go-3", "Workspace 3"),
    b(SUPER, sym(&[0x34]), "SUPER + 4", "go-4", "Workspace 4"),
    b(SUPER, sym(&[0x35]), "SUPER + 5", "go-5", "Workspace 5"),
    b(SUPER, sym(&[0x36]), "SUPER + 6", "go-6", "Workspace 6"),
    b(SUPER, sym(&[0x37]), "SUPER + 7", "go-7", "Workspace 7"),
    b(SUPER, sym(&[0x38]), "SUPER + 8", "go-8", "Workspace 8"),
    b(SUPER, sym(&[0x39]), "SUPER + 9", "go-9", "Workspace 9"),
    b(SUPER_SHIFT, sym(&[0x31]), "SUPER + SHIFT + 1", "send-1", "Move the window to workspace 1"),
    b(SUPER_SHIFT, sym(&[0x32]), "SUPER + SHIFT + 2", "send-2", "Move the window to workspace 2"),
    b(SUPER_SHIFT, sym(&[0x33]), "SUPER + SHIFT + 3", "send-3", "Move the window to workspace 3"),
    b(SUPER_SHIFT, sym(&[0x34]), "SUPER + SHIFT + 4", "send-4", "Move the window to workspace 4"),
    b(SUPER_SHIFT, sym(&[0x35]), "SUPER + SHIFT + 5", "send-5", "Move the window to workspace 5"),
    b(SUPER_SHIFT, sym(&[0x36]), "SUPER + SHIFT + 6", "send-6", "Move the window to workspace 6"),
    b(SUPER_SHIFT, sym(&[0x37]), "SUPER + SHIFT + 7", "send-7", "Move the window to workspace 7"),
    b(SUPER_SHIFT, sym(&[0x38]), "SUPER + SHIFT + 8", "send-8", "Move the window to workspace 8"),
    b(SUPER_SHIFT, sym(&[0x39]), "SUPER + SHIFT + 9", "send-9", "Move the window to workspace 9"),
];

/// Lower case for Latin letters (binds are case-insensitive).
pub fn sym_lower(k: u32) -> u32 {
    if (0x41..=0x5a).contains(&k) { k + 0x20 } else { k }
}

/// The builtin luneo-wm runs for a key press: `sym` the keysym of the key's base level, `code`
/// its XKB keycode. `test_bed`: the split test bed is on.
pub fn builtin_bind(mods: u32, sym: u32, code: u32, test_bed: bool) -> Option<&'static BuiltinBind> {
    BUILTIN_BINDS.iter().find(|b| {
        b.mods == mods
            && (test_bed || !b.test_bed)
            && match b.key {
                Key::Sym(s) => s.iter().any(|&k| sym_lower(k) == sym_lower(sym)),
                Key::Code { code: c, .. } => c == code,
            }
    })
}

/// For luneod's lookup: the builtin that takes a bind's combination before luneod's bind sees
/// it (`sym` 0 for a bind by keycode, `code` 0 for one by keysym). Test-bed keys don't count.
pub fn intercepted(mods: u32, sym: u32, code: u32) -> Option<&'static BuiltinBind> {
    BUILTIN_BINDS.iter().find(|b| {
        b.mods == mods
            && !b.test_bed
            && match b.key {
                Key::Sym(s) => sym != 0 && s.iter().any(|&k| sym_lower(k) == sym_lower(sym)),
                Key::Code { code: c, typed } => (code != 0 && c == code) || (sym != 0 && typed.contains(&sym)),
            }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_match_case_insensitively_and_by_code() {
        assert_eq!(builtin_bind(MOD_SUPER, 0x4c, 0, false).map(|b| b.action), Some("layout-next"));
        assert_eq!(builtin_bind(MOD_SUPER, 0x67, 0, false), None, "Super+G is free since R2");
        assert_eq!(builtin_bind(MOD_SUPER | MOD_SHIFT, ISO_LEFT_TAB, 23, false).map(|b| b.action), Some("go-prev"));
        assert_eq!(builtin_bind(MOD_SUPER, 0xfe52, KEY_GRAVE_XKB, false).map(|b| b.action), Some("map"));
        assert_eq!(builtin_bind(MOD_SUPER, 0x60, 0, false), None, "luneo-wm goes by the key, not the keysym");
        // Exact modifiers: Super+Ctrl+Left is nobody's, Super+Alt+Up focuses the monitor above.
        assert_eq!(builtin_bind(MOD_SUPER | MOD_CTRL, LEFT, 0, false), None);
        assert_eq!(builtin_bind(MOD_SUPER | MOD_ALT, UP, 0, false).map(|b| b.action), Some("screen-up"));
        // The test bed's key only in the test bed.
        let o = |t| builtin_bind(MOD_SUPER | MOD_CTRL | MOD_ALT, 0x6f, 0, t).map(|b| b.action);
        assert_eq!((o(false), o(true)), (None, Some("split-toggle")));
    }

    #[test]
    fn luneod_binds_on_builtin_combos_are_intercepted() {
        assert_eq!(intercepted(MOD_SUPER, 0x60, 0).map(|b| b.action), Some("map"), "SUPER + grave");
        assert_eq!(intercepted(MOD_SUPER, 0, KEY_GRAVE_XKB).map(|b| b.action), Some("map"), "SUPER + code:49");
        assert_eq!(intercepted(MOD_SUPER, 0x35, 0).map(|b| b.action), Some("go-5"));
        assert!(intercepted(MOD_SUPER, 0x20, 0).is_none(), "SUPER + space is luneod's palette");
        assert!(intercepted(MOD_SUPER | MOD_CTRL | MOD_ALT, 0x6f, 0).is_none());
    }

    #[test]
    fn every_builtin_is_listed_once() {
        for (i, a) in BUILTIN_BINDS.iter().enumerate() {
            for c in &BUILTIN_BINDS[i + 1..] {
                assert!(a.action != c.action, "{} twice", a.action);
                assert!(!(a.mods == c.mods && a.key == c.key), "{} and {} share keys", a.keys, c.keys);
            }
        }
    }
}
