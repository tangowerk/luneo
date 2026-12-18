# Arch packages

luneo is not published to the AUR: these recipes are built from this repository.

`luneo/`: builds the release tag named by `pkgver` (`makepkg -si` in that directory).
`luneo-git/`: builds the newest commit on GitHub. Both conflict with each other.

Check a build with `namcap PKGBUILD` and on the built package. For a new release: bump `version`
in Cargo.toml and `pkgver` here together (`scripts/ci.sh package` refuses a mismatch), tag, and
let the Release workflow build the package for the GitHub release.

Local test build of the working tree (not GitHub): `scripts/test-pkgbuild.sh`.
