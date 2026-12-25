//! A game's file: which system, which norm.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::arcade;
use crate::catalogue::{self, Norm, System};

#[derive(Debug, Clone)]
pub struct Game {
    pub path: PathBuf,
    /// File name without its type.
    pub name: String,
    pub system: &'static System,
    pub norm: Norm,
}

impl Game {
    pub fn open(path: &Path, system: Option<&str>, norm: Option<Norm>) -> Result<Game, String> {
        let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        let file = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let system = match system {
            Some(id) => catalogue::by_id(id).ok_or_else(|| format!("unknown system {id:?}"))?,
            // Its parts have all kinds of names, so the folder goes first.
            None if file.to_ascii_lowercase().ends_with(".zip") && catalogue::by_folder(&path).is_some_and(|s| s.id == arcade::ID) => catalogue::by_folder(&path).ok_or("")?,
            None if file.to_ascii_lowercase().ends_with(".zip") => {
                let names = zip_names(&path).map_err(|e| format!("{file}: {e}"))?;
                names.iter().find_map(|n| catalogue::by_type(n)).or_else(|| arcade_by_name(&path)).ok_or_else(|| format!("{file}: no game of a known system inside"))?
            }
            None => catalogue::by_type(&file)
                .filter(|_| !file.to_ascii_lowercase().ends_with(".bin") || is_megadrive(&path))
                .ok_or_else(|| format!("{file}: unknown file type"))?,
        };
        let norm = match norm {
            Some(n) if system.way(n).is_none() => return Err(format!("{} doesn't run in this norm yet", system.name)),
            Some(n) => n,
            None => catalogue::norm_of(&file).filter(|n| system.way(*n).is_some()).unwrap_or(system.prefers),
        };
        let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        Ok(Game { path, name, system, norm })
    }
}

fn arcade_by_name(path: &Path) -> Option<&'static System> {
    arcade::table().contains_key(path.file_stem()?.to_str()?).then(|| catalogue::by_id(arcade::ID))?
}

/// Many things are called .bin.
fn is_megadrive(path: &Path) -> bool {
    let mut b = [0; 0x110];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b[0x100..].windows(4).any(|w| w == b"SEGA")
}

/// The names in a zip file, from its directory at the end.
fn zip_names(path: &Path) -> Result<Vec<String>, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut f = File::open(path).map_err(io)?;
    let len = f.metadata().map_err(io)?.len();
    // The end record has 22 bytes and a comment of up to 64 KiB.
    let tail_len = len.min(22 + 65_535);
    let mut tail = Vec::new();
    f.seek(SeekFrom::Start(len - tail_len)).map_err(io)?;
    f.by_ref().take(tail_len).read_to_end(&mut tail).map_err(io)?;
    let broken = || "not a zip file".to_string();
    let end = (0..tail.len().saturating_sub(21)).rev().find(|&i| tail[i..].starts_with(b"PK\x05\x06")).ok_or_else(broken)?;
    let u32_at = |b: &[u8], i: usize| b.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64);
    let u16_at = |b: &[u8], i: usize| b.get(i..i + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let (size, start) = (u32_at(&tail, end + 12).ok_or_else(broken)?, u32_at(&tail, end + 16).ok_or_else(broken)?);
    if start + size > len {
        return Err(broken());
    }
    let mut dir = Vec::new();
    f.seek(SeekFrom::Start(start)).map_err(io)?;
    f.take(size).read_to_end(&mut dir).map_err(io)?;
    let (mut names, mut at) = (Vec::new(), 0);
    while dir[at.min(dir.len())..].starts_with(b"PK\x01\x02") {
        let lens = [28, 30, 32].map(|o| u16_at(&dir, at + o));
        let [Some(name), Some(extra), Some(comment)] = lens else { break };
        let Some(bytes) = dir.get(at + 46..at + 46 + name) else { break };
        names.push(String::from_utf8_lossy(bytes).into_owned());
        at += 46 + name + extra + comment;
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored, empty file `name` in a zip.
    fn zip(name: &str) -> Vec<u8> {
        let n = (name.len() as u16).to_le_bytes();
        let mut z = [b"PK\x03\x04".as_slice(), &[0; 22], &n, &[0; 2], name.as_bytes()].concat();
        let start = z.len() as u32;
        z.extend([b"PK\x01\x02".as_slice(), &[0; 24], &n, &[0; 16], name.as_bytes()].concat());
        let size = z.len() as u32 - start;
        z.extend([b"PK\x05\x06".as_slice(), &[0; 4], &[1, 0, 1, 0], &size.to_le_bytes(), &start.to_le_bytes(), &[0; 2]].concat());
        z
    }

    #[test]
    fn systems_and_norms_of_files() {
        let dir = std::env::temp_dir().join(format!("luneo-games-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let g = Game::open(&put("Axelay (Europe).zip", &zip("Axelay (Europe).sfc")), None, None).unwrap();
        assert_eq!((g.system.id, g.norm, g.name.as_str()), ("snes", Norm::Pal, "Axelay (Europe)"));
        let g = Game::open(&put("Sonic (USA, Europe).md", b""), None, None).unwrap();
        assert_eq!((g.system.id, g.norm), ("megadrive", Norm::Ntsc));
        // No NTSC C64 yet: the name alone doesn't stop it.
        let c64 = put("Game (USA).d64", b"");
        assert_eq!(Game::open(&c64, None, None).unwrap().norm, Norm::Pal);
        assert!(Game::open(&c64, None, Some(Norm::Ntsc)).is_err());
        assert!(Game::open(&put("x.zip", b"PK\x05\x06"), None, None).is_err());
        assert!(Game::open(&put("text.zip", &zip("readme.txt")), None, None).is_err());
        assert!(Game::open(&put("x.iso", b""), None, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
