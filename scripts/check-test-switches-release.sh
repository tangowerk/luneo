#!/bin/sh
# Release (or dist) luneo-wm must not contain the guest-only switches that open privileged
# globals to every client (W7): capture/toplevel list and the clipboard. Their names are compiled
# into debug builds only (crates/wm/src/privileged.rs). Sibling of scripts/check-lock-release.sh.
# Usage: scripts/check-test-switches-release.sh [BIN…]
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- target/release/luneo-wm
for b in "$@"; do
    [ -f "$b" ] || { echo "missing: $b (build first)" >&2; exit 2; }
    n=$(strings "$b" | grep -cE 'LUNEO_WM_CAPTURE_ANY|LUNEO_WM_DATA_CONTROL_ANY' || true)
    if [ "$n" != 0 ]; then
        echo "FAIL: $b contains a guest-only capture/clipboard test switch" >&2
        exit 1
    fi
    echo "ok: $b has no capture/clipboard test switch"
done
