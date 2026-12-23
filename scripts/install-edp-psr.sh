#!/usr/bin/env bash
# Installs (or with --remove removes) the service that keeps an AMD laptop panel's self refresh (PSR) off while
# another monitor is connected: run as root, e.g.
#   sudo scripts/install-edp-psr.sh [--remove]
# Puts /usr/local/lib/luneo/edp-psr, luneo-edp-psr.service (enabled and started) and the udev rule that makes it
# look again when a monitor is plugged in or out. Nothing is changed for good: --remove (or a reboot without the
# service) allows PSR again.
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
helper=/usr/local/lib/luneo/edp-psr
unit=/etc/systemd/system/luneo-edp-psr.service
rule=/etc/udev/rules.d/90-luneo-edp-psr.rules
if [[ ${1:-} == --remove ]]; then
  systemctl disable --now luneo-edp-psr.service 2>/dev/null || true
  rm -f "$helper" "$unit" "$rule"
  rmdir --ignore-fail-on-non-empty /usr/local/lib/luneo 2>/dev/null || true
  systemctl daemon-reload
  udevadm control --reload
  echo "removed $helper, $unit and $rule"
  exit 0
fi
repo=$(realpath "$(dirname "$0")/..")
install -d -m755 -o root -g root /usr/local/lib/luneo
install -m755 -o root -g root "$repo/contrib/root/edp-psr" "$helper"
install -m644 -o root -g root "$repo/contrib/root/luneo-edp-psr.service" "$unit"
install -m644 -o root -g root "$repo/contrib/root/90-luneo-edp-psr.rules" "$rule"
systemctl daemon-reload
udevadm control --reload
systemctl enable luneo-edp-psr.service
systemctl restart luneo-edp-psr.service
echo "installed $helper, $unit and $rule"
journalctl -u luneo-edp-psr.service -n 3 -o cat --no-pager
