//! Steam's games, from its own files: what the user owns, what is installed, pictures. Works without Steam running and
//! without network. The formats are Steam's inside; what can't be read is left out, installed games are always found.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// `path` of a Steam game in the library and in running.json: "steam:APPID".
pub fn path(id: u32) -> PathBuf {
    format!("steam:{id}").into()
}

pub fn id(path: &Path) -> Option<u32> {
    path.to_str()?.strip_prefix("steam:")?.parse().ok()
}

/// What can be done with it now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum State {
    Missing,
    /// Bytes there and in all; 0 in all: not known yet.
    Loading(u64, u64),
    /// Installed; whether an update waits (Steam loads it at the start).
    Ready { update: bool },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub id: u32,
    pub state: State,
    /// On the disk, in bytes.
    pub size: u64,
    pub cover: Option<PathBuf>,
    /// "full", "partial" or nothing known.
    pub pad: String,
    /// Valve's verdict for the Steam Deck: 1 unsupported, 2 playable, 3 verified, 0 unknown.
    pub deck: u8,
    /// Runs without Proton.
    pub native: bool,
    /// Steam shows the game a controller of its own, an ordinary Xbox one ("Steam Input").
    pub input: bool,
}

#[derive(Debug, Clone)]
pub struct Owned {
    pub name: String,
    pub info: Info,
    /// Unix time, and seconds in all: Steam's own, of all computers.
    pub last: u64,
    pub secs: u64,
}

/// Steam's folder, if it was ever started here.
pub fn root() -> Option<PathBuf> {
    let base = std::env::var_os("LUNEO_STEAM_ROOT").map(PathBuf::from);
    base.into_iter().chain([crate::home().join(".local/share/Steam"), crate::home().join(".steam/steam")]).find(|p| p.join("steamapps").is_dir())
}

/// A node of Steam's text and binary key-value files. Keys are compared in lower case: Steam isn't consistent.
#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    Number(u64),
    Map(BTreeMap<String, Node>),
}

impl Node {
    fn get(&self, path: &str) -> Option<&Node> {
        path.split('/').try_fold(self, |n, k| match n {
            Node::Map(m) => m.get(k),
            _ => None,
        })
    }

    fn text(&self, path: &str) -> &str {
        match self.get(path) {
            Some(Node::Text(s)) => s,
            _ => "",
        }
    }

    fn number(&self, path: &str) -> u64 {
        match self.get(path) {
            Some(Node::Number(n)) => *n,
            Some(Node::Text(s)) => s.parse().unwrap_or(0),
            _ => 0,
        }
    }

    fn map(&self, path: &str) -> impl Iterator<Item = (&String, &Node)> {
        match self.get(path) {
            Some(Node::Map(m)) => Some(m.iter()),
            _ => None,
        }
        .into_iter()
        .flatten()
    }
}

/// `"key" "value"` and `"key" { … }`.
fn text(s: &str) -> Node {
    fn word(it: &mut std::iter::Peekable<std::str::Chars>) -> Option<String> {
        loop {
            match it.next()? {
                '"' => break,
                '/' => while it.next_if(|c| *c != '\n').is_some() {},
                c @ ('{' | '}') => return Some(c.into()),
                _ => {}
            }
        }
        // Told from a bracket of the file itself.
        let mut out = String::from("\"");
        while let Some(c) = it.next() {
            match c {
                '"' => break,
                '\\' => out.extend(it.next().map(|c| if c == 'n' { '\n' } else { c })),
                c => out.push(c),
            }
        }
        Some(out)
    }
    fn map(it: &mut std::iter::Peekable<std::str::Chars>, depth: u32) -> Node {
        let mut m = BTreeMap::new();
        while let Some(k) = word(it).filter(|k| k != "}") {
            let Some(v) = word(it) else { break };
            let v = match v.as_str() {
                "}" => break,
                "{" if depth > 40 => break,
                "{" => map(it, depth + 1),
                v => Node::Text(v[1..].into()),
            };
            m.insert(k.trim_start_matches('"').to_lowercase(), v);
        }
        Node::Map(m)
    }
    map(&mut s.chars().peekable(), 0)
}

fn u32_at(b: &[u8], i: &mut usize) -> Option<u32> {
    let v = b.get(*i..*i + 4)?;
    *i += 4;
    Some(u32::from_le_bytes(v.try_into().ok()?))
}

fn string(b: &[u8], i: &mut usize) -> Option<String> {
    let s = b.get(*i..)?;
    let n = s.iter().position(|c| *c == 0)?;
    *i += n + 1;
    Some(String::from_utf8_lossy(&s[..n]).into_owned())
}

/// One map of a binary file, up to its end mark. `keys`: the file has its keys in a table and only numbers in the maps.
fn binary(b: &[u8], i: &mut usize, keys: Option<&[String]>, depth: u32) -> Option<Node> {
    let mut m = BTreeMap::new();
    loop {
        let kind = *b.get(*i)?;
        *i += 1;
        if kind == 8 {
            return Some(Node::Map(m));
        }
        let k = match keys {
            Some(t) => t.get(u32_at(b, i)? as usize)?.clone(),
            None => string(b, i)?.to_lowercase(),
        };
        let v = match kind {
            0 if depth < 40 => binary(b, i, keys, depth + 1)?,
            1 => Node::Text(string(b, i)?),
            2 | 3 => Node::Number(u32_at(b, i)?.into()),
            7 | 10 => Node::Number(u64::from(u32_at(b, i)?) | u64::from(u32_at(b, i)?) << 32),
            _ => return None,
        };
        m.insert(k, v);
    }
}

fn find(b: &[u8], what: &[u8], from: usize) -> Option<usize> {
    b.get(from..)?.windows(what.len()).position(|w| w == what).map(|p| p + from)
}

/// The apps in one file of `appcache/appinfo`: maps "appinfo" with the "appid" first, keys from the table that begins with these two.
fn apps(b: &[u8]) -> Vec<Node> {
    let Some(table) = find(b, b"appinfo\0appid\0", 0) else { return Vec::new() };
    let mut keys = Vec::new();
    let mut i = table;
    while let Some(k) = string(b, &mut i) {
        keys.push(k.to_lowercase());
    }
    let (mut out, mut at) = (Vec::new(), 0);
    // A map with key 0, in it a number with key 1.
    while let Some(p) = find(b, &[0, 0, 0, 0, 0, 2, 1, 0, 0, 0], at) {
        let mut i = p + 5;
        match binary(b, &mut i, Some(&keys), 0) {
            Some(n) => {
                out.push(n);
                at = i;
            }
            None => at = p + 1,
        }
    }
    out
}

/// The apps in all packages the user has.
fn licensed(b: &[u8]) -> HashSet<u32> {
    let (mut out, mut at) = (HashSet::new(), 0);
    while let Some(p) = find(b, b"\x02packageid\0", at) {
        let mut i = p;
        at = p + 1;
        if let Some(n) = binary(b, &mut i, None, 0) {
            out.extend(n.map("appids").filter_map(|(_, v)| if let Node::Number(n) = v { u32::try_from(*n).ok() } else { None }));
            at = i;
        }
    }
    out
}

/// Steam's own tools, which are installed like games.
fn tool(id: u32, name: &str) -> bool {
    id == 228_980 || ["Proton", "Steam Linux Runtime", "Steamworks", "SteamVR"].iter().any(|t| name.starts_with(t))
}

/// Folders with games, on all disks.
fn libraries(root: &Path) -> Vec<PathBuf> {
    let list = text(&std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")).unwrap_or_default());
    let mut seen = HashSet::new();
    let more = list.map("libraryfolders").map(|(_, n)| PathBuf::from(n.text("path"))).collect::<Vec<_>>();
    std::iter::once(root.to_path_buf()).chain(more).filter(|p| p.canonicalize().is_ok_and(|c| seen.insert(c))).map(|p| p.join("steamapps")).collect()
}

/// StateFlags: 4 installed, 2 an update is needed; what is being loaded has more, and the numbers of bytes.
fn state(m: &Node) -> State {
    let flags = m.number("appstate/stateflags");
    let (all, there) = (m.number("appstate/bytestodownload"), m.number("appstate/bytesdownloaded"));
    match flags {
        f if f & 4 != 0 => State::Ready { update: f & 2 != 0 },
        0 | 1 => State::Missing,
        _ => State::Loading(there.min(all), all),
    }
}

/// Installed or on their way: id, name, state, size.
fn installed(root: &Path) -> HashMap<u32, (String, State, u64)> {
    let mut out = HashMap::new();
    for e in libraries(root).iter().flat_map(std::fs::read_dir).flatten().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if !n.starts_with("appmanifest_") || !n.ends_with(".acf") {
            continue;
        }
        let m = text(&std::fs::read_to_string(e.path()).unwrap_or_default());
        let (id, name) = (m.number("appstate/appid") as u32, m.text("appstate/name"));
        if id != 0 && !tool(id, name) && state(&m) != State::Missing {
            out.insert(id, (name.to_string(), state(&m), m.number("appstate/sizeondisk")));
        }
    }
    out
}

/// The state of one game, read again.
pub fn state_of(id: u32) -> State {
    let file = format!("appmanifest_{id}.acf");
    let found = root().and_then(|r| libraries(&r).iter().find_map(|l| std::fs::read_to_string(l.join(&file)).ok()));
    found.map_or(State::Missing, |t| state(&text(&t)))
}

/// What an installed game is called.
pub fn name_of(id: u32) -> Option<String> {
    let name = installed(&root()?).remove(&id)?.0;
    Some(plain(&name))
}

/// What Steam keeps for the account that was used last.
fn local(root: &Path) -> Node {
    let newest = std::fs::read_dir(root.join("userdata")).into_iter().flatten().flatten().map(|e| e.path().join("config/localconfig.vdf"));
    let Some(file) = newest.max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok()) else { return text("") };
    text(&std::fs::read_to_string(file).unwrap_or_default())
}

/// When and how long.
fn played(n: &Node) -> HashMap<u32, (u64, u64)> {
    n.map("userlocalconfigstore/software/valve/steam/apps").filter_map(|(id, a)| Some((id.parse().ok()?, (a.number("lastplayed"), a.number("playtime") * 60)))).collect()
}

/// The upright picture, else the wide one.
fn cover(root: &Path, id: u32) -> Option<PathBuf> {
    let dir = root.join(format!("appcache/librarycache/{id}"));
    let deeper: Vec<PathBuf> = std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    ["library_600x900.jpg", "library_capsule.jpg", "header.jpg", "library_header.jpg"]
        .iter()
        .find_map(|n| std::iter::once(&dir).chain(&deeper).map(|d| d.join(n)).find(|p| p.is_file()))
}

/// Without the signs of the lawyers.
fn plain(name: &str) -> String {
    name.replace(['™', '®', '©'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// All games the user has; those that are installed also when the rest can't be read.
pub fn games(root: &Path) -> Vec<Owned> {
    let (mut here, local) = (installed(root), local(root));
    let played = played(&local);
    let mine = licensed(&std::fs::read(root.join("appcache/packageinfo.vdf")).unwrap_or_default());
    let mut out: Vec<Owned> = Vec::new();
    let mut seen = HashSet::new();
    let mut put = |id: u32, name: &str, app: Option<&Node>, here: Option<(String, State, u64)>| {
        let (last, secs) = played.get(&id).copied().unwrap_or_default();
        let (state, size) = here.map_or((State::Missing, 0), |h| (h.1, h.2));
        let of = |k: &str| app.map_or("", |a| a.text(k));
        out.push(Owned {
            name: plain(name),
            info: Info {
                id,
                state,
                size,
                cover: cover(root, id),
                pad: of("common/controller_support").to_lowercase(),
                deck: app.map_or(0, |a| a.number("common/steam_deck_compatibility/category") as u8),
                native: of("common/oslist").contains("linux"),
                input: local.number(&format!("userlocalconfigstore/apps/{id}/usesteamcontrollerconfig")) == 2,
            },
            last,
            secs,
        });
    };
    for e in std::fs::read_dir(root.join("appcache/appinfo")).into_iter().flatten().flatten() {
        for a in apps(&std::fs::read(e.path()).unwrap_or_default()) {
            let id = a.number("appid") as u32;
            let game = a.text("common/type").eq_ignore_ascii_case("game") && !matches!(a.text("common/oslist"), "macos" | "macosx");
            if game && (mine.contains(&id) || here.contains_key(&id)) && seen.insert(id) {
                put(id, a.text("common/name"), Some(&a), here.remove(&id));
            }
        }
    }
    for (id, h) in here {
        put(id, &h.0.clone(), None, Some(h));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_files() {
        let n = text("\"AppState\"\n{\n\t\"appid\"\t\t\"42\"\n// x\n\t\"name\" \"Moss \\\"3\\\" {x}\"\n\t\"StateFlags\" \"1026\"\n\t\"BytesToDownload\" \"200\"\n\t\"BytesDownloaded\" \"50\"\n\t\"Sub\" { \"A\" \"b\" }\n}\n");
        assert_eq!((n.number("appstate/appid"), n.text("appstate/name"), n.text("appstate/sub/a")), (42, "Moss \"3\" {x}", "b"));
        assert_eq!(state(&n), State::Loading(50, 200));
        let s = |f: &str| state(&text(&format!("\"AppState\" {{ \"StateFlags\" \"{f}\" }}")));
        assert_eq!([s("4"), s("6"), s("1"), s("")], [State::Ready { update: false }, State::Ready { update: true }, State::Missing, State::Missing]);
        // Broken files end somewhere.
        text("\"a\" { \"b\" { \"c");
        text(&"\"a\" {".repeat(1000));
    }

    fn entry(id: u32, name: &str) -> Vec<u8> {
        let mut b = vec![0, 0, 0, 0, 0, 2, 1, 0, 0, 0];
        b.extend(id.to_le_bytes());
        b.extend([0, 2, 0, 0, 0, 1, 3, 0, 0, 0]);
        b.extend(name.as_bytes());
        b.extend([0, 8, 8, 8]);
        b
    }

    #[test]
    fn binary_files() {
        let mut b = b"*DV\x07junk".to_vec();
        b.extend(entry(42, "Moss"));
        b.extend(entry(43, "Owl"));
        b.extend(b"appinfo\0appid\0common\0Name\0");
        let l = apps(&b);
        assert_eq!(l.iter().map(|a| (a.number("appid"), a.text("common/name"))).collect::<Vec<_>>(), [(42, "Moss"), (43, "Owl")]);
        // Cut off anywhere: no panic.
        (0..b.len()).for_each(|n| _ = apps(&b[..n]));
        let p = b"xx\x02packageid\0\x07\0\0\0\0appids\0\x020\0\x2a\0\0\0\x021\0\x2b\0\0\0\x08\x08";
        assert_eq!(licensed(p), HashSet::from([42, 43]));
        assert_eq!((id(&path(42)), id(Path::new("/x/steam:1")), plain("Moss™  3®")), (Some(42), None, "Moss 3".into()));
    }

    /// This computer's own: `cargo test … real_library -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads Steam's files of this computer"]
    fn real_library() {
        let t = std::time::Instant::now();
        let l = games(&root().unwrap());
        println!("{} games in {:?}, {} with a cover, {} ready", l.len(), t.elapsed(), l.iter().filter(|g| g.info.cover.is_some()).count(), l.iter().filter(|g| matches!(g.info.state, State::Ready { .. })).count());
        println!("no cover: {:?}", l.iter().filter(|g| g.info.cover.is_none()).map(|g| &g.name).collect::<Vec<_>>());
        l.iter().filter(|g| g.info.state != State::Missing).for_each(|g| println!("{g:?}"));
    }
}
