//! What the receiver shows and plays while nobody sends: a small demo in the manner of the 8 and 16 bit computers, with
//! the device's data in the middle. Plain computation, so that it runs on the PC too (examples/render.rs).
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod module;
mod scene;
mod tune;

pub use module::Module;
pub use scene::{Info, Panel, Scene, VALUE};
pub use tune::{Tune, VOICES};

/// What plays: a song given at build time (build.rs), otherwise the own tune.
#[cfg(not(song))]
pub type Music = Tune;

#[cfg(song)]
pub use song::Music;

#[cfg(song)]
mod song {
    use crate::{Module, VOICES};

    static SONG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/song.xm"));

    pub struct Music(Module<{ SONG.len() }>);

    impl Music {
        #[allow(clippy::new_without_default)]
        pub const fn new() -> Self {
            Self(Module::new())
        }

        /// From the beginning; silent if the song is of no use.
        pub fn restart(&mut self) {
            let _ = self.0.load(SONG);
        }

        pub fn levels(&self) -> [u8; VOICES] {
            self.0.levels()
        }

        pub fn sample(&mut self) -> [i16; 2] {
            self.0.sample()
        }
    }
}

/// 127 * sine, 256 steps per turn (Bhaskara's approximation).
const fn sine_table() -> [i8; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 128 {
        let p = i * (128 - i);
        let value = (127 * 16 * p / (5 * 128 * 128 - 4 * p)) as i8;
        table[i as usize] = value;
        table[i as usize + 128] = -value;
        i += 1;
    }
    table
}

static SINE: [i8; 256] = sine_table();

/// `amplitude` * sine of `angle`/256 turns.
fn sine(angle: u32, amplitude: i32) -> i32 {
    SINE[(angle & 255) as usize] as i32 * amplitude / 127
}
