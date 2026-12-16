#!/bin/sh
# luneo-wm's idle cost in the wm guest (A-12): three kitty windows on three workspaces, idle (map
# closed), idle with the map open, then N workspace switches back and forth (frame times: run it
# with WM_STATS in the guest). Start the guest first (scripts/wm-guest.sh start; WM_BIN=… there
# compares another luneo-wm build). Uses the windows that are there; opens kitty windows when fewer
# than three exist.
# MSG=/path/to/luneo-wm picks the `luneo-wm msg` client (an older build speaks an older protocol).
#   scripts/wm-perf.sh [SECONDS] [SWITCHES]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
N=${1:-30}
F=${2:-12}
MSG=${MSG:-luneo-wm}
W() { "$here/wm-guest.sh" run "$MSG" msg "$@"; }
have=$(W state | jq '.windows | length')
while [ "$have" -lt 3 ]; do
    "$here/wm-guest.sh" run sh -c 'kitty >/dev/null 2>&1 &'
    have=$((have + 1))
done
sleep 3
ids=$(W state | jq -r '.windows[].id' | head -3)
i=0
for id in $ids; do
    i=$((i + 1))
    W move "$id" "perf-$i"
done
W map 0
# kitty blinks its cursor for 15 s after it last had input or focus (cursor_stop_blinking_after):
# frames, not luneo-wm's idle cost.
sleep 20
echo "idle, map closed:"
"$here/wm-idle.sh" wm "$N"
W map 1
sleep 3
echo "idle, map open:"
"$here/wm-idle.sh" wm "$N"
W map 0
sleep 2
k=0
while [ "$k" -lt "$F" ]; do
    if [ $((k % 2)) -eq 0 ]; then W go next; else W go prev; fi
    sleep 1.2
    k=$((k + 1))
done
echo "switches: $F"
echo "load: $(cut -d' ' -f1-3 /proc/loadavg)"
