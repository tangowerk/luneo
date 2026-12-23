//! Games in Moonlight's app list (B-183 step 3): installed Steam games and desktop entries of category Game.
//!
//! App ids stay the same across runs (devices cache them and the box art): Steam games `STEAM_BASE + appid`, desktop
//! entries `DESKTOP_BASE + hash(desktop id)`. Box art is Steam's library capsule, converted to PNG once into
//! `$XDG_CACHE_HOME/luneo/stream-art/`.
//!
//! Its windows are found by the environment (`SteamAppId=` that Steam gives its games, `LUNEO_STREAM_GAME=` that a
//! desktop entry is started with), else by app id; luneod looks for them (`follow`).

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

pub const DESKTOP_BASE: u32 = 10_000;
pub const STEAM_BASE: u32 = 100_000;

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Steam(u32),
    /// Desktop id, its Exec line, StartupWMClass.
    Desktop { id: String, exec: String, wm_class: String },
}

#[derive(Clone, Debug)]
pub struct Game {
    pub id: u32,
    pub name: String,
    pub kind: Kind,
    pub art: Option<PathBuf>,
}

fn steam_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut v: Vec<PathBuf> = [".local/share/Steam", ".steam/steam"].iter().map(|p| home.join(p)).collect();
    let mut seen = Vec::new();
    v.retain(|p| {
        let c = std::fs::canonicalize(p).ok();
        c.is_some() && !seen.contains(&c) && {
            seen.push(c);
            true
        }
    });
    v
}

/// `"key" "value"` pairs of a VDF/ACF text (nesting ignored: the keys luneo reads are unique).
fn vdf_values<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    let q = format!("\"{key}\"");
    text.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix(&q)?.trim();
            rest.strip_prefix('"')?.strip_suffix('"')
        })
        .collect()
}

/// Steam's own tools, not games.
fn steam_tool(appid: u32, name: &str) -> bool {
    appid == 228980
        || name.starts_with("Proton")
        || name.starts_with("Steam Linux Runtime")
        || name.starts_with("Steamworks")
        || name == "SteamVR"
}

/// Installed Steam games: (appid, name), from every library folder.
pub fn steam_games(roots: &[PathBuf]) -> Vec<(u32, String, PathBuf)> {
    let mut libs: Vec<PathBuf> = Vec::new();
    for r in roots {
        libs.push(r.clone());
        if let Ok(t) = std::fs::read_to_string(r.join("steamapps/libraryfolders.vdf")) {
            libs.extend(vdf_values(&t, "path").into_iter().map(|p| PathBuf::from(p.replace("\\\\", "\\"))));
        }
    }
    let mut seen_libs = Vec::new();
    let mut out: Vec<(u32, String, PathBuf)> = Vec::new();
    for lib in libs {
        let Ok(c) = std::fs::canonicalize(&lib) else { continue };
        if seen_libs.contains(&c) {
            continue;
        }
        seen_libs.push(c);
        let Ok(rd) = std::fs::read_dir(lib.join("steamapps")) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if !(n.starts_with("appmanifest_") && n.ends_with(".acf")) {
                continue;
            }
            let Ok(t) = std::fs::read_to_string(e.path()) else { continue };
            let id = vdf_values(&t, "appid").first().and_then(|s| s.parse::<u32>().ok());
            let name = vdf_values(&t, "name").first().map(|s| s.to_string());
            let installed = vdf_values(&t, "StateFlags").first().and_then(|s| s.parse::<u32>().ok()).is_some_and(|f| f & 4 != 0);
            if let (Some(id), Some(name), true) = (id, name, installed)
                && !steam_tool(id, &name)
                && !out.iter().any(|g| g.0 == id)
            {
                out.push((id, name, lib.clone()));
            }
        }
    }
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}

/// Steam's portrait capsule for `appid` (librarycache/ID/[HASH/]library_600x900.jpg or
/// library_capsule.jpg).
fn steam_capsule(roots: &[PathBuf], appid: u32) -> Option<PathBuf> {
    for r in roots {
        let dir = r.join(format!("appcache/librarycache/{appid}"));
        for name in ["library_600x900.jpg", "library_capsule.jpg"] {
            if dir.join(name).is_file() {
                return Some(dir.join(name));
            }
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let p = e.path().join(name);
                    if p.is_file() {
                        return Some(p);
                    }
                }
            }
        }
        // Older Steam: flat files.
        let flat = r.join(format!("appcache/librarycache/{appid}_library_600x900.jpg"));
        if flat.is_file() {
            return Some(flat);
        }
    }
    None
}

fn art_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".cache"));
    base.join("luneo/stream-art")
}

/// A JPEG as PNG at `to` (Moonlight shows PNG box art).
fn jpeg_to_png(from: &Path, to: &Path) -> Result<(), String> {
    let data = std::fs::read(from).map_err(|e| e.to_string())?;
    let tmp = to.with_extension("tmp");
    // Some of Steam's .jpg files are PNGs.
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        std::fs::write(&tmp, &data).map_err(|e| e.to_string())?;
        return std::fs::rename(&tmp, to).map_err(|e| e.to_string());
    }
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB).set_max_width(2048).set_max_height(2048);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&data[..]), opts);
    let px = dec.decode().map_err(|e| format!("{e:?}"))?;
    let (w, h) = dec.dimensions().ok_or("no size")?;
    if px.len() != w * h * 3 {
        return Err("unexpected pixel format".into());
    }
    let f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(f), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut wr = enc.write_header().map_err(|e| e.to_string())?;
    wr.write_image_data(&px).map_err(|e| e.to_string())?;
    wr.finish().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, to).map_err(|e| e.to_string())
}

/// The PNG for app `id` from `src`, converted when missing or older than its source.
fn cached_art(id: u32, src: &Path) -> Option<PathBuf> {
    let dir = art_dir();
    let to = dir.join(format!("{id}.png"));
    let mt = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    if mt(&to).is_some_and(|t| mt(src).is_none_or(|s| t >= s)) {
        return Some(to);
    }
    let _ = std::fs::create_dir_all(&dir);
    match jpeg_to_png(src, &to) {
        Ok(()) => Some(to),
        Err(e) => {
            eprintln!("luneo-stream: box art {}: {e}", src.display());
            None
        }
    }
}

/// FNV-1a: stable across runs and builds (std's hasher isn't).
fn fnv(s: &str) -> u32 {
    s.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// Every game, Steam's first.
pub fn list() -> Vec<Game> {
    let roots = steam_roots();
    let mut v: Vec<Game> = steam_games(&roots)
        .into_iter()
        .map(|(appid, name, _)| {
            let id = STEAM_BASE + appid;
            let art = steam_capsule(&roots, appid).and_then(|src| cached_art(id, &src));
            Game { id, name, kind: Kind::Steam(appid), art }
        })
        .collect();
    for (id, text) in entries() {
        let Some((name, exec, wm_class)) = game_entry(&text) else { continue };
        // Steam's own shortcuts start games already listed; Steam and Moonlight aren't games.
        if exec.contains("steam://") || id == "steam.desktop" || id.contains("moonlight") {
            continue;
        }
        let n = DESKTOP_BASE + fnv(&id) % (STEAM_BASE - DESKTOP_BASE);
        if !v.iter().any(|g| g.id == n) {
            v.push(Game { id: n, name, kind: Kind::Desktop { id, exec, wm_class }, art: None });
        }
    }
    v
}

/// Every desktop entry: its id and text; earlier folders win.
fn entries() -> Vec<(String, String)> {
    fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
        for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if p.is_dir() {
                collect(root, &p, out);
            } else if p.extension().is_some_and(|x| x == "desktop")
                && let Ok(rel) = p.strip_prefix(root)
            {
                out.push((rel.to_string_lossy().replace('/', "-"), p));
            }
        }
    }
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for root in luneo_proto::data_dirs().iter().map(|d| d.join("applications")) {
        let mut here = Vec::new();
        collect(&root, &root, &mut here);
        here.retain(|(id, _)| !found.iter().any(|(f, _)| f == id));
        found.extend(here);
    }
    let mut v: Vec<(String, String)> = found.into_iter().filter_map(|(id, p)| Some((id, std::fs::read_to_string(p).ok()?))).collect();
    v.sort();
    v
}

/// (name, Exec, StartupWMClass) of a desktop entry that is a game and not hidden.
fn game_entry(text: &str) -> Option<(String, String, String)> {
    let main = text.lines().map(str::trim).skip_while(|l| *l != "[Desktop Entry]").skip(1).take_while(|l| !l.starts_with('['));
    let (mut name, mut exec, mut class, mut game) = (String::new(), String::new(), String::new(), false);
    for (k, v) in main.filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim(), v.trim())) {
        match k {
            "Type" if v != "Application" => return None,
            "NoDisplay" | "Hidden" if v == "true" => return None,
            "Name" => name = v.into(),
            "Exec" => exec = v.into(),
            "StartupWMClass" => class = v.into(),
            "Categories" => game = v.split(';').any(|c| c == "Game"),
            _ => {}
        }
    }
    (game && !name.is_empty() && !exec.is_empty()).then_some((name, exec, class))
}

/// The Exec line without field codes (%f, %U …).
fn exec_line(exec: &str) -> String {
    let mut out = String::new();
    let mut it = exec.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
        } else if it.next() == Some('%') {
            out.push('%');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Device ids are hex: safe in a shell word, but keep it plain anyway.
fn device_token(device: &str) -> String {
    device.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// What luneod is told to start game `g` for `device`, and how it knows its windows.
pub fn start(g: &Game, device: &str) -> (Json, Json) {
    let (line, id, env, app_ids) = match &g.kind {
        Kind::Steam(appid) => (format!("steam steam://rungameid/{appid}"), None, format!("SteamAppId={appid}"), vec![format!("steam_app_{appid}")]),
        Kind::Desktop { id, exec, wm_class } => {
            let mark = format!("LUNEO_STREAM_GAME={}", device_token(device));
            let stem = id.trim_end_matches(".desktop").to_string();
            let ids = [wm_class.clone(), stem.clone()].into_iter().filter(|s| !s.is_empty()).collect();
            (format!("env {mark} {}", exec_line(exec)), Some(stem), mark, ids)
        }
    };
    (
        json!({ "event": "follow", "device": device, "env": env, "app_ids": app_ids }),
        json!({ "event": "run", "device": device, "line": line, "id": id }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_desktop_games() {
        let f = "[Desktop Entry]\nType=Application\nName=Chess\nExec=chess --big %U\nCategories=Game;BoardGame;\nStartupWMClass=Chess\n[Desktop Action x]\nName=Other\nExec=no\n";
        let (name, exec, class) = game_entry(f).unwrap();
        assert_eq!((&*name, &*exec_line(&exec), &*class), ("Chess", "chess --big", "Chess"));
        assert!(game_entry(&f.replace("Game;", "")).is_none() && game_entry(&f.replace("Name=Chess", "NoDisplay=true")).is_none());
        let g = Game { id: 1, name, kind: Kind::Desktop { id: "org.chess.desktop".into(), exec, wm_class: class }, art: None };
        let (follow, run) = start(&g, "ab;1");
        assert_eq!((&run["line"], &run["id"]), (&json!("env LUNEO_STREAM_GAME=ab1 chess --big"), &json!("org.chess")));
        assert_eq!((&follow["env"], &follow["app_ids"]), (&json!("LUNEO_STREAM_GAME=ab1"), &json!(["Chess", "org.chess"])));
    }

    #[test]
    fn reads_steam_library() {
        let dir = std::env::temp_dir().join(format!("luneo-steam-test-{}", std::process::id()));
        let apps = dir.join("steamapps");
        std::fs::create_dir_all(&apps).unwrap();
        let acf = |id: u32, name: &str, flags: u32| format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"StateFlags\"\t\t\"{flags}\"\n}}\n");
        std::fs::write(apps.join("appmanifest_1604030.acf"), acf(1604030, "V Rising", 4)).unwrap();
        std::fs::write(apps.join("appmanifest_1493710.acf"), acf(1493710, "Proton Experimental", 4)).unwrap();
        std::fs::write(apps.join("appmanifest_228980.acf"), acf(228980, "Steamworks Common Redistributables", 4)).unwrap();
        std::fs::write(apps.join("appmanifest_10.acf"), acf(10, "Counter-Strike", 1030)).unwrap();
        std::fs::write(apps.join("appmanifest_20.acf"), acf(20, "Half-Done", 2)).unwrap();
        std::fs::write(apps.join("libraryfolders.vdf"), format!("\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n", dir.display())).unwrap();
        let g: Vec<(u32, String)> = steam_games(std::slice::from_ref(&dir)).into_iter().map(|(i, n, _)| (i, n)).collect();
        assert_eq!(g, vec![(10, "Counter-Strike".into()), (1604030, "V Rising".into())]);
        let lc = dir.join("appcache/librarycache/1604030/abc");
        std::fs::create_dir_all(&lc).unwrap();
        std::fs::write(lc.join("library_capsule.jpg"), b"x").unwrap();
        assert_eq!(steam_capsule(std::slice::from_ref(&dir), 1604030), Some(lc.join("library_capsule.jpg")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ids_are_stable() {
        assert_eq!(fnv("org.example.Game.desktop"), fnv("org.example.Game.desktop"));
        assert_eq!(fnv(""), 0x811c_9dc5);
        assert_eq!(fnv("a"), 0xe40c_292c);
    }
}

#[cfg(test)]
mod art_tests {
    /// A real Steam capsule becomes a PNG. `cargo test --release -p luneo-stream -- --ignored capsule_to_png`
    #[test]
    #[ignore]
    fn capsule_to_png() {
        let roots = super::steam_roots();
        let (appid, _, _) = super::steam_games(&roots).into_iter().find(|g| super::steam_capsule(&roots, g.0).is_some()).expect("a game with art");
        let src = super::steam_capsule(&roots, appid).unwrap();
        let to = std::env::temp_dir().join(format!("luneo-art-{}.png", std::process::id()));
        super::jpeg_to_png(&src, &to).unwrap();
        let d = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&to).unwrap()));
        let r = d.read_info().unwrap();
        let (w, h) = (r.info().width, r.info().height);
        eprintln!("{} → {w}x{h}", src.display());
        assert!(w > 100 && h > w, "portrait");
        std::fs::remove_file(&to).unwrap();
    }
}
