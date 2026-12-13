//! luneod: one process for all surfaces of the luneo desktop layer.

pub mod a11y;
pub mod actions;
pub mod ai;
pub mod app;
pub mod apps;
pub mod apptheme;
pub mod hyprconf;
pub mod setup;
pub mod setup_anim;
pub mod setup_desktop;
pub mod setup_idle;
pub mod setup_dictate;
pub mod setup_ai;
pub mod setup_whatsapp;
pub mod setup_keys;
pub mod wsmap;
pub mod winpill;
pub mod wmc;
pub mod overview;
pub mod agents;
pub mod power;
pub mod crash;
pub mod ctm;
pub mod corners;
pub mod drives;
pub mod focusfx;
pub mod saver;
pub mod shmbuf;
pub mod islands;
pub mod islecanvas;
pub mod islelinks;
pub mod islenote;
pub mod islemap;
pub mod files;
pub mod setup_apps;
pub mod setup_keyboard;
pub mod setup_time;
pub mod state;
pub mod tailscale;
pub mod music;
pub mod viz;
pub mod wired;
pub mod setup_lists;
pub mod setup_system;
pub mod setup_device;
pub mod charge;
pub mod fingerprint;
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
pub mod voicenote;
pub mod emoji;
pub mod fetch;

/// A guest instance (`LUNEO_GUEST=1`): a test luneod next to the user's own one, e.g. on a nested
/// Hyprland. It leaves system-wide roles to the user's luneod: no polkit or bluetooth agent, no
/// power profile, no automount, no sleep inhibitor, no crash toasts, no app theming.
pub fn guest() -> bool {
    static G: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *G.get_or_init(|| std::env::var_os("LUNEO_GUEST").is_some_and(|v| !v.is_empty() && v != "0"))
}
pub mod frecency;
pub mod hypr;
pub mod idle;
pub mod images;
pub mod ipc;
pub mod items;
pub mod notify;
pub mod journal;
pub mod kbd;
pub mod launch;
pub mod lock;
pub mod keymap;
pub mod lookup;
pub mod media;
pub mod minimize;
pub mod osd;
pub mod palette;
pub mod card;
pub mod chats;
pub mod chatctl;
pub mod chatview;
pub mod dnd;
pub mod polkit;
pub mod panel;
pub mod psi;

pub mod spawn;
pub mod status;
pub mod sysbus;
pub mod system;
pub mod theme;
pub mod themes;
pub mod ui;
pub mod whatsapp;
