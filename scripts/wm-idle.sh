#!/bin/sh
# Idle cost of the wm guest's luneod (W3): PSS, wakeups (context switches), CPU time and surface
# commits over N seconds (default 30), without touching anything. Run with the guest at rest.
# `wm` measures luneo-wm itself instead (PSS, wakeups, CPU; no commit count).
#   scripts/wm-idle.sh [wm] [SECONDS]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$here/.." && pwd)
. "$here/guest-name.sh"
WHO=luneod
if [ "${1:-}" = wm ]; then WHO=luneo-wm; shift; fi
N=${1:-30}
if [ "$WHO" = luneo-wm ]; then
    pid=$(cat "${XDG_RUNTIME_DIR:?}/luneo-wm-guest$SFX/pid" 2>/dev/null || echo 0)
else
    pid=$(systemctl --user show -p MainPID --value "luneo-wm-guest$SFX")
fi
[ "$pid" -gt 0 ] || { echo "no guest $WHO" >&2; exit 1; }
cs() { awk '/ctxt_switches/ { s += $2 } END { print s }' /proc/"$pid"/task/*/status; }
cpu() { awk '{ print $14 + $15 }' /proc/"$pid"/stat; }
commits() {
    if [ "$WHO" = luneo-wm ]; then echo 0; return; fi
    "$here/wm-guest.sh" run luneo --json introspect | jq '.canvas.world.luneod_commits'
}
c0=$(cs); t0=$(cpu); k0=$(commits)
sleep "$N"
c1=$(cs); t1=$(cpu); k1=$(commits)
pss=$(awk '/^Pss:/ { print $2 }' /proc/"$pid"/smaps_rollup)
anon=$(awk '/^Pss_Anon:/ { print $2 }' /proc/"$pid"/smaps_rollup)
awk -v c="$((c1 - c0))" -v t="$((t1 - t0))" -v k="$((k1 - k0))" -v n="$N" -v p="$pss" -v a="$anon" -v w="$WHO" 'BEGIN {
    printf "%s: pss %.1f MB (anon %.1f MB)  wakeups %.2f/s  cpu %d ticks  commits %d in %d s\n", w, p / 1024, a / 1024, c / n, t, k, n }'
