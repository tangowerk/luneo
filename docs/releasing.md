# Releasing (2026-12-08)

Packages are built by GitHub Actions, never on a developer machine (no home paths in the
binaries).

- `.github/workflows/ci.yml`: every push to `main` and every pull request builds the workspace
  and runs the tests in an `archlinux:latest` container (`scripts/ci.sh test`).
- `.github/workflows/release.yml`: a pushed tag `vX.Y.Z` builds `packaging/arch/luneo` from that
  tag (`scripts/ci.sh package vX.Y.Z out`) and creates the GitHub release with the package,
  `sha256sums.txt` and `docs/release-notes/vX.Y.Z.md` as text.

## Steps
1. Bump `version` in `Cargo.toml` (workspace) and `pkgver` in `packaging/arch/luneo/PKGBUILD`
   (`pkgrel=1`), run `cargo build` so `Cargo.lock` follows.
2. Write `docs/release-notes/vX.Y.Z.md`.
3. Test the whole path locally in a container (podman), with a tag that exists only there:
   ```sh
   podman run --rm -v "$PWD:/src:ro" docker.io/library/archlinux:latest bash -c '
     pacman -Sy --noconfirm git >/dev/null && git clone -q /src /w && cd /w &&
     scripts/ci.sh test && git tag vX.Y.Z && scripts/ci.sh package vX.Y.Z /out &&
     pacman -U --noconfirm /out/luneo-X.Y.Z-1-x86_64.pkg.tar.zst && luneo --version'
   ```
4. Commit, push `main`, wait for CI to pass, then `git tag vX.Y.Z && git push origin vX.Y.Z`.
5. Check the release page: package, checksums, notes.

`scripts/ci.sh package` refuses when the tag, `Cargo.toml` and the PKGBUILD name different
versions.

## Screenshots
`docs/screenshots/` come from the guest (`scripts/wm-guest.sh`) with
`GUEST_ENV="LUNEO_GUEST_ANON=1"` (Bluetooth devices under generic names, no addresses) and
`luneo run panel.snapshot` (take three: images load late). Check every picture for real names,
SSIDs, paths and notifications before committing.
