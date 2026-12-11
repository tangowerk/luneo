#!/bin/sh
# Unlocks gnome-keyring at login through greetd's PAM stack (B-120: API keys of AI providers).
# Adds `pam_gnome_keyring.so` to /etc/pam.d/greetd (auth: takes the password, session: starts and
# unlocks the daemon). Both lines are optional: a missing module never blocks a login.
# Run as root: sudo scripts/install-keyring-pam.sh   (undo: --remove)
set -eu
f=/etc/pam.d/greetd
mod=/usr/lib/security/pam_gnome_keyring.so
[ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }
[ -f "$f" ] || { echo "$f missing (greetd not installed?)" >&2; exit 1; }
if [ "${1:-}" = "--remove" ]; then
    sed -i '/pam_gnome_keyring\.so/d' "$f"
    echo "removed pam_gnome_keyring from $f"
    exit 0
fi
[ -f "$mod" ] || { echo "gnome-keyring is not installed" >&2; exit 1; }
if grep -q pam_gnome_keyring "$f"; then
    echo "$f already unlocks gnome-keyring"
    exit 0
fi
cp -p "$f" "$f.luneo-bak-$(date +%Y%m%d-%H%M%S)"
tmp=$(mktemp)
awk '
    { print }
    /^auth[ \t]+include[ \t]+system-local-login/ { print "auth       optional     pam_gnome_keyring.so" }
' "$f" > "$tmp"
echo "session    optional     pam_gnome_keyring.so auto_start" >> "$tmp"
grep -q '^auth .*pam_gnome_keyring' "$tmp" || { rm -f "$tmp"; echo "no auth include line found in $f, nothing changed" >&2; exit 1; }
install -m644 "$tmp" "$f"
rm -f "$tmp"
echo "done: $f"
cat "$f"
