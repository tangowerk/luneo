//! Encryption at rest (B-116, docs/b116-whatsapp.md § Encryption at rest): both stores (`session.db`,
//! whatsapp-rust's keys; `chats.db`, chats and messages) are SQLCipher databases when the user has an
//! unlocked Secret Service. The key is 32 random bytes, made once and kept there (attributes
//! `service=luneo whatsapp=store-key`), used as a raw key (no KDF: every pooled connection opens fast).
//! Without an unlocked keyring the stores stay plain and luneod shows a warning; a plain store is
//! converted in place on the first start that has a key (`sqlcipher_export` into a temporary file,
//! verified, then renamed over the plain one, so a crash at any point leaves one usable store).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::{Connection, Proxy};
use rusqlite::{Connection as Db, OpenFlags};

/// The stores, in the order they are prepared.
pub const DBS: [&str; 2] = ["session.db", "chats.db"];

/// What the Secret Service gave.
#[derive(Debug, Clone, PartialEq)]
pub enum Keyring {
    /// The store key (64 hex digits).
    Ready(String),
    /// There is a keyring, but it is locked (or the key item is).
    Locked,
    /// No Secret Service, or it has no default keyring.
    Absent,
    /// The keyring is unlocked but has no key, and none was made: an encrypted store needs the lost one.
    Missing,
    Error(String),
}

impl Keyring {
    pub fn word(&self) -> &'static str {
        match self {
            Keyring::Ready(_) => "ready",
            Keyring::Locked => "locked",
            Keyring::Absent => "absent",
            Keyring::Missing => "missing",
            Keyring::Error(_) => "error",
        }
    }

    pub fn key(&self) -> Option<&str> {
        match self {
            Keyring::Ready(k) => Some(k),
            _ => None,
        }
    }
}

const DEST: &str = "org.freedesktop.secrets";
const SERVICE: &str = "org.freedesktop.Secret.Service";
const TIMEOUT: Duration = Duration::from_secs(5);

type Secret = (dbus::Path<'static>, Vec<u8>, Vec<u8>, String);

fn attrs() -> HashMap<&'static str, &'static str> {
    HashMap::from([("service", "luneo"), ("whatsapp", "store-key")])
}

/// The session bus and a plain Secret Service session; None when no Secret Service answers.
fn open() -> Result<Option<(Connection, dbus::Path<'static>)>, String> {
    let c = Connection::new_session().map_err(|e| format!("session bus: {e}"))?;
    let p = c.with_proxy(DEST, "/org/freedesktop/secrets", TIMEOUT);
    let r: Result<(Variant<Box<dyn RefArg>>, dbus::Path<'static>), dbus::Error> =
        p.method_call(SERVICE, "OpenSession", ("plain", Variant(Box::new(String::new()) as Box<dyn RefArg>)));
    match r {
        Ok((_, session)) => Ok(Some((c, session))),
        Err(e) if matches!(e.name(), Some("org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner")) => Ok(None),
        Err(e) => Err(format!("Secret Service: {e}")),
    }
}

fn service(c: &Connection) -> Proxy<'_, &Connection> {
    c.with_proxy(DEST, "/org/freedesktop/secrets", TIMEOUT)
}

fn search(c: &Connection) -> Result<(Vec<dbus::Path<'static>>, Vec<dbus::Path<'static>>), String> {
    service(c).method_call(SERVICE, "SearchItems", (attrs(),)).map_err(|e| format!("Secret Service: {e}"))
}

/// 32 random bytes as hex.
fn fresh_key() -> Result<String, String> {
    let mut b = [0u8; 32];
    // SAFETY: getrandom fills the local buffer.
    let n = unsafe { libc::getrandom(b.as_mut_ptr() as *mut _, b.len(), 0) };
    if n != b.len() as isize {
        return Err("no random bytes".into());
    }
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn valid(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The store key from the Secret Service. With `create` a new one is made and stored there when the keyring is
/// unlocked and has none; never pass it while an encrypted store exists (its key would be replaced).
pub fn keyring(create: bool) -> Keyring {
    match keyring_inner(create) {
        Ok(k) => k,
        Err(e) => Keyring::Error(e),
    }
}

fn keyring_inner(create: bool) -> Result<Keyring, String> {
    let Some((c, session)) = open()? else { return Ok(Keyring::Absent) };
    let (unlocked, locked) = search(&c)?;
    if !unlocked.is_empty() {
        let (secrets,): (HashMap<dbus::Path<'static>, Secret>,) =
            service(&c).method_call(SERVICE, "GetSecrets", (unlocked, session)).map_err(|e| format!("Secret Service: {e}"))?;
        let key = secrets.into_values().next().map(|s| String::from_utf8_lossy(&s.2).trim().to_string()).unwrap_or_default();
        // Never put the value into an error message.
        return if valid(&key) { Ok(Keyring::Ready(key)) } else { Err("the stored WhatsApp key is malformed".into()) };
    }
    if !locked.is_empty() {
        return Ok(Keyring::Locked);
    }
    let (coll,): (dbus::Path<'static>,) = service(&c).method_call(SERVICE, "ReadAlias", ("default",)).map_err(|e| format!("Secret Service: {e}"))?;
    if coll.is_empty() || &*coll == "/" {
        return Ok(Keyring::Absent);
    }
    let cp = c.with_proxy(DEST, coll.clone(), TIMEOUT);
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let is_locked: bool = cp.get("org.freedesktop.Secret.Collection", "Locked").map_err(|e| format!("Secret Service: {e}"))?;
    if is_locked {
        return Ok(Keyring::Locked);
    }
    if !create {
        return Ok(Keyring::Missing);
    }
    let key = fresh_key()?;
    let attributes: HashMap<String, String> = attrs().into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut props = PropMap::new();
    props.insert("org.freedesktop.Secret.Item.Label".into(), Variant(Box::new("luneo: WhatsApp store".to_string())));
    props.insert("org.freedesktop.Secret.Item.Attributes".into(), Variant(Box::new(attributes)));
    let secret: Secret = (session, Vec::new(), key.as_bytes().to_vec(), "text/plain".into());
    let (_item, prompt): (dbus::Path<'static>, dbus::Path<'static>) = cp
        .method_call("org.freedesktop.Secret.Collection", "CreateItem", (props, secret, false))
        .map_err(|e| format!("Secret Service: {e}"))?;
    if &*prompt != "/" {
        return Ok(Keyring::Locked);
    }
    Ok(Keyring::Ready(key))
}

/// Deletes the store key (unlink). The number of items deleted.
pub fn delete_key() -> Result<usize, String> {
    let Some((c, _)) = open()? else { return Ok(0) };
    let (unlocked, locked) = search(&c)?;
    let mut n = 0;
    for item in unlocked.into_iter().chain(locked) {
        let (prompt,): (dbus::Path<'static>,) = c
            .with_proxy(DEST, item, TIMEOUT)
            .method_call("org.freedesktop.Secret.Item", "Delete", ())
            .map_err(|e| format!("Secret Service: {e}"))?;
        if &*prompt != "/" {
            return Err("the keyring is locked: the key stays until it is unlocked".into());
        }
        n += 1;
    }
    Ok(n)
}

/// The first statement on every connection of a keyed store.
pub fn key_sql(key: &str) -> String {
    format!("PRAGMA key = \"x'{key}'\";")
}

/// Opens `path` (existing) with `key` (None: plain) and reads its schema: true when that works.
fn opens(path: &Path, key: Option<&str>) -> bool {
    let Ok(db) = Db::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX) else { return false };
    if let Some(k) = key
        && db.execute_batch(&key_sql(k)).is_err()
    {
        return false;
    }
    db.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0)).is_ok()
}

fn tmp_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".enc-tmp");
    PathBuf::from(s)
}

fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Row counts per table: the check that the copy holds what the original held.
fn counts(db: &Db) -> rusqlite::Result<Vec<(String, i64)>> {
    let mut st = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let names: Vec<String> = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
    names.into_iter().map(|n| Ok((n.clone(), db.query_row(&format!("SELECT count(*) FROM \"{}\"", n.replace('"', "\"\"")), [], |r| r.get(0))?))).collect()
}

/// Converts the plain store `path` into a SQLCipher store keyed with `key`, in place.
pub fn convert(path: &Path, key: &str) -> Result<(), String> {
    let tmp = tmp_of(path);
    let _ = std::fs::remove_file(&tmp);
    let tmp_s = tmp.to_str().ok_or("path")?;
    let before = {
        // CREATE: ATTACH opens the new file with the main connection's flags.
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Db::open_with_flags(path, flags).map_err(|e| e.to_string())?;
        // Everything into the main file first, so the copy misses nothing and no -wal stays behind.
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).map_err(|e| format!("checkpoint: {e}"))?;
        let uv: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        let before = counts(&db).map_err(|e| e.to_string())?;
        db.execute_batch(&format!(
            "ATTACH DATABASE {} AS enc KEY \"x'{key}'\"; SELECT sqlcipher_export('enc'); PRAGMA enc.user_version = {uv}; DETACH DATABASE enc;",
            sql_str(tmp_s)
        ))
        .map_err(|e| format!("export: {e}"))?;
        before
    };
    // Test hook: a pause with the copy half done, to kill luneo-wa right there (guest crash test).
    if let Some(ms) = std::env::var("LUNEO_WA_TEST_CONVERT_PAUSE_MS").ok().and_then(|v| v.parse().ok()) {
        eprintln!("luneo-wa: test pause before verifying {}", path.file_name().and_then(|n| n.to_str()).unwrap_or(""));
        std::thread::sleep(Duration::from_millis(ms));
    }
    // Verified: the copy opens with the key and holds the same rows.
    let verify = || -> Result<(), String> {
        let db = Db::open_with_flags(&tmp, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| e.to_string())?;
        db.execute_batch(&key_sql(key)).map_err(|e| e.to_string())?;
        let after = counts(&db).map_err(|e| format!("verify: {e}"))?;
        if after != before {
            return Err("verify: the copy differs".into());
        }
        Ok(())
    };
    if let Err(e) = verify() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if opens(&tmp, None) {
        let _ = std::fs::remove_file(&tmp);
        return Err("verify: the copy is not encrypted".into());
    }
    std::fs::File::open(&tmp).and_then(|f| f.sync_all()).map_err(|e| e.to_string())?;
    // The plain store's WAL is empty after the checkpoint; it must not sit next to the encrypted file.
    for s in ["-wal", "-shm", "-journal"] {
        let p = side(path, s);
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > 0) && s == "-wal" {
            let _ = std::fs::remove_file(&tmp);
            return Err("the store's WAL is not empty".into());
        }
        let _ = std::fs::remove_file(p);
    }
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    if let Some(d) = path.parent() {
        let _ = std::fs::File::open(d).and_then(|f| f.sync_all());
    }
    Ok(())
}

/// How the stores are opened this run.
/// The probes fail on purpose (plain or keyed?): SQLCipher would log each as an error.
fn quiet() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Ok(db) = Db::open_in_memory() {
            let _ = db.execute_batch("PRAGMA cipher_log_level = NONE;");
        }
    });
}

/// Some store exists that doesn't open plain: it is encrypted and only its own key opens it.
pub fn has_encrypted(dir: &Path) -> bool {
    quiet();
    DBS.iter().map(|n| dir.join(n)).any(|p| p.exists() && !opens(&p, None))
}

/// `key` opens every store that exists (plain ones count as fine: they are converted with it).
pub fn key_opens(dir: &Path, key: &str) -> bool {
    quiet();
    DBS.iter().map(|n| dir.join(n)).all(|p| !p.exists() || opens(&p, Some(key)) || opens(&p, None))
}

#[derive(Debug, Default, Clone)]
pub struct Prep {
    /// The key per store (by name in `DBS`), None: plain.
    pub keys: HashMap<&'static str, Option<String>>,
    /// Stores converted from plain just now.
    pub converted: Vec<&'static str>,
    /// An encrypted store without its key (keyring locked or gone): it can't be opened now.
    pub locked: bool,
    /// Locked, and the keyring is unlocked but has no key that opens it (reset or replaced): only unlink helps.
    pub key_lost: bool,
    pub error: Option<String>,
}

impl Prep {
    pub fn key(&self, name: &str) -> Option<&str> {
        self.keys.get(name).and_then(|k| k.as_deref())
    }

    /// Every store is (or will be created) encrypted.
    pub fn encrypted(&self) -> bool {
        !self.keys.is_empty() && self.keys.values().all(Option::is_some)
    }
}

/// Decides per store how it opens; converts plain stores when there is a key. Leftovers of a conversion
/// that didn't finish are removed first (the plain original is still in place then).
pub fn prepare(dir: &Path, key: Option<&str>) -> Prep {
    quiet();
    let mut p = Prep::default();
    for name in DBS {
        let path = dir.join(name);
        let tmp = tmp_of(&path);
        for s in ["", "-journal", "-wal", "-shm"] {
            let _ = std::fs::remove_file(side(&tmp, s));
        }
        let k = if !path.exists() {
            key.map(str::to_string)
        } else if let Some(k) = key {
            if opens(&path, Some(k)) {
                Some(k.to_string())
            } else if opens(&path, None) {
                match convert(&path, k) {
                    Ok(()) => {
                        eprintln!("luneo-wa: {name} encrypted");
                        p.converted.push(name);
                        Some(k.to_string())
                    }
                    Err(e) => {
                        eprintln!("luneo-wa: {name}: encrypting failed: {e}");
                        p.error = Some(format!("encrypting the store failed: {e}"));
                        None
                    }
                }
            } else {
                p.locked = true;
                p.error = Some("the store doesn't open with the keyring's key".into());
                None
            }
        } else if opens(&path, None) {
            None
        } else {
            p.locked = true;
            None
        };
        p.keys.insert(name, k);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("luneo-wa-crypt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn plain_db(p: &Path) {
        let db = Db::open(p).unwrap();
        db.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (a TEXT); PRAGMA user_version = 7;").unwrap();
        for i in 0..50 {
            db.execute("INSERT INTO t VALUES (?1)", [format!("row {i}")]).unwrap();
        }
    }

    #[test]
    fn converts_plain_store_in_place() {
        let d = dir("conv");
        let p = d.join("chats.db");
        plain_db(&p);
        assert!(opens(&p, None));
        let prep = prepare(&d, Some(KEY));
        assert_eq!(prep.converted, vec!["chats.db"]);
        assert!(prep.encrypted(), "{prep:?}");
        assert!(!opens(&p, None), "plain open must fail now");
        assert!(opens(&p, Some(KEY)));
        let db = Db::open(&p).unwrap();
        db.execute_batch(&key_sql(KEY)).unwrap();
        let n: i64 = db.query_row("SELECT count(*) FROM t", [], |r| r.get(0)).unwrap();
        let uv: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!((n, uv), (50, 7));
        assert!(!tmp_of(&p).exists());
        // Second start: opens encrypted, nothing to convert.
        let again = prepare(&d, Some(KEY));
        assert!(again.converted.is_empty() && again.encrypted());
        // Without the key: locked, never opened as plain.
        let none = prepare(&d, None);
        assert!(none.locked);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leftover_of_an_interrupted_conversion_is_dropped() {
        let d = dir("crash");
        let p = d.join("chats.db");
        plain_db(&p);
        // A half-written copy, as after kill -9 during sqlcipher_export.
        std::fs::write(tmp_of(&p), b"garbage, half a database").unwrap();
        let plain = prepare(&d, None);
        assert!(!plain.locked && !tmp_of(&p).exists() && opens(&p, None));
        let prep = prepare(&d, Some(KEY));
        assert_eq!(prep.converted, vec!["chats.db"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn wrong_key_is_locked_not_plain() {
        let d = dir("wrong");
        let p = d.join("chats.db");
        plain_db(&p);
        prepare(&d, Some(KEY));
        let other = "ff".repeat(32);
        let prep = prepare(&d, Some(&other));
        assert!(prep.locked && prep.key("chats.db").is_none() && prep.error.is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A keyring reset (new or no key) must not look like "the key is back": luneo-wa would restart forever.
    #[test]
    fn only_the_stores_own_key_counts() {
        let d = dir("reset");
        assert!(!has_encrypted(&d) && key_opens(&d, KEY), "no store: a new key is fine");
        let p = d.join("chats.db");
        plain_db(&p);
        assert!(!has_encrypted(&d) && key_opens(&d, KEY), "plain: converted with any key");
        prepare(&d, Some(KEY));
        assert!(has_encrypted(&d), "encrypted: no new key may be made");
        assert!(key_opens(&d, KEY));
        assert!(!key_opens(&d, &"ff".repeat(32)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
