//! What the bridge keeps in `$XDG_STATE_HOME/luneo/companion/` (0700): paired devices
//! (`devices.json`, only a SHA-256 of each token), the open pairing code (`pairing.json`, only
//! its hash) and the TLS certificate (`cert.pem`, `key.pem`, 0600). The CLI (`pair`, `revoke`)
//! and the serving bridge change these files under one `flock` on `.lock`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use openssl::asn1::Asn1Time;
use openssl::bn::{BigNum, MsbOption};
use openssl::ec::{EcGroup, EcKey};
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::{PKey, Private};
use openssl::x509::{X509, X509NameBuilder};
use serde::{Deserialize, Serialize};

/// Pairing codes are valid this long.
pub const PAIR_SECS: u64 = 300;
/// Wrong codes before the open one is dropped.
pub const PAIR_TRIES: u32 = 5;

pub const READ: &str = "read";
pub const CONTROL: &str = "control";

pub fn dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
    });
    base.join("luneo/companion")
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn ensure_dir() -> Result<PathBuf, String> {
    let d = dir();
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    Ok(d)
}

/// Holds the store's lock while alive.
pub struct Lock(#[allow(dead_code)] File);

pub fn lock() -> Result<Lock, String> {
    let d = ensure_dir()?;
    let f = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(d.join(".lock")).map_err(|e| e.to_string())?;
    // SAFETY: plain syscall on an fd we own; released when the file closes.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(format!("lock: {}", std::io::Error::last_os_error()));
    }
    Ok(Lock(f))
}

/// Writes `data` to `path` atomically with mode 0600.
fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let mut f = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn sha256_hex(data: &[u8]) -> String {
    openssl::sha::sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time comparison of two hex digests.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && openssl::memcmp::eq(a.as_bytes(), b.as_bytes())
}

pub fn random(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    openssl::rand::rand_bytes(&mut b).expect("system random");
    b
}

/// URL-safe base64 without padding.
pub fn base64url(data: &[u8]) -> String {
    openssl::base64::encode_block(data).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

// ---------------------------------------------------------------------------------------------
// Devices

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub token_sha256: String,
    pub scopes: Vec<String>,
    pub paired: u64,
    #[serde(default)]
    pub last_seen: Option<u64>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Devices {
    #[serde(default)]
    pub devices: Vec<Device>,
}

pub fn devices_path() -> PathBuf {
    dir().join("devices.json")
}

pub fn load_devices() -> Devices {
    std::fs::read_to_string(devices_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn save_devices(d: &Devices, _lock: &Lock) -> Result<(), String> {
    ensure_dir()?;
    write_private(&devices_path(), serde_json::to_string_pretty(d).expect("serializes").as_bytes())
}

impl Devices {
    pub fn get(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// The device whose token this is.
    pub fn check(&self, id: &str, token: &str) -> Option<&Device> {
        let h = sha256_hex(token.as_bytes());
        self.get(id).filter(|d| same(&d.token_sha256, &h))
    }

    /// A free id from a device name: `lenovo-tab`, `lenovo-tab-2` …
    pub fn new_id(&self, name: &str) -> String {
        let mut base: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        base.truncate(32);
        if base.is_empty() {
            base = "device".into();
        }
        let mut id = base.clone();
        let mut n = 2;
        while self.get(&id).is_some() {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }
}

// ---------------------------------------------------------------------------------------------
// Pairing

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Pairing {
    pub code_sha256: String,
    pub expires: u64,
    pub tries: u32,
    pub scopes: Vec<String>,
}

fn pairing_path() -> PathBuf {
    dir().join("pairing.json")
}

/// Opens a new pairing code (replacing an open one). Returns the code: 8 digits.
pub fn open_pairing(scopes: Vec<String>, lock: &Lock) -> Result<(String, u64), String> {
    let r = random(8);
    let code: String = r.iter().map(|b| char::from(b'0' + b % 10)).collect();
    let expires = now() + PAIR_SECS;
    let p = Pairing { code_sha256: sha256_hex(code.as_bytes()), expires, tries: 0, scopes };
    let _ = lock;
    write_private(&pairing_path(), serde_json::to_string(&p).expect("serializes").as_bytes())?;
    Ok((code, expires))
}

pub fn close_pairing(_lock: &Lock) {
    let _ = std::fs::remove_file(pairing_path());
}

pub enum PairErr {
    /// No open code, expired, or locked after too many tries.
    Expired,
    Wrong,
    Io(String),
}

/// Pairs a device with `code`: a new device with a fresh token (returned once).
pub fn pair(code: &str, name: &str) -> Result<(Device, String), PairErr> {
    let lock = lock().map_err(PairErr::Io)?;
    let Some(mut p) = std::fs::read_to_string(pairing_path()).ok().and_then(|t| serde_json::from_str::<Pairing>(&t).ok()) else {
        return Err(PairErr::Expired);
    };
    if now() > p.expires || p.tries >= PAIR_TRIES {
        close_pairing(&lock);
        return Err(PairErr::Expired);
    }
    if !same(&p.code_sha256, &sha256_hex(code.trim().as_bytes())) {
        p.tries += 1;
        if p.tries >= PAIR_TRIES {
            close_pairing(&lock);
            return Err(PairErr::Expired);
        }
        write_private(&pairing_path(), serde_json::to_string(&p).expect("serializes").as_bytes()).map_err(PairErr::Io)?;
        return Err(PairErr::Wrong);
    }
    close_pairing(&lock);
    let mut all = load_devices();
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    let name = if name.is_empty() { "device".to_string() } else { name };
    let token = base64url(&random(32));
    let d = Device {
        id: all.new_id(&name),
        name,
        token_sha256: sha256_hex(token.as_bytes()),
        scopes: p.scopes,
        paired: now(),
        last_seen: None,
    };
    all.devices.push(d.clone());
    save_devices(&all, &lock).map_err(PairErr::Io)?;
    Ok((d, token))
}

/// Removes a device; false when there was none with that id.
pub fn revoke(id: &str) -> Result<bool, String> {
    let lock = lock()?;
    let mut all = load_devices();
    let n = all.devices.len();
    all.devices.retain(|d| d.id != id);
    if all.devices.len() == n {
        return Ok(false);
    }
    save_devices(&all, &lock)?;
    Ok(true)
}

/// Notes when a device was last connected (no change to anything else).
pub fn seen(id: &str) {
    let Ok(lock) = lock() else { return };
    let mut all = load_devices();
    let Some(d) = all.devices.iter_mut().find(|d| d.id == id) else { return };
    d.last_seen = Some(now());
    let _ = save_devices(&all, &lock);
}

// ---------------------------------------------------------------------------------------------
// Certificate

pub struct Cert {
    pub cert: X509,
    pub key: PKey<Private>,
    /// SHA-256 of the DER certificate, hex (what the app pins).
    pub fingerprint: String,
}

/// Loads the bridge's certificate, creating a self-signed one on first use.
pub fn cert() -> Result<Cert, String> {
    let d = ensure_dir()?;
    let (cp, kp) = (d.join("cert.pem"), d.join("key.pem"));
    let _lock = lock()?;
    if !cp.is_file() || !kp.is_file() {
        let (cert, key) = make_cert().map_err(|e| format!("certificate: {e}"))?;
        write_private(&kp, &key.private_key_to_pem_pkcs8().map_err(|e| e.to_string())?)?;
        write_private(&cp, &cert.to_pem().map_err(|e| e.to_string())?)?;
    }
    let cert = X509::from_pem(&std::fs::read(&cp).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", cp.display()))?;
    let key = PKey::private_key_from_pem(&std::fs::read(&kp).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", kp.display()))?;
    let fingerprint = sha256_hex(&cert.to_der().map_err(|e| e.to_string())?);
    Ok(Cert { cert, key, fingerprint })
}

fn make_cert() -> Result<(X509, PKey<Private>), openssl::error::ErrorStack> {
    let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1)?;
    let key = PKey::from_ec_key(EcKey::generate(&group)?)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_nid(Nid::COMMONNAME, "luneo-bridge")?;
    let name = name.build();
    let mut b = X509::builder()?;
    b.set_version(2)?;
    let mut serial = BigNum::new()?;
    serial.rand(127, MsbOption::MAYBE_ZERO, false)?;
    let serial = serial.to_asn1_integer()?;
    b.set_serial_number(&serial)?;
    b.set_subject_name(&name)?;
    b.set_issuer_name(&name)?;
    b.set_pubkey(&key)?;
    let (from, until) = (Asn1Time::days_from_now(0)?, Asn1Time::days_from_now(3650)?);
    b.set_not_before(&from)?;
    b.set_not_after(&until)?;
    b.sign(&key, MessageDigest::sha256())?;
    Ok((b.build(), key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_from_names() {
        let mut d = Devices::default();
        assert_eq!(d.new_id("Lenovo Tab P12!"), "lenovo-tab-p12");
        d.devices.push(Device { id: "lenovo-tab".into(), name: "x".into(), token_sha256: String::new(), scopes: vec![], paired: 0, last_seen: None });
        assert_eq!(d.new_id("Lenovo Tab"), "lenovo-tab-2");
        assert_eq!(d.new_id("ÄÖÜ"), "device");
    }

    #[test]
    fn tokens_check_by_hash() {
        let mut d = Devices::default();
        d.devices.push(Device { id: "t".into(), name: "t".into(), token_sha256: sha256_hex(b"secret"), scopes: vec![], paired: 0, last_seen: None });
        assert!(d.check("t", "secret").is_some());
        assert!(d.check("t", "Secret").is_none());
        assert!(d.check("u", "secret").is_none());
    }

    #[test]
    fn base64url_has_no_padding() {
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url(&random(32)).len(), 43);
    }
}
