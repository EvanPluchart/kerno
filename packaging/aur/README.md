# AUR package `kerno-bin`

`PKGBUILD` installs the release tarball of each architecture (`x86_64`, `aarch64`) under `/usr`: the binary,
the desktop entry, the icons, and the licences under `/usr/share/licenses/kerno-bin`. Its dependencies are the
`Depends` of the release's `.deb`, by their Arch names. The official Arch repositories are x86_64 only;
`aarch64` is for Arch Linux ARM; test it there before relying on the same package names.

`.SRCINFO` was written by hand to match `PKGBUILD` field for field: `makepkg` was not available where it was
written. Regenerate it on an Arch machine before the first push (below). The AUR reads its metadata from
`.SRCINFO` alone, so a stale one shows the wrong version or dependencies on the package page.

Kerno's own updater leaves this install alone: `/usr/bin` is not writable by the user, so when a release is out
Kerno opens the release page, and the update comes through the AUR. `KERNO_NO_UPDATE_CHECK=1` or Settings ▸
Updates turns the check off.

## Publish it once

1. Put your e-mail on the first line of `PKGBUILD` (`# Maintainer: Evan Pluchart <address>`): the AUR
   convention, which `namcap` checks. The repository holds no address, so the template has none.
2. Create an account on <https://aur.archlinux.org> and add your SSH public key to it (My Account ▸ SSH Public
   Key).
3. Point SSH at the AUR in `~/.ssh/config`:

   ```
   Host aur.archlinux.org
     IdentityFile ~/.ssh/aur
     User aur
   ```

4. Clone the empty package repository (cloning a name that does not exist yet creates it on the first push),
   copy the files in and regenerate `.SRCINFO`:

   ```sh
   git clone ssh://aur@aur.archlinux.org/kerno-bin.git
   cd kerno-bin
   cp <kerno>/packaging/aur/PKGBUILD .
   makepkg --printsrcinfo > .SRCINFO
   ```

5. Test it on an Arch machine (or a clean `archlinux` container): `makepkg -si` downloads the tarball, checks
   its SHA-256, builds the package and installs it. Start `kerno`, then check the package with
   `namcap PKGBUILD` and `namcap kerno-bin-*.pkg.tar.zst`.
6. Push:

   ```sh
   git add PKGBUILD .SRCINFO
   git commit -m "kerno-bin 2026.11.7-1"
   git push origin master
   ```

The page `https://aur.archlinux.org/packages/kerno-bin` appears at once; users install it with an AUR helper
(`yay -S kerno-bin`, `paru -S kerno-bin`) or by hand with `makepkg -si`.

## Bump it at each release

In the AUR clone, with the new version in `v`:

```sh
v=2026.11.7; sed -i -e "s/^pkgver=.*/pkgver=$v/" -e "s/^pkgrel=.*/pkgrel=1/" PKGBUILD
updpkgsums && makepkg --printsrcinfo > .SRCINFO && makepkg -si
```

`updpkgsums` (package `pacman-contrib`) downloads both tarballs and writes their checksums. Compare them with
the release's `SHA256SUMS` before you commit, then commit (`kerno-bin <v>-1`) and push. A change to the
`PKGBUILD` alone, with the same version, raises `pkgrel` instead. Copy the result back to `packaging/aur/` in
this repository.
