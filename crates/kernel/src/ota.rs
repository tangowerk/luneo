//! Updates over the network: takes a signed package over TCP and starts the kernel in it (scripts/ota.sh sends one).

use crate::{load, println, time};
use luneo_beam_update::{Action, HEADER, MAX_PACKAGE, Update, VerifyingKey};
use smoltcp::socket::tcp;

const KEY: &[u8; 32] = include_bytes!(concat!(env!("OUT_DIR"), "/update.key"));
const SILENCE_US: u64 = 5_000_000;
/// Time for the answer to reach the sender before the network goes down.
const GOODBYE_US: u64 = 200_000;

enum State {
    /// Collecting: the length first, then the package.
    Receiving { length: [u8; 4], got: usize },
    Answered,
    /// Starts the kernel in the package, of this length, at this time.
    Starting { kernel: usize, at: u64 },
}

pub struct Ota {
    state: State,
    heard: u64,
}

const START: State = State::Receiving { length: [0; 4], got: 0 };

impl Ota {
    pub fn new() -> Self {
        Self { state: START, heard: 0 }
    }

    /// `port`: where to listen.
    pub fn poll(&mut self, socket: &mut tcp::Socket, port: u16) {
        if let State::Starting { kernel, at } = self.state {
            if time::micros() > at {
                println!("starting the update");
                load::start(load::STAGING + HEADER, kernel);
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
        let len = u32::from_le_bytes(*length) as usize;
        if *got < 4 || (len <= MAX_PACKAGE && *got < 4 + len) {
            if !socket.may_recv() && socket.state() != tcp::State::SynReceived {
                socket.abort(); // the sender gave up
            }
            return;
        }
        self.state = State::Answered;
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
                self.state = State::Starting { kernel: update.kernel.len(), at: time::micros() + GOODBYE_US };
                Ok("OK starting")
            }
            Action::Install => Err("installing is not possible yet"),
        }
    }
}
