//! RetroArch as the engine: its configuration for one game, written at every start.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use luneo_beam_proto::Mode;

use crate::catalogue::{Cut, Drawn, Way};
use crate::game::Game;
use crate::{engine, pad};

/// Where RetroArch's own files are (saves, states, controller profiles): shared with a RetroArch started by hand.
pub fn home() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| crate::home().join(".config")).join("retroarch")
}

pub fn core(name: &str) -> Option<PathBuf> {
    let file = format!("{name}_libretro.so");
    [home().join("cores"), "/usr/lib/libretro".into()].into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Writes the configuration into `dir` and returns its path.
pub fn prepare(dir: &Path, game: &Game, way: &Way, cut: Option<&Cut>, resume: bool, monitor: Option<u32>) -> Result<PathBuf, String> {
    let fail = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let options = dir.join("options").join(game.system.id);
    std::fs::create_dir_all(&options).map_err(|e| fail(&options, e))?;
    // RetroArch writes all options of the core back into this file.
    let options = options.join(format!("{}.opt", game.name));
    let (remap, keys) = pad::files(game.system, &pad::layout(game.system, Some(&game.path)));
    let remaps = dir.join("remaps").join(game.system.folder);
    let file = remaps.join(format!("{}.rmp", game.system.folder));
    std::fs::create_dir_all(&remaps).and_then(|()| std::fs::write(&file, remap)).map_err(|e| fail(&file, e))?;
    let mut fixed = way.fixed.to_vec();
    fixed.extend(cut.into_iter().flat_map(|c| c.fixed));
    fixed.extend(keys.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let old = std::fs::read_to_string(&options).unwrap_or_default();
    std::fs::write(&options, merged(&old, game.system.first, &fixed)).map_err(|e| fail(&options, e))?;
    let path = dir.join("retroarch.cfg");
    let ours = config(&home(), &options, way, cut, resume, monitor, engine::settings())? + &format!("input_remapping_directory = \"{}\"\n", dir.join("remaps").display());
    // Without that button luneo's menu doesn't open, then RetroArch's does.
    let ours = if crate::setting("guide_button") { ours.replace(&home().join("autoconfig").display().to_string(), &profiles(dir)?.display().to_string()) } else { ours };
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, ours.clone() + &kept(&old, &ours)).map_err(|e| fail(&path, e))?;
    Ok(path)
}

/// RetroArch's profiles of controllers without their button for its menu: luneo's menu is on the Xbox button. An empty
/// binding in the settings doesn't do, the profile's goes first then.
fn profiles(dir: &Path) -> Result<PathBuf, String> {
    let (from, to) = (home().join("autoconfig"), dir.join("autoconfig"));
    let time = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
    let newer = |a: &Path, b: &Path| time(b).is_some_and(|b| time(a) <= Some(b));
    for d in std::fs::read_dir(&from).into_iter().flatten().flatten().filter(|d| d.path().is_dir()) {
        let out = to.join(d.file_name());
        std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            let file = out.join(f.file_name());
            if newer(&f.path(), &file) {
                continue;
            }
            // Some aren't UTF-8.
            let text = std::fs::read(f.path()).unwrap_or_default();
            let text = String::from_utf8_lossy(&text).lines().filter(|l| !l.trim_start().starts_with("input_menu_toggle")).fold(String::new(), |s, l| s + l + "\n");
            std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
        }
    }
    Ok(to)
}

/// RetroArch's own menu without a game, on the monitor: what is changed there counts for all games.
pub fn prepare_menu(dir: &Path, monitor: u32) -> Result<PathBuf, String> {
    let way = crate::catalogue::SYSTEMS[0].pal.as_ref().ok_or("no norm")?;
    let ours = config(&home(), &dir.join("options/menu.opt"), way, None, false, Some(monitor), engine::settings())?;
    let path = dir.join("retroarch.cfg");
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    std::fs::write(&path, ours.clone() + &kept(&old, &ours)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Forgets what was changed in RetroArch's menu, except the options of single games.
pub fn reset() -> Result<(), String> {
    let path = crate::state_dir().join("retroarch.cfg");
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// What RetroArch saved at its end and isn't ours. The controllers' buttons are set in the window and by RetroArch's profiles.
fn kept(old: &str, ours: &str) -> String {
    let key = |l: &str| l.split_once('=').map(|(k, _)| k.trim().to_string());
    let have: std::collections::BTreeSet<String> = ours.lines().filter_map(key).collect();
    let player = |k: &str| k.strip_prefix("input_player").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    old.lines().filter(|l| !l.starts_with('#') && key(l).is_some_and(|k| !have.contains(&k) && !player(&k) && k != "input_remapping_directory")).fold(String::new(), |s, l| s + l + "\n")
}

/// `first` fills in what isn't there, `fixed` always wins.
fn merged(old: &str, first: &[(&str, &str)], fixed: &[(&str, &str)]) -> String {
    let mut all: BTreeMap<&str, &str> = first.iter().copied().collect();
    all.extend(old.lines().filter_map(|l| {
        let (k, v) = l.split_once('=')?;
        Some((k.trim(), v.trim().trim_matches('"')))
    }));
    all.extend(fixed.iter().copied());
    all.iter().fold(String::new(), |mut s, (k, v)| {
        let _ = writeln!(s, "{k} = \"{v}\"");
        s
    })
}

fn config(home: &Path, options: &Path, way: &Way, cut: Option<&Cut>, resume: bool, monitor: Option<u32>, all: engine::Settings) -> Result<String, String> {
    let mode = Mode::from_name(way.mode).ok_or_else(|| format!("unknown mode {}", way.mode))?;
    let on = |b: bool| if b { "true" } else { "false" };
    let [x, y, w, h] = cut.map_or(way.picture, |c| c.picture);
    // The whole picture is 4:3 on the monitor; without its borders the pixels keep their shape.
    let shape = |p: [u16; 4]| f64::from(p[2]) / f64::from(p[3]);
    let whole = if way.drawn == Drawn::Upright { 3.0 / 4.0 } else { 4.0 / 3.0 };
    let aspect = whole * shape([x, y, w, h]) / shape(way.picture);
    let dir = |d: &str| home.join(d).display().to_string();
    let mut s = String::from("# Written by luneo-games at every start.\n");
    let mut set = |k: &str, v: &str| {
        let _ = writeln!(s, "{k} = \"{v}\"");
    };
    for (k, v) in [
        ("video_driver", "vulkan"),
        // Also for a window: the launcher makes it one (`place_window`). Opened as one it keeps a size of its own.
        ("video_fullscreen", "true"),
        ("video_vsync", "true"),
        ("video_max_swapchain_images", "2"),
        ("video_frame_delay", "10"),
        ("video_threaded", "false"),
        ("video_smooth", on(if monitor.is_some() { all.smooth } else { way.drawn != Drawn::Own })),
        ("video_scale_integer", on(monitor.is_some() && all.whole)),
        ("fps_show", on(all.fps)),
        // Messages are off, but the number of frames is one.
        ("video_font_enable", on(all.fps)),
        // 23: the viewport below; 20: video_aspect_ratio, as large as the monitor allows.
        ("aspect_ratio_index", if monitor.is_some() { "20" } else { "23" }),
        ("video_aspect_ratio_auto", "false"),
        // MENU_TOGGLE from the launcher; the network interface would be open to everybody.
        ("stdin_cmd_enable", "true"),
        ("auto_remaps_enable", "true"),
        // 0.5 (the middle) would add half of the free space to the viewport's place on the TV set.
        ("video_viewport_bias_x", if monitor.is_some() { "0.500000" } else { "0.000000" }),
        ("video_viewport_bias_y", if monitor.is_some() { "0.500000" } else { "0.000000" }),
        ("menu_driver", "rgui"),
        ("input_driver", "wayland"),
        ("input_joypad_driver", "udev"),
        ("pause_nonactive", "false"),
        ("audio_driver", "pipewire"),
        ("audio_sync", "true"),
        ("libretro_directory", "/usr/lib/libretro"),
        ("libretro_info_path", "/usr/share/libretro/info"),
        ("sort_savefiles_enable", "true"),
        ("sort_savestates_enable", "true"),
        // Quitting keeps the state, the next start can go on from there.
        ("savestate_auto_save", "true"),
        // What is changed in the menu stays (`kept`).
        ("config_save_on_exit", "true"),
        // Files in RetroArch's config folder must not change what the catalogue says.
        ("auto_overrides_enable", "false"),
        ("global_core_options", "true"),
    ] {
        set(k, v);
    }
    set("video_aspect_ratio", &format!("{aspect:.4}"));
    set("savestate_auto_load", if resume { "true" } else { "false" });
    set("audio_latency", &monitor.map_or(way.audio_ms, |_| 64).to_string());
    set("video_refresh_rate", &format!("{:.6}", monitor.map_or(1e9 / mode.period_ns() as f64, |mhz| f64::from(mhz) / 1000.0)));
    for (k, v) in [("x", x), ("y", y), ("width", w), ("height", h)] {
        set(&format!("custom_viewport_{k}"), &v.to_string());
    }
    set("core_options_path", &options.display().to_string());
    set("savefile_directory", &dir("saves"));
    set("savestate_directory", &dir("states"));
    set("system_directory", &dir("system"));
    set("joypad_autoconfig_dir", &dir("autoconfig"));
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::{Norm, by_id};

    #[test]
    fn options_of_the_player_stay() {
        let new = merged("a = \"mine\"\nnorm = \"pal\"\nother = \"x\"\n", &[("a", "1"), ("b", "2")], &[("norm", "ntsc")]);
        assert_eq!(new, "a = \"mine\"\nb = \"2\"\nnorm = \"ntsc\"\nother = \"x\"\n");
    }

    #[test]
    fn changes_in_the_menu_stay() {
        let old = "# x\nvideo_smooth = \"true\"\nvideo_shader_enable = \"true\"\ninput_player1_a_btn = \"3\"\ninput_players = \"2\"\n";
        assert_eq!(kept(old, "video_smooth = \"false\"\n"), "video_shader_enable = \"true\"\ninput_players = \"2\"\n");
    }

    #[test]
    fn configuration() {
        let way = by_id("c64").unwrap().way(Norm::Pal).unwrap();
        let c = config(Path::new("/r"), Path::new("/o/x.opt"), way, None, true, None, Default::default()).unwrap();
        for line in [
            "video_refresh_rate = \"50.080",
            "custom_viewport_width = \"320\"",
            "audio_latency = \"48\"",
            "savestate_auto_load = \"true\"",
            "core_options_path = \"/o/x.opt\"",
        ] {
            assert!(c.contains(line), "{line}\n{c}");
        }
        let cut = way.cut(true, true);
        let c = config(Path::new("/r"), Path::new("/o/x.opt"), way, cut, false, Some(60_000), Default::default()).unwrap();
        assert!(c.contains("custom_viewport_height = \"200\"") && c.contains("video_aspect_ratio = \"1.8133\""), "{c}");
        let sega = by_id("megadrive").unwrap().way(Norm::Pal).unwrap();
        assert!(sega.cut(true, false).is_none() && sega.cut(true, true).is_some() && sega.cut(false, true).is_none());
    }
}
