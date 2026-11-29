#!/usr/bin/env bash
# Build the Arch package from a release tarball:
#
#   packaging/arch/package.sh dist/fell-0.1.0-aarch64-linux.tar.gz dist
#
# writes dist/fell-0.1.0-1-aarch64.pkg.tar.zst, unsigned. Run it as root on
# Arch (CI uses a clean container on the package's architecture). makepkg runs
# as an unprivileged build user. FELL_PKGVER overrides the version, which the
# release checks use to build an older package to upgrade from.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
if [[ $# -ne 2 ]]; then
  echo "usage: $0 TARBALL OUT_DIR" >&2
  exit 2
fi
tarball=$(realpath "$1")
mkdir -p "$2"
out=$(realpath "$2")
arch=$(uname -m)

name=$(basename "$tarball" -linux.tar.gz)
version=${name#fell-}
version=${version%-"$arch"}
if [[ $name != "fell-$version-$arch" ]]; then
  echo "expected fell-VERSION-$arch-linux.tar.gz, got $(basename "$tarball")" >&2
  exit 1
fi
pkgver=${FELL_PKGVER:-$("$root/packaging/linux/release.sh" pkgver "$version")}
pkgfile=fell-$pkgver-1-$arch.pkg.tar.zst

pacman -S --needed --noconfirm --noprogressbar --disable-sandbox-filesystem fakeroot >/dev/null
id builder >/dev/null 2>&1 || useradd --create-home --shell /bin/bash builder

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -C "$work" -xzf "$tarball"
staged=$work/$name-linux
for file in fell fell-mcp dev.predmore.fell.desktop dev.predmore.fell.compose.desktop dev.predmore.fell.png LICENSE; do
  if [[ ! -f $staged/$file ]]; then
    echo "$(basename "$tarball") is missing $file" >&2
    exit 1
  fi
done
build=$work/build
mkdir "$build"
cp "$staged"/{fell,fell-mcp,dev.predmore.fell.desktop,dev.predmore.fell.compose.desktop,dev.predmore.fell.png,LICENSE} "$build/"
cp "$here/PKGBUILD" "$here/fell.install" "$root/packaging/linux/dev.predmore.fell.svg" "$build/"
chown -R builder: "$work"

# The tarball's entries carry the release commit time. Use it for the
# package's build date and file times too. Arch Linux ARM's makepkg.conf
# defaults to .pkg.tar.xz, so set the extension both architectures share.
epoch=$(stat -c %Y "$staged/fell")
runuser -u builder -- env -C "$build" \
  FELL_PKGVER="$pkgver" SOURCE_DATE_EPOCH="$epoch" PKGDEST="$build/out" PKGEXT=.pkg.tar.zst \
  BUILDDIR="$build/makepkg" PACKAGER='Fell release <https://github.com/predmore/fell>' \
  makepkg --nodeps --noconfirm --noprogressbar --nocolor

pkg=$build/out/$pkgfile
if [[ ! -f $pkg ]]; then
  echo "makepkg did not write $pkgfile" >&2
  ls -l "$build/out" >&2 || true
  exit 1
fi

info=$(pacman -Qip "$pkg")
for want in "Name *: fell" "Version *: $pkgver-1" "Architecture *: $arch"; do
  if ! grep -Eq "^$want\$" <<<"$info"; then
    echo "$pkgfile: expected '$want' in its metadata" >&2
    printf '%s\n' "$info" >&2
    exit 1
  fi
done

expected_files="usr/
usr/bin/
usr/bin/fell
usr/bin/fell-mcp
usr/share/
usr/share/applications/
usr/share/applications/dev.predmore.fell.compose.desktop
usr/share/applications/dev.predmore.fell.desktop
usr/share/icons/
usr/share/icons/hicolor/
usr/share/icons/hicolor/256x256/
usr/share/icons/hicolor/256x256/apps/
usr/share/icons/hicolor/256x256/apps/dev.predmore.fell.png
usr/share/icons/hicolor/scalable/
usr/share/icons/hicolor/scalable/apps/
usr/share/icons/hicolor/scalable/apps/dev.predmore.fell.svg
usr/share/licenses/
usr/share/licenses/fell/
usr/share/licenses/fell/LICENSE"
files=$(bsdtar -tf "$pkg" | grep -v '^\.' | sort)
if [[ $files != "$expected_files" ]]; then
  echo "$pkgfile has unexpected contents:" >&2
  diff <(printf '%s\n' "$expected_files") <(printf '%s\n' "$files") >&2 || true
  exit 1
fi

# The package must carry the tarball's binaries unchanged.
for program in fell fell-mcp; do
  packaged=$(bsdtar -xOf "$pkg" "usr/bin/$program" | sha256sum)
  released=$(sha256sum <"$staged/$program")
  if [[ $packaged != "$released" ]]; then
    echo "$pkgfile: usr/bin/$program differs from the tarball's $program" >&2
    exit 1
  fi
done

cp "$pkg" "$out/$pkgfile"
chown --reference="$out" "$out/$pkgfile"
echo "$out/$pkgfile"
