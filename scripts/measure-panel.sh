#!/usr/bin/env bash
# Measures the info panel of a running luneod: PSS + idle wakeups/CPU closed, while the panel
# is open (load tick 1/s), and closed again. Hot-corner and marker surfaces stay as configured.
# Usage: scripts/measure-panel.sh [pid]   (default: pidof luneod)   IDLE=30 OPEN=10
# WHAT=palette measures the palette (opens with the panel) instead of the panel alone.
set -euo pipefail
pid=${1:-$(pidof luneod)}
idle=${IDLE:-30}
open=${OPEN:-10}
what=${WHAT:-panel}
luneo=${LUNEO:-$(dirname "$0")/../target/release/luneo}

pss() { awk '/^Pss:/{printf "%.1f", $2/1024}' /proc/$pid/smaps_rollup; }
ctxt() { cat /proc/$pid/task/*/status | awk '/ctxt_switches/{s+=$2} END{print s}'; }
cpu() { awk '{print $14+$15}' /proc/$pid/stat; }
hz=$(getconf CLK_TCK)
window() { # $1 seconds -> "wakeups_per_s cpu_pct"
  local c0 t0 c1 t1; c0=$(ctxt); t0=$(cpu); sleep "$1"; c1=$(ctxt); t1=$(cpu)
  awk -v dc=$((c1 - c0)) -v dt=$((t1 - t0)) -v hz="$hz" -v s="$1" 'BEGIN{printf "%.2f %.3f", dc/s, dt/hz/s*100}'
}

pss0=$(pss)
threads=$(ls /proc/$pid/task | wc -l)
read -r wk0 cpu0 <<<"$(window "$idle")"
"$luneo" "$what" show >/dev/null; sleep 1
pss1=$(pss)
read -r wk1 cpu1 <<<"$(window "$open")"
"$luneo" "$what" hide >/dev/null; sleep 1
pss2=$(pss)
read -r wk2 cpu2 <<<"$(window "$idle")"
printf '{"pss_closed_mb":%s,"threads":%d,"idle_wakeups_s":%s,"idle_cpu_pct":%s,"pss_open_mb":%s,"open_wakeups_s":%s,"open_cpu_pct":%s,"pss_after_mb":%s,"after_wakeups_s":%s,"after_cpu_pct":%s}\n' \
  "$pss0" "$threads" "$wk0" "$cpu0" "$pss1" "$wk1" "$cpu1" "$pss2" "$wk2" "$cpu2"
