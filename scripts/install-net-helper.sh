#!/usr/bin/env bash
# Installs (or with --remove removes) luneo's network adapter reset helper: run as root, e.g.
#   sudo scripts/install-net-helper.sh [--remove]
# Puts /usr/local/lib/luneo/net-reset and the polkit action org.luneo.net-reset: luneod runs
# `pkexec /usr/local/lib/luneo/net-reset <interface>`, which asks for the password in luneo's
# polkit dialog (kept for a few minutes).
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
helper=/usr/local/lib/luneo/net-reset
policy=/usr/share/polkit-1/actions/org.luneo.net-reset.policy
if [[ ${1:-} == --remove ]]; then
  rm -f "$helper" "$policy"
  rmdir --ignore-fail-on-non-empty /usr/local/lib/luneo 2>/dev/null || true
  echo "removed $helper and $policy"
  exit 0
fi
repo=$(realpath "$(dirname "$0")/..")
install -d -m755 -o root -g root /usr/local/lib/luneo
install -m755 -o root -g root "$repo/contrib/root/net-reset" "$helper"
install -m644 -o root -g root "$repo/contrib/root/org.luneo.net-reset.policy" "$policy"
echo "installed $helper and $policy"
