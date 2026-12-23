#!/bin/sh
# Builds target/kernel8.img. Arguments go to cargo (e.g. --features fault-test).
set -eu
cd "$(dirname "$0")/.."
target=aarch64-unknown-none
# Applies only to this target; no home directory in the binary.
export CARGO_TARGET_AARCH64_UNKNOWN_NONE_RUSTFLAGS="-C target-cpu=cortex-a72 --remap-path-prefix=$HOME=/home/user"
# Music of your own for the start screen: an XM module, and a line that says what it is. Never in the repository.
song=${LUNEO_BEAM_SONG-$HOME/.config/luneo-beam/song.xm}
song_size=0
unset LUNEO_BEAM_SONG
if [ -n "$song" ] && [ -f "$song" ]; then
    export LUNEO_BEAM_SONG="$song"
    song_size=$(stat -c %s "$song")
    [ ! -f "${song%.xm}.txt" ] || export LUNEO_BEAM_SONG_CREDIT="${LUNEO_BEAM_SONG_CREDIT-$(cat "${song%.xm}.txt")}"
fi
cargo build --quiet --release --manifest-path crates/kernel/Cargo.toml --target-dir target --target $target "$@"
objcopy=$(rustc --print sysroot)/lib/rustlib/$(rustc --print host-tuple)/bin/llvm-objcopy
"$objcopy" -O binary target/$target/release/luneo-beam-kernel target/kernel8.img
ls -l target/kernel8.img
# Large statics must start as zeros, or the file grows and loading it over the UART takes a minute.
[ "$(stat -c %s target/kernel8.img)" -lt $((300000 + song_size)) ] || { echo "kernel8.img is too large" >&2; exit 1; }
