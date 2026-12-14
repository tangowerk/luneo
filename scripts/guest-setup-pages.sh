#!/bin/sh
# Walks Setup's navigation in the guest of this checkout (luneo-wm or Hyprland guest) and
# screenshots every page: scripts/guest-setup-pages.sh wm|hypr OUTDIR [COUNT]
# Needs a running guest (scripts/wm-guest.sh start | scripts/guest.sh start) and a build.
set -eu
REPO=$(cd "$(dirname "$0")/.." && pwd)
KIND=${1:?wm|hypr}; OUT=${2:?outdir}; N=${3:-31}
case $KIND in wm) G=$REPO/scripts/wm-guest.sh ;; hypr) G=$REPO/scripts/guest.sh ;; *) exit 2 ;; esac
mkdir -p "$OUT"
$G run luneo panel hide >/dev/null 2>&1 || true
$G run luneo panel show setup >/dev/null
sleep 1
"$REPO/scripts/guest-mcp.py" 'keyboard:press {"keys":"Tab"}' >/dev/null
i=0
while [ "$i" -lt "$N" ]; do
  sleep 0.4
  $G shot "$OUT/$(printf %02d "$i").png" >/dev/null
  "$REPO/scripts/guest-mcp.py" 'keyboard:press {"keys":"Down"}' >/dev/null
  i=$((i + 1))
done
