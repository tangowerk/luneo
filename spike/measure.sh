#!/usr/bin/env bash
# Measures one spike variant on the live session.
# Usage: measure.sh <binary> [args...]   (IDLE=30 seconds by default)
# Prints one JSON line: PSS shown/hidden, idle wakeups/s and CPU %, commits during idle,
# first-frame and show latency, binary size.
set -euo pipefail
bin=$1; shift
idle=${IDLE:-30}
log=$(mktemp)
"$bin" "$@" >"$log" 2>&1 &
pid=$!
trap 'kill $pid 2>/dev/null || true; rm -f "$log"' EXIT

pss() { awk '/^Pss:/{p=$2} /^Pss_Anon:/{a=$2} /^Pss_File:/{f=$2} END{printf "%.1f %.1f %.1f", p/1024, a/1024, f/1024}' /proc/$pid/smaps_rollup; }
ctxt() { cat /proc/$pid/task/*/status | awk '/ctxt_switches/{s+=$2} END{print s}'; }
cpu() { awk '{print $14+$15}' /proc/$pid/stat; }
metric() { kill -USR1 $pid; sleep 0.3; tail -n1 "$log"; }

sleep 3
read -r pss_shown anon_shown file_shown <<<"$(pss)"
threads=$(ls /proc/$pid/task | wc -l)
m0=$(metric)
c0=$(ctxt); t0=$(cpu)
sleep "$idle"
c1=$(ctxt); t1=$(cpu)
m1=$(metric)
commits0=$(sed 's/.*"commits":\([0-9]*\).*/\1/' <<<"$m0")
commits1=$(sed 's/.*"commits":\([0-9]*\).*/\1/' <<<"$m1")

kill -USR2 $pid; sleep 2   # hide
read -r pss_hidden _ _ <<<"$(pss)"
kill -USR2 $pid; sleep 1   # show again
read -r pss_reshown _ _ <<<"$(pss)"
m2=$(metric)
hz=$(getconf CLK_TCK)

first=$(sed 's/.*"first_frame_ms":\([0-9.null]*\).*/\1/' <<<"$m2")
show=$(sed 's/.*"last_show_ms":\([0-9.null]*\).*/\1/' <<<"$m2")
pavg=$(sed 's/.*"paint_avg_us":\([0-9]*\).*/\1/' <<<"$m2")
pmax=$(sed 's/.*"paint_max_us":\([0-9]*\).*/\1/' <<<"$m2")
size=$(( $(stat -c %s "$bin") / 1024 ))
awk -v b="$(basename "$bin") $*" -v ps="$pss_shown" -v pa="$anon_shown" -v pf="$file_shown" \
    -v ph="$pss_hidden" -v pr="$pss_reshown" -v th="$threads" \
    -v dc=$((c1 - c0)) -v dt=$((t1 - t0)) -v hz="$hz" -v idle="$idle" -v cm=$((commits1 - commits0)) \
    -v first="$first" -v show="$show" -v pavg="$pavg" -v pmax="$pmax" -v size="$size" 'BEGIN{
  printf "{\"run\":\"%s\",\"pss_shown_mb\":%s,\"pss_anon_mb\":%s,\"pss_file_mb\":%s,\"pss_hidden_mb\":%s,\"pss_reshown_mb\":%s,\"threads\":%d,", b, ps, pa, pf, ph, pr, th
  printf "\"idle_wakeups_s\":%.2f,\"idle_cpu_pct\":%.3f,\"idle_commits\":%d,", dc/idle, dt/hz/idle*100, cm
  printf "\"first_frame_ms\":%s,\"show_ms\":%s,\"paint_avg_us\":%s,\"paint_max_us\":%s,\"bin_kb\":%d}\n", first, show, pavg, pmax, size
}'
kill -TERM $pid
