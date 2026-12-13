#!/bin/sh
# Release (or dist) luneo-lock and luneo-wm must not contain the guest-only lock test hooks (W6):
# the fake password (luneo-lock) and virtual input on the lock screen (luneo-wm). Their variable
# names are compiled into debug builds only. Usage: scripts/check-lock-release.sh [BIN…]
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- target/release/luneo-lock target/release/luneo-wm
for b in "$@"; do
    [ -f "$b" ] || { echo "missing: $b (build first)" >&2; exit 2; }
    n=$(strings "$b" | grep -cE 'LUNEO_LOCK_FAKE_PASSWORD|LUNEO_WM_TEST_LOCK_INPUT' || true)
    if [ "$n" != 0 ]; then
        echo "FAIL: $b contains a guest-only lock test hook" >&2
        exit 1
    fi
    echo "ok: $b has no lock test hook"
done
