//! Updates over the network: takes a signed package over TCP and starts the kernel in it, from RAM or by way of the SD
//! card (scripts/ota.sh sends one).

use crate::restart::{self, Origin, Start};
use crate::{audio::Audio, card, load, log, println, time};
use core::fmt::Write;
use luneo_beam_update::{Action, HEADER, LOG_REQUEST, MAX_PACKAGE, Update, VerifyingKey};
use smoltcp::socket::tcp;

const KEY: &[u8; 32] = include_bytes!(concat!(env!("OUT_DIR"), "/update.key"));
const SILENCE_US: u64 = 5_000_000;
/// Time for the answer to reach the sender before the network goes down.
const GOODBYE_US: u64 = 200_000;
/// A kernel on trial that has no address by then gives up.
const TRIAL_US: u64 = if cfg!(feature = "short-trial") { 3_000_000 } else { 60_000_000 };

enum State {
    /// Collecting: the length first, then the package.
    Receiving { length: [u8; 4], got: usize },
    Answered,
    /// The log, this many bytes in the staging memory, sent up to `at`.
    Sending { len: usize, at: usize },
    /// At this time: starts the kernel in the package, of this length, or without one restarts the device.
    Starting { kernel: Option<usize>, at: u64 },
}

pub struct Ota {
    state: State,
    heard: u64,
    boot: Start,
    confirmed: bool,
    began: u64,
}

const START: State = State::Receiving { length: [0; 4], got: 0 };

impl Ota {
    pub fn new(boot: Start) -> Self {
        Self { state: START, heard: 0, boot, confirmed: false, began: time::micros() }
    }

    fn on_trial(&self) -> bool {
        self.boot.origin == Origin::Trial && !self.confirmed
    }

    /// Makes a kernel on trial permanent once it is `reachable`: then the next update can replace it.
    pub fn trial(&mut self, reachable: bool, audio: &mut Audio) {
        if !self.on_trial() {
            return;
        }
        if reachable {
            audio.silence();
            match card::confirm() {
                Ok(build) => {
                    println!("trial passed, build {build} is permanent");
                    self.confirmed = true;
                    return;
                }
                Err(e) => println!("trial: {e:?}"),
            }
        } else if time::micros() - self.began < TRIAL_US {
            return;
        }
        println!("trial failed, going back");
        crate::uart::flush();
        restart::restart();
    }

    /// `port`: where to listen.
    pub fn poll(&mut self, socket: &mut tcp::Socket, port: u16, audio: &mut Audio) {
        if let State::Starting { kernel, at } = self.state {
            if time::micros() > at {
                println!("starting the update");
                match kernel {
                    Some(len) => load::start(load::STAGING + HEADER, len, self.boot.tree),
                    None => {
                        crate::uart::flush();
                        restart::restart();
                    }
                }
            }
            return;
        }
        if !socket.is_open() {
            self.state = START;
            let _ = socket.listen(port);
            return;
        }
        if !socket.is_active() {
            self.heard = time::micros();
            return;
        }
        if time::micros() - self.heard > SILENCE_US {
            socket.abort();
            return;
        }
        if let State::Sending { len, at } = &mut self.state {
            while *at < *len
                && let Ok(n @ 1..) = socket.send_slice(&load::staging(*len)[*at..])
            {
                *at += n;
                self.heard = time::micros();
            }
            if at == len {
                self.state = State::Answered;
                socket.close();
            }
            return;
        }
        let State::Receiving { length, got } = &mut self.state else { return };
        while socket.can_recv() {
            self.heard = time::micros();
            let result = socket.recv(|data| {
                let n = if *got < 4 {
                    let n = data.len().min(4 - *got);
                    length[*got..*got + n].copy_from_slice(&data[..n]);
                    n
                } else {
                    let len = u32::from_le_bytes(*length) as usize;
                    // The rest of a package that is too large is not even read.
                    let n = if len > MAX_PACKAGE { 0 } else { data.len().min(len + 4 - *got) };
                    load::staging(*got - 4 + n)[*got - 4..].copy_from_slice(&data[..n]);
                    n
                };
                *got += n;
                (n, n)
            });
            if !matches!(result, Ok(1..)) {
                break;
            }
        }
        if *got == 4 && u32::from_le_bytes(*length) == LOG_REQUEST {
            self.state = State::Sending { len: log::read(load::staging(log::MAX_TEXT)), at: 0 };
            return;
        }
        let len = u32::from_le_bytes(*length) as usize;
        if *got < 4 || (len <= MAX_PACKAGE && *got < 4 + len) {
            if !socket.may_recv() && socket.state() != tcp::State::SynReceived {
                socket.abort(); // the sender gave up
            }
            return;
        }
        self.state = State::Answered;
        if len == 0 {
            let mut text = Text { data: [0; 64], len: 0 };
            let state = match self.boot.origin {
                Origin::Ram => "ram",
                Origin::Card => "card",
                Origin::Trial if self.confirmed => "confirmed",
                Origin::Trial => "trial",
            };
            let _ = match card::build() {
                Ok(build) => writeln!(text, "OK {state} build {build}"),
                Err(_) => writeln!(text, "ERROR no usable card"),
            };
            let _ = socket.send_slice(&text.data[..text.len]);
            socket.close();
            return;
        }
        // Writing the card takes seconds.
        audio.silence();
        let answer = if len > MAX_PACKAGE { Err("too large") } else { self.check(len) };
        let _ = match answer {
            Ok(text) => socket.send_slice(text.as_bytes()),
            Err(text) => {
                println!("update refused: {text}");
                let _ = socket.send_slice(b"ERROR ");
                socket.send_slice(text.as_bytes())
            }
        };
        let _ = socket.send_slice(b"\n");
        socket.close();
    }

    fn check(&mut self, len: usize) -> Result<&'static str, &'static str> {
        let key = VerifyingKey::from_bytes(KEY).map_err(|_| "this receiver has no valid key")?;
        let update = Update::open(load::staging(len), &key).map_err(|e| match e {
            luneo_beam_update::Error::Signature => "wrong signature",
            _ => "not a package this receiver knows",
        })?;
        println!("update: build {}, {} bytes, {:?}", update.build, update.kernel.len(), update.action);
        match update.action {
            Action::Run => {
                self.state = State::Starting { kernel: Some(update.kernel.len()), at: time::micros() + GOODBYE_US };
                Ok("OK starting")
            }
            Action::Install if self.on_trial() => Err("still on trial"),
            Action::Install if self.boot.no_trials() => {
                Err("the bootloader in the EEPROM is too old for safe installs, it needs one from 2020-12 or later")
            }
            Action::Install => {
                let start = time::micros();
                card::install(&update).map_err(|e| {
                    println!("card: {e:?}");
                    "could not write to the card"
                })?;
                println!("written to the card in {} ms", (time::micros() - start) / 1000);
                restart::request_trial().map_err(|_| "written, but the firmware can't start it on trial")?;
                self.state = State::Starting { kernel: None, at: time::micros() + GOODBYE_US };
                Ok("OK installed, starting it on trial")
            }
        }
    }
}

struct Text {
    data: [u8; 64],
    len: usize,
}

impl Write for Text {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.data.get_mut(self.len..self.len + s.len()).ok_or(core::fmt::Error)?.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}
