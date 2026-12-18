#!/bin/sh
# Frame audit (B-195): ~30 window actions in a named guest started with WM_ENV="LUNEO_WM_AUDIT=1",
# printing the audit lines each action caused (stale windows, holds, redraw bursts).
# Usage: LUNEO_GUEST_NAME=audit scripts/frame-audit.sh [stop]   (stop: SIGSTOP the test clients
# during each action: holds time out at 150 ms, LUNEO_WM_HOLD_MS raises that)
set -u
R=$(cd "$(dirname "$0")/.." && pwd)
G="$R/scripts/wm-guest.sh"
LOG=${XDG_RUNTIME_DIR:?}/luneo-wm-guest-${LUNEO_GUEST_NAME:?}/wm.log
STOP=${1:-}
m() { "$G" run luneo-wm msg "$@" >/dev/null 2>&1; }
ids() { "$G" run luneo-wm msg state | jq -r '[.windows[]? | select(.app_id|startswith("aud")) | .id] | join(" ")'; }
pids() { pgrep -f 'kitty.*--class aud' | tr '\n' ' '; }
mark=0
since() { mark=$(wc -l < "$LOG"); }
show() { sleep 1.2; tail -n +$((mark + 1)) "$LOG" | grep 'audit' | sed 's/^.*luneo-wm: audit /    /'; }
act() {
    name=$1; shift
    echo "== $name"
    [ "$STOP" = stop ] && kill -STOP $(pids) 2>/dev/null
    since
    "$@"
    [ "$STOP" = stop ] && { sleep 0.4; kill -CONT $(pids) 2>/dev/null; }
    show
}
kitty_open() {
    systemd-run --user --quiet --collect -u "aud-$1" -E WAYLAND_DISPLAY="wayland-luneo-wm-$LUNEO_GUEST_NAME" \
        kitty -o confirm_os_window_close=0 --class "aud$1" sh -c 'sleep 600'
    i=0; while [ $i -lt 50 ] && ! "$G" run luneo-wm msg state | jq -e ".windows[]?|select(.app_id==\"aud$1\")" >/dev/null; do sleep 0.1; i=$((i+1)); done
}
"$G" run luneo panel hide >/dev/null 2>&1
since; kitty_open 1; show
act "open 2nd window (1 tiles to half)" kitty_open 2
act "open 3rd window" kitty_open 3
set -- $(ids); A=$1; B=$2; C=$3
m focus "$A"; sleep 0.5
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
act "layout columns" m layout 0 columns
act "layout dwindle" m layout 0 dwindle
act "layout grid" m layout 0 grid
act "layout master" m layout 0 master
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
act "panel show" "$G" run luneo panel show
act "panel hide" "$G" run luneo panel hide
act "focus change" m focus "$B"
act "close window" m close "$C"
echo "== idle 3 s"; since; sleep 3; show
systemctl --user stop aud-1 aud-2 aud-3 2>/dev/null || true
