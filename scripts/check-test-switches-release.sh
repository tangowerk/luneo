#!/bin/sh
# Release (or dist) luneo-wm must not contain the guest-only switches that open privileged
# globals to every client: capture/toplevel list and the clipboard (W7), the session lock and
# the virtual keyboard/pointer (W5/W6), disable_output (A-08), the window requests of luneo_wm_v1 v7 (A-10), capture_next_key (A-11), set_zoom (A-12),
# create/remove_virtual_output (A-13). Their names are compiled into
# debug builds only (crates/wm/src/privileged.rs). luneod: the test lid (LUNEO_TEST_LID_FILE,
# crates/luneod/src/lid.rs). Sibling of scripts/check-lock-release.sh.
# Usage: scripts/check-test-switches-release.sh [BIN…]
set -eu
cd "$(dirname "$0")/.."
[ $# -gt 0 ] || set -- target/release/luneo-wm target/release/luneod
for b in "$@"; do
    [ -f "$b" ] || { echo "missing: $b (build first)" >&2; exit 2; }
    n=$(strings "$b" | grep -cE 'LUNEO_WM_TEST_KEY_HELD|LUNEO_WM_CAPTURE_ANY|LUNEO_WM_DATA_CONTROL_ANY|LUNEO_WM_LOCK_ANY|LUNEO_WM_VKBD_ANY|LUNEO_WM_OUTPUTS_ANY|LUNEO_WM_WINDOWS_ANY|LUNEO_WM_KEYS_ANY|LUNEO_WM_ZOOM_ANY|LUNEO_WM_VOUT_ANY|LUNEO_TEST_LID_FILE|LUNEO_AGENT_AUTOGRANT|LUNEO_POLKIT_PROCESS' || true)
    if [ "$n" != 0 ]; then
        echo "FAIL: $b contains a guest-only test switch" >&2
        exit 1
    fi
    echo "ok: $b has no guest-only test switch"
done
