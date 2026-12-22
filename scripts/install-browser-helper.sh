#!/usr/bin/env bash
# Installs (or with --remove removes) luneo's browser colour helper: run as root, e.g.
#   sudo scripts/install-browser-helper.sh [--remove]
# Puts /usr/local/lib/luneo/browser-color and /etc/sudoers.d/luneo-browser-color, which lets the
# invoking user run exactly `/usr/local/lib/luneo/browser-color <six hex digits>` (or `off`) without a password.
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
user=${SUDO_USER:?run through sudo so the user is known}
helper=/usr/local/lib/luneo/browser-color
rule=/etc/sudoers.d/luneo-browser-color
if [[ ${1:-} == --remove ]]; then
  rm -f "$rule" "$helper"
  rmdir --ignore-fail-on-non-empty /usr/local/lib/luneo 2>/dev/null || true
  echo "removed $helper and $rule"
  exit 0
fi
repo=$(realpath "$(dirname "$0")/..")
install -d -m755 -o root -g root /usr/local/lib/luneo
install -m755 -o root -g root "$repo/contrib/root/browser-color" "$helper"
tmp=$(mktemp)
hex='[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'
printf '%s ALL=(root) NOPASSWD: %s %s, %s off\n' "$user" "$helper" "$hex" "$helper" > "$tmp"
visudo -cf "$tmp" >/dev/null
install -m 0440 -o root -g root "$tmp" "$rule"
rm -f "$tmp"
echo "installed $helper and $rule (user $user)"
