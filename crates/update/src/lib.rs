//! Update packages: a kernel and optionally a config.txt, signed with Ed25519.
//!
//! Little endian: "LBUP", format 0, action, start mode + 1 (0: keep the one on the card), zero byte, build (u64, seconds since 1970), length of the kernel and
//! of the config (u32 each), eight zero bytes, kernel, config, signature over all bytes before it. Over TCP the length
//! of the package (u32) comes first; the receiver answers with one line of text, "OK ..." or "ERROR ...".
//! Length 0 asks for the state instead: "OK STATE build N", with the state ram, card, trial or confirmed (a trial that
//! has just become permanent). LOG_REQUEST as the length asks for the log.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod config;

pub use ed25519_dalek::{SigningKey, VerifyingKey};
use ed25519_dalek::{Signature, Signer};

const MAGIC: &[u8; 4] = b"LBUP";
const FORMAT: u8 = 0;
/// A multiple of 16: the kernel can be copied from its place with the MMU off.
pub const HEADER: usize = 32;
const SIGNATURE: usize = 64;
pub const MAX_KERNEL: usize = 8 << 20;
/// One sector, so that it can be replaced in a single write.
pub const MAX_CONFIG: usize = 512;
pub const MAX_PACKAGE: usize = HEADER + MAX_KERNEL + MAX_CONFIG + SIGNATURE;

pub const LOG_REQUEST: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Action {
    /// Start the kernel; the next boot has the old one again.
    Run = 0,
    /// Write to the card and restart from there; permanent once the new kernel has a network address.
    Install = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a package, or cut off.
    Layout,
    Format(u8),
    Signature,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Update<'a> {
    pub action: Action,
    pub build: u64,
    /// Number of the preset mode that the receiver shows after power on from now on; `None` leaves it.
    pub start: Option<u8>,
    pub kernel: &'a [u8],
    pub config: &'a [u8],
}

impl<'a> Update<'a> {
    /// Checks the signature first: nothing else in the package is trusted before.
    pub fn open(package: &'a [u8], key: &VerifyingKey) -> Result<Self, Error> {
        if package.len() < HEADER + SIGNATURE || package.len() > MAX_PACKAGE || package[..4] != *MAGIC {
            return Err(Error::Layout);
        }
        let (signed, signature) = package.split_last_chunk::<SIGNATURE>().ok_or(Error::Layout)?;
        key.verify_strict(signed, &Signature::from_bytes(signature)).map_err(|_| Error::Signature)?;
        if signed[4] != FORMAT {
            return Err(Error::Format(signed[4]));
        }
        let action = match signed[5] {
            0 => Action::Run,
            1 => Action::Install,
            _ => return Err(Error::Layout),
        };
        let (header, content) = signed.split_first_chunk::<HEADER>().ok_or(Error::Layout)?;
        let number = |at| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let (kernel_len, config_len) = (number(16) as usize, number(20) as usize);
        if kernel_len == 0
            || kernel_len > MAX_KERNEL
            || config_len > MAX_CONFIG
            || content.len() != kernel_len + config_len
        {
            return Err(Error::Layout);
        }
        let (kernel, config) = content.split_at(kernel_len);
        Ok(Self { action, build: number(8) as u64 | (number(12) as u64) << 32, start: header[6].checked_sub(1), kernel, config })
    }

    /// Length of the package that `write` makes.
    pub fn package_len(&self) -> usize {
        HEADER + self.kernel.len() + self.config.len() + SIGNATURE
    }

    /// Writes the signed package into `out`, which must have `package_len` bytes.
    pub fn write(&self, key: &SigningKey, out: &mut [u8]) {
        out[..HEADER].fill(0);
        out[..4].copy_from_slice(MAGIC);
        out[4] = FORMAT;
        out[5] = self.action as u8;
        out[6] = self.start.map_or(0, |s| s + 1);
        out[8..16].copy_from_slice(&self.build.to_le_bytes());
        out[16..20].copy_from_slice(&(self.kernel.len() as u32).to_le_bytes());
        out[20..24].copy_from_slice(&(self.config.len() as u32).to_le_bytes());
        let (kernel_end, end) = (HEADER + self.kernel.len(), self.package_len() - SIGNATURE);
        out[HEADER..kernel_end].copy_from_slice(self.kernel);
        out[kernel_end..end].copy_from_slice(self.config);
        let signature = key.sign(&out[..end]);
        out[end..].copy_from_slice(&signature.to_bytes());
    }
}
