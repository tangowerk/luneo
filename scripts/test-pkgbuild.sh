#!/usr/bin/env bash
# Builds packaging/arch/luneo-git from this repo's committed HEAD (not GitHub) in a temp dir and
# lists the package; nothing is installed. Usage: scripts/test-pkgbuild.sh [OUTDIR]
set -euo pipefail
repo=$(realpath "$(dirname "$0")/..")
out=${1:-$(mktemp -d)}
mkdir -p "$out"
cp "$repo"/packaging/arch/luneo-git/{PKGBUILD,luneo.install} "$out/"
sed -i "s|^source=.*|source=(\"luneo::git+file://$repo\")|" "$out/PKGBUILD"
cd "$out"
if ! makepkg -f --nodeps --noconfirm >"$out/makepkg.log" 2>&1; then tail -30 "$out/makepkg.log"; exit 1; fi
pkg=$(ls -t "$out"/luneo-git-r*.pkg.tar.zst | head -1)
echo "$pkg"
tar -tf "$pkg" | grep -v '/$' | grep -v '^\.' | sort
command -v namcap >/dev/null && { namcap "$out/PKGBUILD"; namcap "$pkg"; } || true
