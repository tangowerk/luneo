//! luneod: one process for all surfaces of the luneo desktop layer.

pub(crate) mod a11y;
pub(crate) mod actions;
pub(crate) mod activation;
pub(crate) mod ai;
pub(crate) mod privacy;
pub(crate) mod procid;
pub(crate) mod app;
pub(crate) mod audit;
pub(crate) mod apps;
pub(crate) mod binds;
pub(crate) mod apptheme;
pub(crate) mod settle;
pub(crate) mod setup;
pub(crate) mod setup_desktop;
pub(crate) mod setup_idle;
pub(crate) mod setup_ai;
pub(crate) mod setup_keys;
pub(crate) mod wmc;
pub(crate) mod sessenv;
pub(crate) mod wmout;
pub(crate) mod lid;
pub(crate) mod agents;
pub(crate) mod power;
pub(crate) mod crash;
pub(crate) mod ctm;
pub(crate) mod corners;
pub(crate) mod drives;
pub(crate) mod focusfx;
pub(crate) mod frame;
pub(crate) mod pip;
pub(crate) mod games;
pub(crate) mod saver;
pub(crate) mod shmbuf;
pub(crate) mod folders;
pub(crate) mod appinfo;
pub(crate) mod filechooser;
pub(crate) use luneo_kit::textedit;
pub(crate) mod files;
pub(crate) mod setup_apps;
pub(crate) mod setup_optional;
pub(crate) mod setup_keyboard;
pub(crate) mod netdisp;
pub(crate) mod stream;
pub(crate) mod setup_privacy;
pub(crate) mod setup_time;
pub(crate) mod setup_updates;
pub(crate) mod state;
pub(crate) mod tailscale;
pub(crate) mod wired;
pub(crate) mod setup_lists;
pub(crate) mod setup_wm;
pub(crate) mod setup_wmrules;
pub(crate) mod setup_wminput;
pub(crate) mod setup_system;
pub(crate) mod setup_device;
pub(crate) mod charge;
pub(crate) mod fingerprint;
pub(crate) mod approve;
pub(crate) mod wmfds;
pub(crate) mod bluetooth;
pub(crate) mod network;
pub(crate) mod monitors;
pub(crate) mod audio;
pub(crate) mod background;
pub(crate) mod backlight;
pub(crate) mod calc;
pub(crate) mod capture;
pub(crate) mod clipboard;
pub(crate) mod config;
pub mod daemon;
pub(crate) mod desktop;
pub(crate) mod diag;
pub(crate) mod dictate;
pub(crate) mod viewkeys;
pub(crate) use luneo_kit::emoji;
pub(crate) mod fetch;

/// A guest instance (`LUNEO_GUEST=1`): a test luneod next to the user's own one, e.g. on a nested
/// Hyprland. It leaves system-wide roles to the user's luneod: no polkit or bluetooth agent, no
/// power profile, no automount, no sleep inhibitor, no crash toasts, no app theming.
pub(crate) fn guest() -> bool {
    static G: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *G.get_or_init(|| std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// A guest that really is a test desktop: it also runs in a guest's unit (`luneo-wm-guest*.service`, scripts/wm-guest.sh).
/// Only then agents get access without the user's grant: the variable alone must not open the real desktop.
pub(crate) fn test_desktop() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| guest() && std::fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| c.lines().any(guest_unit)))
}

/// A cgroup line of a guest's unit.
fn guest_unit(line: &str) -> bool {
    line.rsplit('/').next().and_then(|u| u.strip_suffix(".service")).is_some_and(|n| n == "luneo-wm-guest" || n.starts_with("luneo-wm-guest-"))
}

/// Test hook for a guest: `LUNEO_GUEST_ALLOW=audio.,music.` lets it use what starts with one of
/// these prefixes although it reaches the real system (silent streams, fake files only).
pub(crate) fn guest_allowed(what: &str) -> bool {
    std::env::var("LUNEO_GUEST_ALLOW").is_ok_and(|v| allow_list_has(&v, what))
}

fn allow_list_has(list: &str, what: &str) -> bool {
    list.split(',').map(str::trim).any(|p| !p.is_empty() && what.starts_with(p))
}

/// The last line of defence below the action registry: a guest never writes to the real
/// system's services (BlueZ, NetworkManager, PipeWire, backlight, udisks, pkexec …), whoever
/// calls. `what` names the area, e.g. `bluetooth.bluez`; LUNEO_GUEST_ALLOW applies.
pub(crate) fn guest_gate(what: &str) -> Result<(), String> {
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
pub(crate) mod frecency;
pub(crate) mod wintypes;
pub(crate) mod idle;
pub(crate) mod outpower;
pub(crate) use luneo_kit::images;
pub(crate) mod ipc;
pub(crate) mod items;
pub(crate) mod notify;
pub(crate) mod optional;
pub(crate) mod journal;
pub(crate) mod kbd;
pub(crate) mod launch;
pub(crate) mod guide;
pub(crate) mod lock;
pub(crate) mod quit;
pub(crate) mod sleepask;
pub(crate) mod keymap;
pub(crate) mod lookup;
pub(crate) mod media;
pub(crate) mod osd;
pub(crate) mod search;
pub(crate) mod pages;
pub(crate) mod dualview;
pub(crate) mod tabdrag;
pub(crate) mod browser;
pub(crate) mod panel;
pub(crate) mod agentshell;
pub(crate) mod events;
pub(crate) mod polkit;
pub(crate) mod draw;
pub(crate) mod hits;
pub(crate) mod toasts;
pub(crate) mod psi;

pub(crate) mod child;
pub(crate) mod spawn;
pub(crate) mod status;
pub(crate) mod surface;
pub(crate) mod sysbus;
pub(crate) mod system;
pub(crate) mod tray;
pub(crate) mod theme;
pub(crate) mod themes;
pub(crate) mod ui;
pub(crate) mod updates;
