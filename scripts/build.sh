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
