# AUR packages

`luneo/`: builds the release tag named by `pkgver` (`makepkg -si` in that directory).
`luneo-git/`: builds the newest commit on GitHub. Both conflict with each other.

Before publishing: `makepkg --printsrcinfo > .SRCINFO`, check with `namcap PKGBUILD` and on the
built package, and push the directory (PKGBUILD, luneo.install, .SRCINFO) to
`ssh://aur@aur.archlinux.org/luneo.git` or `ssh://aur@aur.archlinux.org/luneo-git.git`.
For a new release: bump `version` in Cargo.toml and `pkgver` here together (`scripts/ci.sh package`
refuses a mismatch), tag, let the Release workflow build, then publish `luneo/`.

Local test build of the working tree (not GitHub): `scripts/test-pkgbuild.sh`.
