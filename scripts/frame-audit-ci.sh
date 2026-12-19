#!/usr/bin/env bash
# Frame audit without a desktop (B-197): luneo-wm --backend headless with LUNEO_WM_AUDIT=1, three
# terminals, the window actions of frame-audit.sh (no panel: no luneod here). Fails when any frame
# showed a window in a size its client hadn't drawn yet (an "audit stale window" line).
# Own runtime and config dirs: it never touches a running session.
#   scripts/frame-audit-ci.sh [path/to/luneo-wm]   (default target/release/luneo-wm)
# Terminal: foot if installed (shm, light on a software renderer), else kitty.
# LUNEO_WM_HOLD_MS (default 1000 here) lets slow software rendering finish a resize in time:
# the audit checks what is shown, not how fast.
set -u
R=$(cd "$(dirname "$0")/.." && pwd)
WM=${1:-$R/target/release/luneo-wm}
T=$(mktemp -d)
trap 'kill $(jobs -p) 2>/dev/null; wait 2>/dev/null; rm -rf "$T"' EXIT
mkdir -m 700 "$T/run" "$T/config"
export XDG_RUNTIME_DIR=$T/run XDG_CONFIG_HOME=$T/config
unset WAYLAND_DISPLAY DISPLAY
export WAYLAND_DISPLAY=luneo-audit
LOG=$T/wm.log

if command -v foot >/dev/null; then term() { foot --app-id "aud$1" sh -c 'sleep 600'; }
else term() { kitty -o confirm_os_window_close=0 --class "aud$1" sh -c 'sleep 600'; }; fi

LUNEO_WM_AUDIT=1 LUNEO_WM_HOLD_MS=${LUNEO_WM_HOLD_MS:-1000} "$WM" --backend headless --socket "$WAYLAND_DISPLAY" >"$LOG" 2>&1 &
for _ in $(seq 50); do [ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] || { echo "luneo-wm did not start:"; cat "$LOG"; exit 1; }

m() { "$WM" msg "$@" >/dev/null 2>&1; }
state() { "$WM" msg state 2>/dev/null; }
ids() { state | jq -r '[.windows[]? | select(.app_id|startswith("aud")) | .id] | join(" ")'; }
open() {
    term "$1" >/dev/null 2>&1 &
    for _ in $(seq 100); do state | jq -e ".windows[]?|select(.app_id==\"aud$1\")" >/dev/null && return; sleep 0.1; done
    echo "terminal aud$1 did not map"; cat "$LOG"; exit 1
}
act() { name=$1; shift; echo "== $name"; "$@"; sleep 0.8; }

act "open 1st window" open 1
act "open 2nd window" open 2
act "open 3rd window" open 3
set -- $(ids); A=$1; B=$2; C=$3
m focus "$A"; sleep 0.3
act "fullscreen on" m fullscreen "$A" 1
act "fullscreen off" m fullscreen "$A" 0
act "pseudo fullscreen on" m pseudo "$A" 1
act "pseudo fullscreen off" m pseudo "$A" 0
act "maximize on" m maximize "$A" 1
act "maximize off" m maximize "$A" 0
act "float on" m float "$A" 1
act "float off" m float "$A" 0
act "swap right" m swap r
act "swap master" m swap master
for l in columns dwindle grid master; do act "layout $l" m layout 0 "$l"; done
act "headers show" m headers 0 1
act "headers hide" m headers 0 0
act "minimize" m minimize "$C" 1
act "restore" m minimize "$C" 0
act "move window to ws 2" m move-to "$C" 2
act "show ws 2" m show 2
act "show ws 1" m show 1
act "move back to ws 1" m move-to "$C" 1
act "map open" m map 1
act "map close" m map 0
act "focus change" m focus "$B"
act "close window" m close "$C"
sleep 1

echo
grep 'luneo-wm: audit' "$LOG" | sed 's/^luneo-wm: audit /  /'
stale=$(grep -c 'audit stale window' "$LOG")
if [ "$stale" -gt 0 ]; then
    echo "FAIL: $stale stale window run(s)"
    exit 1
fi
echo "OK: no stale frames"
