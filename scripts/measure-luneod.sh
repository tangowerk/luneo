#!/usr/bin/env bash
# Measures a running luneod: PSS and threads, idle wakeups/CPU over IDLE seconds (default 30),
# then the same after the OSD was shown and hidden again (surface kept, then freed after 60 s).
# Usage: scripts/measure-luneod.sh [pid]   (default: pidof luneod)
set -euo pipefail
pid=${1:-$(pidof luneod)}
idle=${IDLE:-30}
luneo=${LUNEO:-$(dirname "$0")/../target/release/luneo}

pss() { awk '/^Pss:/{p=$2} /^Pss_Anon:/{a=$2} /^Pss_File:/{f=$2} END{printf "%.1f %.1f %.1f", p/1024, a/1024, f/1024}' /proc/$pid/smaps_rollup; }
ctxt() { cat /proc/$pid/task/*/status | awk '/ctxt_switches/{s+=$2} END{print s}'; }
cpu() { awk '{print $14+$15}' /proc/$pid/stat; }
hz=$(getconf CLK_TCK)
window() { # prints "wakeups_per_s cpu_pct"
  local c0 t0 c1 t1; c0=$(ctxt); t0=$(cpu); sleep "$idle"; c1=$(ctxt); t1=$(cpu)
  awk -v dc=$((c1 - c0)) -v dt=$((t1 - t0)) -v hz="$hz" -v idle="$idle" 'BEGIN{printf "%.2f %.3f", dc/idle, dt/hz/idle*100}'
}

read -r pss0 anon0 file0 <<<"$(pss)"
threads=$(ls /proc/$pid/task | wc -l)
read -r wk0 cpu0 <<<"$(window)"
"$luneo" osd volume 42 >/dev/null; sleep 3
read -r pss1 _ _ <<<"$(pss)"
read -r wk1 cpu1 <<<"$(window)"
printf '{"pss_mb":%s,"pss_anon_mb":%s,"pss_file_mb":%s,"threads":%d,"idle_wakeups_s":%s,"idle_cpu_pct":%s,"pss_after_osd_mb":%s,"idle_after_osd_wakeups_s":%s,"idle_after_osd_cpu_pct":%s}\n' \
  "$pss0" "$anon0" "$file0" "$threads" "$wk0" "$cpu0" "$pss1" "$wk1" "$cpu1"
