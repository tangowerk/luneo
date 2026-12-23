//! Kernels on the SD card. An update goes next to the running kernel and is started once, by way of tryboot.txt, which
//! the firmware reads instead of config.txt after a restart with a flag. Only a kernel that works then puts itself
//! into config.txt, in one write of a single sector. Until then every other start brings the old one back.

use crate::sd::{self, Card};
use luneo_beam_proto as proto;
use embedded_sdmmc::{Mode, TimeSource, Timestamp, VolumeIdx, VolumeManager};
use luneo_beam_update::{MAX_CONFIG, Update, config};

const CONFIG: &str = "CONFIG.TXT";
const TRIAL: &str = "TRYBOOT.TXT";

#[derive(Debug)]
#[allow(dead_code)] // read by Debug
pub enum Error {
    Card(sd::Error),
    Files(embedded_sdmmc::Error<sd::Error>),
    /// A config without a usable line for the kernel, or too long.
    Config,
    /// The card gives back something else than was written.
    Verify,
}

impl From<embedded_sdmmc::Error<sd::Error>> for Error {
    fn from(e: embedded_sdmmc::Error<sd::Error>) -> Self {
        Self::Files(e)
    }
}

/// There is no clock.
struct NoTime;
impl TimeSource for NoTime {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp { year_since_1970: 56, zero_indexed_month: 0, zero_indexed_day: 0, hours: 0, minutes: 0, seconds: 0 }
    }
}

type Directory<'a> = embedded_sdmmc::Directory<'a, Card, NoTime, 4, 4, 1>;

fn with_card<T>(f: impl FnOnce(&Directory) -> Result<T, Error>) -> Result<T, Error> {
    let manager = VolumeManager::new(Card::new().map_err(Error::Card)?, NoTime);
    let volume = manager.open_volume(VolumeIdx(0))?;
    let root = volume.open_root_dir()?;
    f(&root)
}

struct Config {
    data: [u8; MAX_CONFIG],
    len: usize,
}

impl Config {
    fn read(root: &Directory, name: &str) -> Result<Self, Error> {
        let file = root.open_file_in_dir(name, Mode::ReadOnly)?;
        let mut data = [0; MAX_CONFIG];
        let len = file.length() as usize;
        if len > MAX_CONFIG {
            return Err(Error::Config);
        }
        let mut got = 0;
        while got < len {
            match file.read(&mut data[got..len])? {
                0 => return Err(Error::Verify),
                n => got += n,
            }
        }
        Ok(Self { data, len })
    }

    fn text(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

fn verify(root: &Directory, name: &str, mut want: &[u8]) -> Result<(), Error> {
    let file = root.open_file_in_dir(name, Mode::ReadOnly)?;
    if file.length() as usize != want.len() {
        return Err(Error::Verify);
    }
    let mut block = [0; 512];
    while !want.is_empty() {
        let n = file.read(&mut block)?;
        if n == 0 || want.get(..n) != Some(&block[..n]) {
            return Err(Error::Verify);
        }
        want = &want[n..];
    }
    Ok(())
}

fn replace(root: &Directory, name: &str, data: &[u8]) -> Result<(), Error> {
    let file = root.open_file_in_dir(name, Mode::ReadWriteCreateOrTruncate)?;
    file.write(data)?;
    file.close()?;
    verify(root, name, data)
}

/// Writes the kernel into the unused place and a tryboot.txt that starts it.
pub fn install(update: &Update) -> Result<(), Error> {
    with_card(|root| {
        let current = Config::read(root, CONFIG)?;
        let other = 1 - config::kernel(current.text()).ok_or(Error::Config)?;
        let from = if update.config.is_empty() { current.text() } else { update.config };
        let start = update.start.and_then(|i| proto::Mode::PRESETS.get(i as usize)).map(|(name, _)| *name);
        let mut trial = [0; MAX_CONFIG];
        let len = config::make(from, other, update.build, start, &mut trial).ok_or(Error::Config)?;
        replace(root, config::KERNELS[other], update.kernel)?;
        replace(root, TRIAL, &trial[..len])
    })
}

/// Makes the kernel on trial the one that always starts. Returns its build.
pub fn confirm() -> Result<u64, Error> {
    with_card(|root| {
        let mut trial = Config::read(root, TRIAL)?;
        config::kernel(trial.text()).ok_or(Error::Config)?;
        let file = root.open_file_in_dir(CONFIG, Mode::ReadWriteAppend)?;
        // Never shorter, so that a single sector is all that has to change.
        let len = trial.len.max(file.length() as usize);
        if len > MAX_CONFIG {
            return Err(Error::Config);
        }
        trial.data[trial.len..len].fill(b'\n');
        trial.len = len;
        file.seek_from_start(0)?;
        file.write(trial.text())?;
        file.close()?;
        verify(root, CONFIG, trial.text())?;
        Ok(config::build(trial.text()))
    })
}

/// The mode to begin with, if one is set. A kernel on trial has its own config.
pub fn start_mode(trial: bool) -> Result<Option<proto::Mode>, Error> {
    with_card(|root| {
        let config = Config::read(root, if trial { TRIAL } else { CONFIG })?;
        config::start(config.text()).map(|name| proto::Mode::from_name(name).ok_or(Error::Config)).transpose()
    })
}

/// The build that always starts.
pub fn build() -> Result<u64, Error> {
    with_card(|root| Ok(config::build(Config::read(root, CONFIG)?.text())))
}
