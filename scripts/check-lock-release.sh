#!/bin/sh
# A release (or dist) luneo-lock must not contain the guest's fake password path (W6): the
# variable's name is compiled into debug builds only. Usage: scripts/check-lock-release.sh [BIN…]
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- target/release/luneo-lock
for b in "$@"; do
    [ -f "$b" ] || { echo "missing: $b (build first)" >&2; exit 2; }
    n=$(strings "$b" | grep -c LUNEO_LOCK_FAKE_PASSWORD || true)
    if [ "$n" != 0 ]; then
        echo "FAIL: $b contains LUNEO_LOCK_FAKE_PASSWORD" >&2
        exit 1
    fi
    echo "ok: $b has no fake password path"
done
