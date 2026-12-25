//! luneod: one process for all surfaces of the luneo desktop layer.

pub mod a11y;
pub mod actions;
pub mod activation;
pub mod ai;
pub mod privacy;
pub mod procid;
pub mod app;
pub mod audit;
pub mod apps;
pub mod binds;
pub mod apptheme;
pub mod settle;
pub mod setup;
pub mod setup_desktop;
pub mod setup_idle;
pub mod setup_ai;
pub mod setup_keys;
pub mod wmc;
pub mod sessenv;
pub mod wmmigrate;
pub mod wmout;
pub mod lid;
pub mod agents;
pub mod power;
pub mod crash;
pub mod ctm;
pub mod corners;
pub mod drives;
pub mod focusfx;
pub mod frame;
pub mod pip;
pub mod games;
pub mod saver;
pub mod shmbuf;
pub mod wsdir;
pub mod wsmigrate;
pub mod appinfo;
pub mod worldsurf;
pub mod filechooser;
pub use luneo_kit::textedit;
pub mod files;
pub mod setup_apps;
pub mod setup_optional;
pub mod setup_keyboard;
pub mod netdisp;
pub mod stream;
pub mod setup_privacy;
pub mod setup_time;
pub mod setup_updates;
pub mod state;
pub mod tailscale;
pub mod wired;
pub mod setup_lists;
pub mod setup_wm;
pub mod setup_wmrules;
pub mod setup_wminput;
pub mod setup_system;
pub mod setup_device;
pub mod charge;
pub mod fingerprint;
pub mod approve;
pub mod wmfds;
pub mod bluetooth;
pub mod network;
pub mod monitors;
pub mod audio;
pub mod background;
pub mod backlight;
pub mod calc;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod daemon;
pub mod desktop;
pub mod diag;
pub mod dictate;
pub mod viewkeys;
pub use luneo_kit::emoji;
pub mod fetch;

/// A guest instance (`LUNEO_GUEST=1`): a test luneod next to the user's own one, e.g. on a nested
/// Hyprland. It leaves system-wide roles to the user's luneod: no polkit or bluetooth agent, no
/// power profile, no automount, no sleep inhibitor, no crash toasts, no app theming.
pub fn guest() -> bool {
    static G: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *G.get_or_init(|| std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// A guest that really is a test desktop: it also runs in a guest's unit (`luneo-wm-guest*.service`, scripts/wm-guest.sh).
/// Only then agents get access without the user's grant: the variable alone must not open the real desktop.
pub fn test_desktop() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| guest() && std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| c.lines().any(guest_unit)))
}

/// A cgroup line of a guest's unit.
fn guest_unit(line: &str) -> bool {
    line.rsplit('/').next().and_then(|u| u.strip_suffix(".service")).is_some_and(|n| n == "luneo-wm-guest" || n.starts_with("luneo-wm-guest-"))
}

/// Test hook for a guest: `LUNEO_GUEST_ALLOW=audio.,music.` lets it use what starts with one of
/// these prefixes although it reaches the real system (silent streams, fake files only).
pub fn guest_allowed(what: &str) -> bool {
    std::env::var("LUNEO_GUEST_ALLOW").is_ok_and(|v| allow_list_has(&v, what))
}

fn allow_list_has(list: &str, what: &str) -> bool {
    list.split(',').map(str::trim).any(|p| !p.is_empty() && what.starts_with(p))
}

/// The last line of defence below the action registry: a guest never writes to the real
/// system's services (BlueZ, NetworkManager, PipeWire, backlight, udisks, pkexec …), whoever
/// calls. `what` names the area, e.g. `bluetooth.bluez`; LUNEO_GUEST_ALLOW applies.
pub fn guest_gate(what: &str) -> Result<(), String> {
    if guest() && !guest_allowed(what) {
        return Err(format!("not on a guest desktop: {what} would reach the real system, not the guest"));
    }
    Ok(())
}

#[cfg(test)]
mod guest_allow_tests {
    #[test]
    fn guest_units() {
        assert!(super::guest_unit("0::/user.slice/user-1000.slice/user@1000.service/app.slice/luneo-wm-guest-a.service"));
        assert!(super::guest_unit("0::/x/luneo-wm-guest.service"));
        assert!(!super::guest_unit("0::/x/session.slice/luneod.service"));
        assert!(!super::guest_unit("0::/x/app.slice/app-kitty-12.scope"));
    }

    #[test]
    fn allow_list_matches_prefixes() {
        assert!(super::allow_list_has("audio.,music.", "audio.volume"));
        assert!(super::allow_list_has(" audio. , music.", "music.play"));
        assert!(!super::allow_list_has("audio.,", "bluetooth.connect"));
        assert!(!super::allow_list_has("", "audio.volume"));
    }
}
pub mod frecency;
pub mod wintypes;
pub mod idle;
pub mod outpower;
pub use luneo_kit::images;
pub mod ipc;
pub mod items;
pub mod notify;
pub mod optional;
pub mod journal;
pub mod kbd;
pub mod launch;
pub mod guide;
pub mod lock;
pub mod quit;
pub mod sleepask;
pub mod keymap;
pub mod lookup;
pub mod media;
pub mod osd;
pub mod palette;
pub mod pages;
pub mod dualview;
pub mod tabdrag;
pub mod browser;
pub mod card;
pub mod agentshell;
pub mod events;
pub mod polkit;
pub mod panel;
pub mod psi;

pub mod spawn;
pub mod status;
pub mod sysbus;
pub mod system;
pub mod tray;
pub mod theme;
pub mod themes;
pub mod ui;
pub mod updates;
