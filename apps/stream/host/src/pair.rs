//! Pairing (notes/stream/protocol.md 2.4): the five /pair phases with the PIN the device shows
//! and the person types into luneo's panel.
//!
//! Phase 1 (getservercert) waits for the PIN without a timeout (the device waits too); the
//! person may also refuse. A wrong PIN shows on the device at phase 3; luneo only learns about
//! it at phase 4 (hash mismatch) or from /unpair. Only one pairing runs at a time.

use openssl::hash::MessageDigest;
use openssl::pkey::PKey;
use openssl::sign::{Signer, Verifier};
use openssl::symm::{Cipher, Crypter, Mode};
use openssl::x509::X509;

use crate::ident::{Ident, hex, unhex};

/// A pairing in progress.
pub struct Session {
    pub device: String,
    client_cert: X509,
    key: [u8; 16],
    server_secret: [u8; 16],
    server_challenge: [u8; 16],
    client_hash: Option<Vec<u8>>,
    phase: u8,
}

/// AES-128-ECB without padding.
fn ecb(key: &[u8; 16], data: &[u8], mode: Mode) -> Result<Vec<u8>, String> {
    if data.len() % 16 != 0 {
        return Err("length is not a multiple of 16".into());
    }
    let mut c = Crypter::new(Cipher::aes_128_ecb(), mode, key, None).map_err(|e| e.to_string())?;
    c.pad(false);
    let mut out = vec![0; data.len() + 16];
    let n = c.update(data, &mut out).map_err(|e| e.to_string())?;
    let m = c.finalize(&mut out[n..]).map_err(|e| e.to_string())?;
    out.truncate(n + m);
    Ok(out)
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = openssl::sha::Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finish()
}

fn rand16() -> [u8; 16] {
    let mut b = [0u8; 16];
    openssl::rand::rand_bytes(&mut b).expect("random bytes");
    b
}

/// The PIN key: SHA-256(salt || PIN)[..16].
pub fn pin_key(salt: &[u8], pin: &str) -> [u8; 16] {
    let h = sha256(&[salt, pin.as_bytes()]);
    let mut k = [0u8; 16];
    k.copy_from_slice(&h[..16]);
    k
}

impl Session {
    /// Phase 1 once the PIN is known: answers the server certificate (hex of its PEM).
    pub fn start(device: &str, salt_hex: &str, client_cert_hex: &str, pin: &str, id: &Ident) -> Result<(Session, String), String> {
        let salt = unhex(salt_hex).filter(|s| s.len() == 16).ok_or("bad salt")?;
        let pem = unhex(client_cert_hex).ok_or("bad clientcert")?;
        let client_cert = X509::from_pem(&pem).map_err(|e| format!("clientcert: {e}"))?;
        let s = Session {
            device: device.to_string(),
            client_cert,
            key: pin_key(&salt, pin),
            server_secret: rand16(),
            server_challenge: rand16(),
            client_hash: None,
            phase: 1,
        };
        Ok((s, hex(&id.cert_pem)))
    }

    /// Phase 2: the device's challenge; answers `challengeresponse`.
    pub fn challenge(&mut self, enc_hex: &str, id: &Ident) -> Result<String, String> {
        self.next(1)?;
        let cc = ecb(&self.key, &unhex(enc_hex).ok_or("bad clientchallenge")?, Mode::Decrypt)?;
        let h = sha256(&[&cc, id.cert.signature().as_slice(), &self.server_secret]);
        let mut plain = h.to_vec();
        plain.extend_from_slice(&self.server_challenge);
        Ok(hex(&ecb(&self.key, &plain, Mode::Encrypt)?))
    }

    /// Phase 3: the device's hash; answers `pairingsecret`.
    pub fn server_challenge_resp(&mut self, enc_hex: &str, id: &Ident) -> Result<String, String> {
        self.next(2)?;
        let ch = ecb(&self.key, &unhex(enc_hex).ok_or("bad serverchallengeresp")?, Mode::Decrypt)?;
        self.client_hash = Some(ch[..32.min(ch.len())].to_vec());
        let mut s = Signer::new(MessageDigest::sha256(), &id.key).map_err(|e| e.to_string())?;
        s.update(&self.server_secret).map_err(|e| e.to_string())?;
        let sig = s.sign_to_vec().map_err(|e| e.to_string())?;
        let mut out = self.server_secret.to_vec();
        out.extend_from_slice(&sig);
        Ok(hex(&out))
    }

    /// Phase 4: the device's secret; Ok(certificate) when it proves the same PIN.
    pub fn client_secret(&mut self, hex_in: &str) -> Result<X509, String> {
        self.next(3)?;
        let b = unhex(hex_in).ok_or("bad clientpairingsecret")?;
        if b.len() <= 16 {
            return Err("clientpairingsecret too short".into());
        }
        let (secret, sig) = b.split_at(16);
        let want = sha256(&[&self.server_challenge, self.client_cert.signature().as_slice(), secret]);
        if self.client_hash.as_deref() != Some(&want[..]) {
            return Err("the PIN didn't match".into());
        }
        let pk: PKey<_> = self.client_cert.public_key().map_err(|e| e.to_string())?;
        let mut v = Verifier::new(MessageDigest::sha256(), &pk).map_err(|e| e.to_string())?;
        v.update(secret).map_err(|e| e.to_string())?;
        if !v.verify(sig).map_err(|e| e.to_string())? {
            return Err("the device's signature is wrong".into());
        }
        Ok(self.client_cert.clone())
    }

    fn next(&mut self, after: u8) -> Result<(), String> {
        if self.phase != after {
            return Err(format!("pairing phase {} after {}", after + 1, self.phase));
        }
        self.phase += 1;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A whole pairing as the client (moonlight-common-c's Pairing.c) does it.
    #[test]
    fn client_and_host_agree() {
        let dir = std::env::temp_dir().join(format!("luneo-stream-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = crate::ident::load(&dir.join("h")).unwrap();
        let client = crate::ident::load(&dir.join("c")).unwrap();
        let salt = rand16();
        let pin = "4711";
        let (mut s, cert_hex) = Session::start("tablet", &hex(&salt), &hex(&client.cert_pem), pin, &host).unwrap();
        let server_cert = X509::from_pem(&unhex(&cert_hex).unwrap()).unwrap();
        let k = pin_key(&salt, pin);
        // Phase 2.
        let client_challenge = rand16();
        let resp = unhex(&s.challenge(&hex(&ecb(&k, &client_challenge, Mode::Encrypt).unwrap()), &host).unwrap()).unwrap();
        let dec = ecb(&k, &resp, Mode::Decrypt).unwrap();
        let (server_hash, server_challenge) = dec.split_at(32);
        // Phase 3.
        let client_secret = rand16();
        let client_hash = sha256(&[server_challenge, client.cert.signature().as_slice(), &client_secret]);
        let ps = unhex(&s.server_challenge_resp(&hex(&ecb(&k, &client_hash, Mode::Encrypt).unwrap()), &host).unwrap()).unwrap();
        let (server_secret, server_sig) = ps.split_at(16);
        let spk = server_cert.public_key().unwrap();
        let mut v = Verifier::new(MessageDigest::sha256(), &spk).unwrap();
        v.update(server_secret).unwrap();
        assert!(v.verify(server_sig).unwrap(), "server signature");
        assert_eq!(sha256(&[&client_challenge, server_cert.signature().as_slice(), server_secret]), server_hash, "PIN check");
        // Phase 4.
        let mut sg = Signer::new(MessageDigest::sha256(), &client.key).unwrap();
        sg.update(&client_secret).unwrap();
        let mut cps = client_secret.to_vec();
        cps.extend(sg.sign_to_vec().unwrap());
        let cert = s.client_secret(&hex(&cps)).unwrap();
        assert_eq!(cert.to_der().unwrap(), client.cert.to_der().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_pin_fails_at_phase_four() {
        let dir = std::env::temp_dir().join(format!("luneo-stream-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let host = crate::ident::load(&dir.join("h")).unwrap();
        let client = crate::ident::load(&dir.join("c")).unwrap();
        let salt = rand16();
        let (mut s, _) = Session::start("tv", &hex(&salt), &hex(&client.cert_pem), "1111", &host).unwrap();
        let k = pin_key(&salt, "2222");
        let r = s.challenge(&hex(&ecb(&k, &rand16(), Mode::Encrypt).unwrap()), &host).unwrap();
        let dec = ecb(&k, &unhex(&r).unwrap(), Mode::Decrypt).unwrap();
        let cs = rand16();
        let ch = sha256(&[&dec[32..], client.cert.signature().as_slice(), &cs]);
        s.server_challenge_resp(&hex(&ecb(&k, &ch, Mode::Encrypt).unwrap()), &host).unwrap();
        let mut sg = Signer::new(MessageDigest::sha256(), &client.key).unwrap();
        sg.update(&cs).unwrap();
        let mut cps = cs.to_vec();
        cps.extend(sg.sign_to_vec().unwrap());
        assert!(s.client_secret(&hex(&cps)).is_err());
        assert!(s.challenge("00", &host).is_err(), "phases in order only");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
