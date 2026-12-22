//! What the receiver shows and plays while nobody sends: a small demo in the manner of the 8 and 16 bit computers, with
//! the device's data in the middle. Plain computation, so that it runs on the PC too (examples/render.rs).
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

mod scene;
mod tune;

pub use scene::{Info, Panel, Scene, VALUE};
pub use tune::{Tune, VOICES};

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
