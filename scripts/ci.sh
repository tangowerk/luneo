#!/usr/bin/env bash
# CI inside an Arch Linux container (GitHub Actions `container: archlinux:latest`, or locally:
#   podman run --rm -v "$PWD:/src:ro" archlinux:latest bash -c 'git clone /src /w && cd /w && scripts/ci.sh test'
# ). Runs as root.
#   scripts/ci.sh test              build the workspace and run the tests
#   scripts/ci.sh package vX.Y.Z D  build the release package of tag vX.Y.Z (packaging/arch/luneo)
#                                   from this checkout into directory D, with its sha256 sums
set -euo pipefail
cd "$(dirname "$0")/.."

deps=(base-devel git rust shaderc clang pkgconf dbus libpipewire libxkbcommon openssl pam
      systemd-libs opus vulkan-icd-loader adwaita-fonts ttf-jetbrains-mono-nerd
      # luneo-wm (smithay: DRM/GBM, libinput, libseat, system libwayland, EGL/GLES).
      seatd libinput libdrm mesa wayland pixman
      # Frame audit on the headless backend (B-197).
      foot jq)
pacman -Syu --noconfirm --needed "${deps[@]}" >/dev/null
git config --system --add safe.directory '*'

case "${1:-}" in
test)
  cargo build --release --workspace --locked
  cargo test --release --workspace --locked
  # No guest-only test password path in a release luneo-lock (W6).
  scripts/check-lock-release.sh target/release/luneo-lock target/release/luneo-wm
  # No guest-only switch that opens capture, clipboard, lock or virtual input to every client.
  scripts/check-test-switches-release.sh target/release/luneo-wm target/release/luneod
  # Every layout change shows in one frame (B-195/B-197): luneo-wm headless, software rendering.
  LUNEO_WM_HEADLESS_SOFTWARE=1 scripts/frame-audit-ci.sh target/release/luneo-wm
  ;;
package)
  tag=${2:?tag like v0.1.0}
  out=$(realpath -m "${3:?output directory}")
  ver=${tag#v}
  cargo_ver=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
  pkg_ver=$(sed -n 's/^pkgver=//p' packaging/arch/luneo/PKGBUILD)
  if [[ $ver != "$cargo_ver" || $ver != "$pkg_ver" ]]; then
    echo "tag $tag, Cargo.toml $cargo_ver and PKGBUILD $pkg_ver differ" >&2
    exit 1
  fi
  git rev-parse -q --verify "refs/tags/$tag" >/dev/null || { echo "no tag $tag in this checkout" >&2; exit 1; }
  id builder >/dev/null 2>&1 || useradd -m builder
  work=/home/builder/pkg
  rm -rf "$work" && mkdir -p "$work" "$out"
  cp packaging/arch/luneo/{PKGBUILD,luneo.install} "$work/"
  # The recipe fetches the tag from GitHub; here it comes from this checkout.
  sed -i "s|^source=.*|source=(\"luneo::git+file://$PWD#tag=$tag\")|" "$work/PKGBUILD"
  chown -R builder: "$work"
  su builder -c "cd $work && makepkg --nodeps --noconfirm" >"$out/makepkg.log" 2>&1 || { tail -40 "$out/makepkg.log"; exit 1; }
  find "$work" -maxdepth 1 -name "luneo-$ver-*.pkg.tar.zst" ! -name '*-debug-*' -exec cp {} "$out/" \;
  (cd "$out" && sha256sum ./*.pkg.tar.zst > sha256sums.txt && cat sha256sums.txt)
  ;;
*)
  sed -n '2,8p' "$0"
  exit 2
  ;;
esac
