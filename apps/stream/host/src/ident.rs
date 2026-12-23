//! The host's identity and the paired devices (notes/stream/protocol.md 2.2, 2.4).
//!
//! - Server key and certificate: RSA-2048, self-signed, made once and kept in the state
//!   directory (`host.key`, `host.pem`); devices pin the certificate when they pair, a new one
//!   unpairs them all.
//! - `uuid`: the host's unique id in /serverinfo, made once (`host.id`).
//! - Paired devices (`devices.json`): name, certificate (PEM) and a short id derived from it
//!   (the protocol's uniqueid is the same constant for every client; only the certificate tells
//!   devices apart).

use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use openssl::asn1::Asn1Time;
use openssl::bn::{BigNum, MsbOption};
use openssl::hash::MessageDigest;
use openssl::pkey::{PKey, Private};
use openssl::rsa::Rsa;
use openssl::x509::{X509, X509NameBuilder};
use serde::{Deserialize, Serialize};

pub struct Ident {
    pub key: PKey<Private>,
    pub cert: X509,
    pub cert_pem: Vec<u8>,
    pub uuid: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Device {
    /// Short id from the certificate (hex of SHA-256, 16 chars): luneo's key for the device.
    pub id: String,
    pub name: String,
    pub cert: String,
}

/// Writes a file only the user may read (keys, certificates of devices).
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

/// Loads the identity from `dir`, making what is missing.
pub fn load(dir: &Path) -> Result<Ident, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let (kp, cp) = (dir.join("host.key"), dir.join("host.pem"));
    let (key, cert) = match (fs::read(&kp), fs::read(&cp)) {
        (Ok(k), Ok(c)) => (
            PKey::private_key_from_pem(&k).map_err(|e| format!("host.key: {e}"))?,
            X509::from_pem(&c).map_err(|e| format!("host.pem: {e}"))?,
        ),
        _ => {
            let (key, cert) = make_cert().map_err(|e| format!("making the host certificate: {e}"))?;
            write_private(&kp, &key.private_key_to_pem_pkcs8().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            write_private(&cp, &cert.to_pem().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            (key, cert)
        }
    };
    let idp = dir.join("host.id");
    let uuid = match fs::read_to_string(&idp) {
        Ok(s) if s.trim().len() == 36 => s.trim().to_string(),
        _ => {
            let u = new_uuid();
            write_private(&idp, u.as_bytes()).map_err(|e| e.to_string())?;
            u
        }
    };
    let cert_pem = cert.to_pem().map_err(|e| e.to_string())?;
    Ok(Ident { key, cert, cert_pem, uuid })
}

fn make_cert() -> Result<(PKey<Private>, X509), openssl::error::ErrorStack> {
    let key = PKey::from_rsa(Rsa::generate(2048)?)?;
    let mut name = X509NameBuilder::new()?;
    name.append_entry_by_text("CN", "luneo")?;
    let name = name.build();
    let mut b = X509::builder()?;
    b.set_version(2)?;
    let mut serial = BigNum::new()?;
    serial.rand(159, MsbOption::MAYBE_ZERO, false)?;
    let serial = serial.to_asn1_integer()?;
    b.set_serial_number(&serial)?;
    b.set_subject_name(&name)?;
    b.set_issuer_name(&name)?;
    b.set_pubkey(&key)?;
    let (from, to) = (Asn1Time::days_from_now(0)?, Asn1Time::days_from_now(20 * 365)?);
    b.set_not_before(&from)?;
    b.set_not_after(&to)?;
    b.sign(&key, MessageDigest::sha256())?;
    Ok((key, b.build()))
}

/// A random UUID (v4 form) from OpenSSL's generator.
pub fn new_uuid() -> String {
    let mut b = [0u8; 16];
    openssl::rand::rand_bytes(&mut b).expect("random bytes");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// The short id of a device certificate (DER).
pub fn device_id(der: &[u8]) -> String {
    hex(&openssl::sha::sha256(der))[..16].to_lowercase()
}

/// Paired devices, kept in `devices.json`.
pub struct Devices {
    path: PathBuf,
    pub list: Vec<Device>,
}

impl Devices {
    pub fn load(dir: &Path) -> Devices {
        let path = dir.join("devices.json");
        let list = fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Devices { path, list }
    }

    fn save(&self) {
        let data = serde_json::to_vec_pretty(&self.list).unwrap_or_default();
        if let Err(e) = write_private(&self.path, &data) {
            eprintln!("luneo-stream: {}: {e}", self.path.display());
        }
    }

    /// The paired device with this certificate (DER).
    pub fn by_cert(&self, der: &[u8]) -> Option<&Device> {
        let id = device_id(der);
        self.list.iter().find(|d| d.id == id)
    }

    /// Adds (or renames) a paired device.
    pub fn add(&mut self, name: &str, cert: &X509) -> Result<Device, String> {
        let der = cert.to_der().map_err(|e| e.to_string())?;
        let pem = String::from_utf8(cert.to_pem().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let d = Device { id: device_id(&der), name: name.to_string(), cert: pem };
        self.list.retain(|x| x.id != d.id);
        self.list.push(d.clone());
        self.save();
        Ok(d)
    }

    /// Forgets a device: it has to pair again.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|d| d.id != id);
        let gone = self.list.len() != before;
        if gone {
            self.save();
        }
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        assert_eq!(hex(&[0, 0xab, 0x10]), "00AB10");
        assert_eq!(unhex("00ab10"), Some(vec![0, 0xab, 0x10]));
        assert_eq!(unhex("0"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!(new_uuid().len(), 36);
    }

    #[test]
    fn identity_is_kept_and_devices_stored() {
        let dir = std::env::temp_dir().join(format!("luneo-stream-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = load(&dir).unwrap();
        let b = load(&dir).unwrap();
        assert_eq!(a.cert_pem, b.cert_pem);
        assert_eq!(a.uuid, b.uuid);
        let mut d = Devices::load(&dir);
        let dev = d.add("tablet", &a.cert).unwrap();
        assert_eq!(Devices::load(&dir).list, vec![dev.clone()]);
        assert!(d.by_cert(&a.cert.to_der().unwrap()).is_some());
        assert!(d.remove(&dev.id));
        assert!(Devices::load(&dir).list.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
