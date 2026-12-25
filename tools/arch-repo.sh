#!/usr/bin/env bash
# arch-repo.sh <nyxov_X_amd64.deb> <output folder>: the pacman repository of a release.
# Makes nyxov-X-1-x86_64.pkg.tar.zst out of the tested .deb (its own FFmpeg in
# /usr/lib/nyxov, so a new FFmpeg of Arch breaks nothing) and the database
# nyxov.db. Both are files of the GitHub release, and pacman reads them from
# releases/latest/download. Needs makepkg, repo-add and bsdtar; not as root.
set -euo pipefail
deb=$(realpath "$1"); out=$(realpath "$2"); root=$(cd "$(dirname "$0")/.." && pwd)
ver=$(basename "$deb" | sed -E 's/^nyxov_(.*)_amd64\.deb$/\1/')
[ "$ver" != "$(basename "$deb")" ] || { echo "not a nyxov .deb: $deb"; exit 1; }
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT; cd "$work"
cp "$deb" nyxov.deb
# The same dependencies as the source package, without FFmpeg.
deps=$(sed -n '/^depends=(/,/)/p' "$root/packaging/linux/aur/nyxov/PKGBUILD" | sed "s/'ffmpeg[^']*' //")
opt=$(sed -n '/^optdepends=(/,/)/p' "$root/packaging/linux/aur/nyxov/PKGBUILD")
desc=$(sed -n '/^pkgdesc=/p' "$root/packaging/linux/aur/nyxov/PKGBUILD")
cat > PKGBUILD <<P
pkgname=nyxov
pkgver=${ver//-/_}
pkgrel=1
$desc
arch=('x86_64')
url='https://github.com/spizganed/nyxov'
license=('MIT' 'GPL-3.0-or-later')
$deps
$opt
conflicts=('nyxov-git')
options=('!strip' '!debug')
source=('nyxov.deb')
noextract=('nyxov.deb')
sha256sums=('$(sha256sum nyxov.deb | cut -d' ' -f1)')
package() {
  bsdtar -xOf nyxov.deb 'data.tar*' | bsdtar -xpf - -C "\$pkgdir"
  chmod -R u=rwX,go=rX "\$pkgdir"
  install -d "\$pkgdir/usr/share/licenses/nyxov"
  mv "\$pkgdir"/usr/share/doc/nyxov/* "\$pkgdir/usr/share/licenses/nyxov/"
  rm -r "\$pkgdir/usr/share/doc"
}
P
PKGDEST=$out PKGEXT=.pkg.tar.zst CARCH=x86_64 makepkg -f --nodeps
cd "$out"
repo-add -q nyxov.db.tar.gz "nyxov-${ver//-/_}-1-x86_64.pkg.tar.zst"
# A GitHub release has no links: real files under the names that pacman asks for.
for n in db files; do rm -f "nyxov.$n"; mv "nyxov.$n.tar.gz" "nyxov.$n"; done
rm -f nyxov.*.old; ls -l nyxov.db nyxov.files nyxov-*.pkg.tar.zst
