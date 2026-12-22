#!/usr/bin/env bash
# For a luneo installed with scripts/install-user.sh: the Chrome/Chromium policy that installs luneo's
# browser extension from this user's home (~/.local/share/luneo/browser, where install-user.sh puts each
# new version). Once, as root:   sudo scripts/install-browser-policy.sh [--remove]
# The Arch package brings its own policy (luneo.json, extension under /usr/share); this file sorts
# after it and wins. Chrome then says "Managed by your organization".
set -euo pipefail
(( EUID == 0 )) || { echo "run with sudo" >&2; exit 1; }
user=${SUDO_USER:?run through sudo so the user is known}
files=(/etc/opt/chrome/policies/managed/zz-luneo-dev.json /etc/chromium/policies/managed/zz-luneo-dev.json)
if [[ ${1:-} == --remove ]]; then rm -fv "${files[@]}"; exit 0; fi
home=$(getent passwd "$user" | cut -d: -f6)
[[ $home =~ ^/[A-Za-z0-9._/-]+$ ]] || { echo "unusual home path: $home" >&2; exit 1; }
src=$(realpath "$(dirname "$0")/..")/contrib/browser/luneo.json
tmp=$(mktemp); trap 'rm -f "$tmp"' EXIT
sed "s|file:///usr/share/luneo/browser/|file://$home/.local/share/luneo/browser/|" "$src" > "$tmp"
for f in "${files[@]}"; do install -Dm644 -o root -g root "$tmp" "$f"; echo "installed $f"; done
