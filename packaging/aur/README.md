# AUR packages

`luneo-git/`: builds the newest commit on GitHub (`makepkg -si` in that directory). A release
package (`luneo`, from a tagged tarball) follows once there is a first tag.

Before publishing: `makepkg --printsrcinfo > .SRCINFO`, check with `namcap PKGBUILD` and on the
built package, and push the directory to `ssh://aur@aur.archlinux.org/luneo-git.git`.

Local test build of the working tree (not GitHub): `scripts/test-pkgbuild.sh`.
