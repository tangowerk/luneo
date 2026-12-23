#!/bin/sh
# Builds the kernel and sends it, signed, to a running receiver: scripts/ota.sh run|install ADDRESS [more arguments]
set -eu
cd "$(dirname "$0")/.."
key=${LUNEO_BEAM_UPDATE_KEY:-$HOME/.config/luneo-beam/update.key}
scripts/build.sh > /dev/null
cargo build --quiet --release --package luneo-beam-tool --target-dir target
action=$1
shift
exec target/release/beam-update "$action" --key "$key" "$@"
