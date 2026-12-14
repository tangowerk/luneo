#!/bin/sh
# luneo-wm's idle cost and flight frame times in the wm guest (A-12): three kitty windows on three
# islands, idle (map closed), idle with the map open, then N flights back and forth (frames and the
# longest gap between two frames, from luneo_wm_v1 flight events). Start the guest first
# (scripts/wm-guest.sh start; WM_BIN=… there compares another luneo-wm build). Uses the windows that
# are there; opens kitty windows when fewer than three exist.
# MSG=/path/to/luneo-wm picks the `luneo-wm msg` client (an older build speaks an older protocol).
#   scripts/wm-perf.sh [SECONDS] [FLIGHTS]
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
log=$(mktemp)
timeout $((F * 3 + 6)) "$here/wm-guest.sh" run "$MSG" msg watch >"$log" 2>&1 &
sleep 1
k=0
while [ "$k" -lt "$F" ]; do
    if [ $((k % 2)) -eq 0 ]; then W go next; else W go prev; fi
    sleep 1.2
    k=$((k + 1))
done
sleep 1
echo "flights:"
grep '"flight"' "$log" | jq -s -r '"  \(length) flights: frames \(map(.frames) | min)–\(map(.frames) | max), longest gap \(map(.max_gap_ms) | min)–\(map(.max_gap_ms) | max) ms (median \(map(.max_gap_ms) | sort | .[length / 2 | floor])), \(map(.duration_ms) | min)–\(map(.duration_ms) | max) ms"'
rm -f "$log"
echo "load: $(cut -d' ' -f1-3 /proc/loadavg)"
