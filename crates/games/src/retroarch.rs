//! RetroArch as the engine: its configuration for one game, written at every start.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use luneo_beam_proto::Mode;

use crate::catalogue::Way;
use crate::game::Game;
use crate::pad;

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
pub fn prepare(dir: &Path, game: &Game, way: &Way, resume: bool, monitor: Option<u32>) -> Result<PathBuf, String> {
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
    fixed.extend(keys.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let old = std::fs::read_to_string(&options).unwrap_or_default();
    std::fs::write(&options, merged(&old, game.system.first, &fixed)).map_err(|e| fail(&options, e))?;
    let path = dir.join("retroarch.cfg");
    std::fs::write(&path, config(&home(), &options, way, resume, monitor)? + &format!("input_remapping_directory = \"{}\"\n", dir.join("remaps").display())).map_err(|e| fail(&path, e))?;
    Ok(path)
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

fn config(home: &Path, options: &Path, way: &Way, resume: bool, monitor: Option<u32>) -> Result<String, String> {
    let mode = Mode::from_name(way.mode).ok_or_else(|| format!("unknown mode {}", way.mode))?;
    let [x, y, w, h] = way.picture;
    let dir = |d: &str| home.join(d).display().to_string();
    let mut s = String::from("# Written by luneo-games at every start.\n");
    let mut set = |k: &str, v: &str| {
        let _ = writeln!(s, "{k} = \"{v}\"");
    };
    for (k, v) in [
        ("video_driver", "vulkan"),
        ("video_fullscreen", "true"),
        ("video_vsync", "true"),
        ("video_max_swapchain_images", "2"),
        ("video_frame_delay", "10"),
        ("video_threaded", "false"),
        ("video_smooth", "false"),
        ("video_scale_integer", "false"),
        ("video_font_enable", "false"),
        // 23: the viewport below; 0: 4:3, as large as the monitor allows.
        ("aspect_ratio_index", if monitor.is_some() { "0" } else { "23" }),
        ("auto_remaps_enable", "true"),
        // The default 0.5 adds half of the free space to the viewport's place.
        ("video_viewport_bias_x", "0.000000"),
        ("video_viewport_bias_y", "0.000000"),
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
        ("config_save_on_exit", "false"),
        // Files in RetroArch's config folder must not change what the catalogue says.
        ("auto_overrides_enable", "false"),
        ("global_core_options", "true"),
    ] {
        set(k, v);
    }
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
    fn configuration() {
        let way = by_id("c64").unwrap().way(Norm::Pal).unwrap();
        let c = config(Path::new("/r"), Path::new("/o/x.opt"), way, true, None).unwrap();
        for line in [
            "video_refresh_rate = \"50.080",
            "custom_viewport_width = \"320\"",
            "audio_latency = \"48\"",
            "savestate_auto_load = \"true\"",
            "core_options_path = \"/o/x.opt\"",
        ] {
            assert!(c.contains(line), "{line}\n{c}");
        }
    }
}
