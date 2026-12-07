#!/usr/bin/env bash
# Installs (or with --remove removes) luneo's hibernate-after-suspend helper: run as root, e.g.
#   sudo scripts/install-sleep-helper.sh [--remove]
# Puts /usr/local/lib/luneo/sleep-delay and the polkit action org.luneo.sleep-delay: luneod runs
# `pkexec /usr/local/lib/luneo/sleep-delay <seconds>` before a suspend-then-hibernate; the polkit action allows the active session without a password.
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
helper=/usr/local/lib/luneo/sleep-delay
policy=/usr/share/polkit-1/actions/org.luneo.sleep-delay.policy
if [[ ${1:-} == --remove ]]; then
  rm -f "$helper" "$policy"
  rmdir --ignore-fail-on-non-empty /usr/local/lib/luneo 2>/dev/null || true
  echo "removed $helper and $policy"
  exit 0
fi
repo=$(realpath "$(dirname "$0")/..")
install -d -m755 -o root -g root /usr/local/lib/luneo
install -m755 -o root -g root "$repo/contrib/root/sleep-delay" "$helper"
install -m644 -o root -g root "$repo/contrib/root/org.luneo.sleep-delay.policy" "$policy"
echo "installed $helper and $policy"
