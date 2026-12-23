//! RetroArch's parts: cores from libretro's build server, and the files of the machines (Kickstarts).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::catalogue::{SYSTEMS, System};
use crate::{covers, library, retroarch, state_dir};

const SERVER: &str = "https://buildbot.libretro.com/nightly/linux/x86_64/latest";

/// Settings of all games; everything else is RetroArch's own (its changes stay in `retroarch.cfg`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// On the monitor: soft pixels, and only whole multiples of their size.
    pub smooth: bool,
    pub whole: bool,
    /// Frames per second in the picture.
    pub fps: bool,
}

fn settings_path() -> PathBuf {
    state_dir().join("engine.json")
}

pub fn settings() -> Settings {
    std::fs::read(settings_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn set(s: Settings) -> Result<(), String> {
    library::write(&settings_path(), &serde_json::to_string(&s).map_err(|e| e.to_string())?)
}

/// RetroArch's version, `None`: it isn't installed.
pub fn version() -> Option<String> {
    let o = Command::new("retroarch").arg("--version").output().ok()?;
    let all = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    let v = all.split_whitespace().find(|w| w.trim_start_matches('v').split('.').count() >= 3 && w.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit()));
    Some(v.map_or(String::new(), |v| v.trim_start_matches('v').to_string()))
}

/// Installs RetroArch from Arch's packages; polkit asks for the password.
pub fn install() -> Result<(), String> {
    let o = Command::new("pkexec").args(["pacman", "-S", "--needed", "--noconfirm", "retroarch", "libretro-core-info"]).output().map_err(|e| format!("pkexec: {e}"))?;
    if o.status.success() {
        return Ok(());
    }
    let e = String::from_utf8_lossy(&o.stderr);
    Err(e.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("RetroArch wasn't installed.").to_string())
}

/// Each core once, with the systems that use it.
pub fn cores() -> Vec<(&'static str, Vec<&'static str>)> {
    SYSTEMS.iter().fold(Vec::new(), |mut l: Vec<(&str, Vec<&str>)>, s| {
        match l.iter_mut().find(|c| c.0 == s.core) {
            Some(c) => c.1.push(s.name),
            None => l.push((s.core, vec![s.name])),
        }
        l
    })
}

fn file(core: &str) -> String {
    format!("{core}_libretro.so")
}

fn own(core: &str) -> PathBuf {
    retroarch::home().join("cores").join(file(core))
}

/// The version before the last download.
fn previous(core: &str) -> PathBuf {
    retroarch::home().join("cores/previous").join(file(core))
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Missing,
    /// From a package of the system, which also updates it.
    Package,
    /// Downloaded; whether there is one before it, and its checksum.
    Own { previous: bool, crc: u32 },
}

pub fn state(core: &str) -> State {
    match retroarch::core(core) {
        None => State::Missing,
        Some(p) if p == own(core) => State::Own { previous: previous(core).is_file(), crc: std::fs::read(&p).map_or(0, |b| crc(&b)) },
        Some(_) => State::Package,
    }
}

fn crc(b: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(b);
    c.sum()
}

/// What the server has: core → day and checksum.
pub type Index = BTreeMap<String, (String, u32)>;

pub fn index() -> Result<Index, String> {
    let l = parse_index(&String::from_utf8_lossy(&covers::get(&format!("{SERVER}/.index-extended"))?));
    if l.is_empty() { Err("The server's list can't be read.".into()) } else { Ok(l) }
}

fn parse_index(text: &str) -> Index {
    let line = |l: &str| {
        let mut w = l.split_whitespace();
        let (day, sum, name) = (w.next()?, w.next()?, w.next()?);
        Some((name.strip_suffix("_libretro.so.zip")?.to_string(), (day.to_string(), u32::from_str_radix(sum, 16).ok()?)))
    };
    text.lines().filter_map(line).collect()
}

/// Downloads a core, checks it and puts it in place; the one before is kept.
pub fn download(core: &str) -> Result<(), String> {
    let index = index()?;
    let want = index.get(core).ok_or("The server doesn't have this core.")?.1;
    let zip = covers::get(&format!("{SERVER}/{}.zip", file(core)))?;
    let so = unzip(&zip, &file(core)).ok_or("The download is damaged.")?;
    if crc(&so) != want || !so.starts_with(b"\x7fELF") {
        return Err("The download doesn't match the server's checksum.".into());
    }
    let to = own(core);
    let tmp = to.with_extension("part");
    let io = |e: std::io::Error| format!("{}: {e}", to.display());
    std::fs::create_dir_all(previous(core).parent().unwrap_or(&to)).and_then(|()| std::fs::write(&tmp, &so)).map_err(io)?;
    if to.is_file() && std::fs::read(&to).is_ok_and(|b| crc(&b) != want) {
        std::fs::rename(&to, previous(core)).map_err(io)?;
    }
    std::fs::rename(&tmp, &to).map_err(io)
}

/// Swaps a core with the one before.
pub fn back(core: &str) -> Result<(), String> {
    let (now, old) = (own(core), previous(core));
    let tmp = now.with_extension("part");
    std::fs::rename(&now, &tmp).and_then(|()| std::fs::rename(&old, &now)).and_then(|()| std::fs::rename(&tmp, &old)).map_err(|e| e.to_string())
}

pub fn remove(core: &str) -> Result<(), String> {
    let _ = std::fs::remove_file(previous(core));
    std::fs::remove_file(own(core)).map_err(|e| e.to_string())
}

/// One file out of a zip file in memory.
fn unzip(zip: &[u8], name: &str) -> Option<Vec<u8>> {
    let n = |at: usize, len: usize| Some(zip.get(at..at + len)?.iter().rev().fold(0usize, |v, b| v << 8 | usize::from(*b)));
    let end = (0..zip.len().saturating_sub(21)).rev().take(66_000).find(|&i| zip[i..].starts_with(b"PK\x05\x06"))?;
    let mut at = n(end + 16, 4)?;
    for _ in 0..n(end + 10, 2)? {
        let (kind, packed, size, len) = (n(at + 10, 2)?, n(at + 20, 4)?, n(at + 24, 4)?, n(at + 28, 2)?);
        if zip.get(at + 46..at + 46 + len)? == name.as_bytes() {
            let head = n(at + 42, 4)?;
            let from = head + 30 + n(head + 26, 2)? + n(head + 28, 2)?;
            let data = zip.get(from..from + packed)?;
            let mut out = Vec::new();
            match kind {
                0 => out.extend_from_slice(data),
                8 => _ = flate2::read::DeflateDecoder::new(data).take(256 << 20).read_to_end(&mut out).ok()?,
                _ => return None,
            }
            return (out.len() == size).then_some(out);
        }
        at += 46 + len + n(at + 30, 2)? + n(at + 32, 2)?;
    }
    None
}

/// Where a machine's file is looked for: folders with these names beside or above the collections.
const BIOS: &[&str] = &["_bios", "bios", "BIOS", "system"];

/// Copies the files a system can use from the collections' BIOS folder; says which needed ones are missing.
pub fn files(s: &System, collections: &[PathBuf]) -> Vec<&'static str> {
    let dir = retroarch::home().join("system");
    let mut missing = Vec::new();
    for (name, what, needed) in s.files {
        let to = dir.join(name);
        if to.is_file() || find(name, collections).is_some_and(|from| copy(&from, &to).is_ok()) {
            continue;
        }
        if *needed {
            missing.push(*what);
        }
    }
    missing
}

fn find(name: &str, collections: &[PathBuf]) -> Option<PathBuf> {
    collections.iter().flat_map(|c| c.ancestors().take(3)).flat_map(|d| BIOS.iter().map(move |b| d.join(b).join(name))).find(|p| p.is_file())
}

fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to.parent().unwrap_or(to))?;
    let tmp = to.with_extension("part");
    std::fs::copy(from, &tmp)?;
    std::fs::rename(&tmp, to)
}

/// Which files of a system are there, for the page: name, what it is, needed, there.
pub fn present(s: &System) -> Vec<(&'static str, &'static str, bool, bool)> {
    let dir = retroarch::home().join("system");
    s.files.iter().map(|(n, w, needed)| (*n, *w, *needed, dir.join(n).is_file())).collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn the_servers_list() {
        let l = parse_index("2026-12-22 05f0afbb puae_libretro.so.zip\nrubbish\n2026-12-22 xyz a_libretro.so.zip\n");
        assert_eq!(l.len(), 1);
        assert_eq!(l["puae"], ("2026-12-22".to_string(), 0x05f0_afbb));
        assert_eq!(cores().iter().find(|c| c.0 == "genesis_plus_gx").unwrap().1, ["Mega Drive", "Master System"]);
    }

    #[test]
    fn a_file_out_of_a_zip() {
        let data = b"\x7fELF and more and more and more".repeat(20);
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&data).unwrap();
        let z = z.finish().unwrap();
        let (p, s) = ((z.len() as u32).to_le_bytes(), (data.len() as u32).to_le_bytes());
        let mut f = [b"PK\x03\x04".as_slice(), &[0; 4], &[8, 0], &[0; 8], &p, &s, &[4, 0, 2, 0], b"a.so", b"xx", &z].concat();
        let dir = f.len() as u32;
        f.extend([b"PK\x01\x02".as_slice(), &[0; 6], &[8, 0], &[0; 8], &p, &s, &[4, 0], &[0; 12], &[0; 4], b"a.so"].concat());
        f.extend([b"PK\x05\x06".as_slice(), &[0; 6], &[1, 0], &[0; 4], &dir.to_le_bytes(), &[0; 2]].concat());
        assert_eq!(unzip(&f, "a.so").unwrap(), data);
        assert!(unzip(&f, "b.so").is_none() && unzip(&f[..f.len() - 30], "a.so").is_none() && unzip(b"", "a").is_none());
    }
}
