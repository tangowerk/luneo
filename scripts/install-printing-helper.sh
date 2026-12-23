#!/usr/bin/env bash
# Installs (or with --remove removes) luneo's printing setup helper: run as root, e.g.
#   sudo scripts/install-printing-helper.sh [--remove]
# Puts /usr/local/lib/luneo/printing-setup and the polkit action org.luneo.printing-setup: luneo-printers runs
# `pkexec /usr/local/lib/luneo/printing-setup` from its window (admin password).
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
helper=/usr/local/lib/luneo/printing-setup
policy=/usr/share/polkit-1/actions/org.luneo.printing-setup.policy
if [[ ${1:-} == --remove ]]; then
  rm -f "$helper" "$policy"
  rmdir --ignore-fail-on-non-empty /usr/local/lib/luneo 2>/dev/null || true
  echo "removed $helper and $policy"
  exit 0
fi
repo=$(realpath "$(dirname "$0")/..")
install -d -m755 -o root -g root /usr/local/lib/luneo
install -m755 -o root -g root "$repo/contrib/root/printing-setup" "$helper"
install -m644 -o root -g root "$repo/contrib/root/org.luneo.printing-setup.policy" "$policy"
echo "installed $helper and $policy"
