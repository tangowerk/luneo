#!/usr/bin/env bash
# Compares luneod's render paths in the guest (B-134): PSS, idle wakeups and commits, paint times
# for opening the panel and typing. Restarts the guest luneod once per mode (guest must run:
# scripts/wm-guest.sh start). Never touches the user's luneod.
#
#   scripts/measure-render-paths.sh [dmabuf] [shm] [lvp]     (default: all three)
#
# lvp needs a lavapipe ICD file: LVP_ICD=/path/lvp_icd.json (e.g. from an extracted
# vulkan-swrast package with library_path made absolute); the loader then sees only lavapipe.
# Typing writes "network settings" into the panel's search (no Enter).
set -uo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd)
cd "$REPO"
. scripts/guest-name.sh
UNIT=luneo-wm-guest$SFX
G="scripts/wm-guest.sh run"
idle=${IDLE:-30}

metrics() { # pid -> "commits paints paint_avg_us paint_max_us"
    local since
    since=$(date '+%Y-%m-%d %H:%M:%S')
    kill -USR1 "$1"
    sleep 0.3
    journalctl --user -u "$UNIT" --since "$since" -o cat --no-pager | grep '"variant":"luneod"' | tail -1 |
        python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); print(d["commits"], d["paints"], d["paint_avg_us"], d["paint_max_us"])'
}
ctxt() { cat /proc/"$1"/task/*/status | awk '/ctxt_switches/{s+=$2} END{print s}'; }
pss() { awk '/^Pss:/{p=$2} /^Pss_Anon:/{a=$2} END{printf "%.1f/%.1f", p/1024, a/1024}' /proc/"$1"/smaps_rollup; }
# Average paint time of the paints between two metrics samples (n1 a1 n2 a2).
avg() { awk -v n1="$1" -v a1="$2" -v n2="$3" -v a2="$4" 'BEGIN{d=n2-n1; printf "%.0f", (d > 0 ? (n2*a2-n1*a1)/d : 0)}'; }
rate() { awk -v a="$1" -v b="$2" -v s="$idle" 'BEGIN{printf "%.2f", (b-a)/s}'; }

[ $# -gt 0 ] || set -- dmabuf shm lvp
for mode in "$@"; do
    case $mode in
    dmabuf) env= ;;
    shm) env=LUNEO_RENDER=shm ;;
    lvp)
        [ -f "${LVP_ICD:-}" ] || { echo "lvp: set LVP_ICD to a lavapipe ICD json" >&2; continue; }
        env="VK_ICD_FILENAMES=$LVP_ICD" ;;
    *) echo "unknown mode $mode" >&2; continue ;;
    esac
    GUEST_ENV="$env" scripts/wm-guest.sh luneod >/dev/null 2>&1
    sleep 10
    pid=$(systemctl --user show "$UNIT" -p MainPID --value)
    path=$(journalctl --user -u "$UNIT" -o cat --no-pager -n 200 | grep 'render path' | tail -1)
    p0=$(pss "$pid")
    read -r c0 n0 a0 _ < <(metrics "$pid"); x0=$(ctxt "$pid"); sleep "$idle"; x1=$(ctxt "$pid")
    read -r c1 n1 a1 _ < <(metrics "$pid")
    $G luneo panel show >/dev/null 2>&1; sleep 1.5
    read -r _ n2 a2 m2 < <(metrics "$pid")
    $G wtype -d 80 "network settings" >/dev/null 2>&1; sleep 1
    read -r _ n3 a3 _ < <(metrics "$pid")
    p1=$(pss "$pid")
    $G luneo panel hide >/dev/null 2>&1; sleep 2
    read -r c4 _ _ _ < <(metrics "$pid"); x2=$(ctxt "$pid"); sleep "$idle"; x3=$(ctxt "$pid")
    read -r c5 _ _ _ < <(metrics "$pid")
    echo "$mode: $path"
    echo "  pss total/anon closed $p0 MB, open $p1 MB"
    echo "  idle ${idle}s: wakeups/s $(rate "$x0" "$x1"), commits $((c1 - c0)); after the panel: wakeups/s $(rate "$x2" "$x3"), commits $((c5 - c4))"
    echo "  panel open: paints $((n2 - n1)), avg $(avg "$n1" "$a1" "$n2" "$a2") us, max $m2 us; typing: paints $((n3 - n2)), avg $(avg "$n2" "$a2" "$n3" "$a3") us"
done
GUEST_ENV= scripts/wm-guest.sh luneod >/dev/null 2>&1
