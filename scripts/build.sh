#!/bin/sh
# Builds target/kernel8.img. Arguments go to cargo (e.g. --features fault-test).
set -eu
cd "$(dirname "$0")/.."
target=aarch64-unknown-none
# Applies only to this target; no home directory in the binary.
export CARGO_TARGET_AARCH64_UNKNOWN_NONE_RUSTFLAGS="-C target-cpu=cortex-a72 --remap-path-prefix=$HOME=/home/user"
cargo build --quiet --release --package luneo-beam-kernel --target $target "$@"
objcopy=$(rustc --print sysroot)/lib/rustlib/$(rustc --print host-tuple)/bin/llvm-objcopy
"$objcopy" -O binary target/$target/release/luneo-beam-kernel target/kernel8.img
ls -l target/kernel8.img
# Large statics must start as zeros, or the file grows and loading it over the UART takes a minute.
[ "$(stat -c %s target/kernel8.img)" -lt 200000 ] || { echo "kernel8.img is too large" >&2; exit 1; }
