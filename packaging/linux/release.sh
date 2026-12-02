#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
number='(0|[1-9][0-9]*)'
base="$number\.$number\.$number"
version_pattern="($base)(-rc(\.$number)?)?"

check_version() {
  if [[ ! $1 =~ ^$version_pattern$ ]]; then
    echo "invalid release version: $1" >&2
    exit 1
  fi
}

# pacman versions cannot contain '-'. 0.1.0-rc.1 becomes 0.1.0rc1, which
# vercmp orders before 0.1.0, as SemVer does.
pkgver() {
  local version=${1/-rc./rc}
  printf '%s\n' "${version/-rc/rc}"
}

# The Arch package file for VERSION and ARCH. pkgrel matches the PKGBUILD.
pkgfile() {
  printf 'fell-%s-1-%s.pkg.tar.zst\n' "$(pkgver "$1")" "$2"
}

case "${1:-}" in
  plan)
    tag=$2
    workspace=$(python3 - "$root/Cargo.toml" <<'PY'
import sys
import tomllib

with open(sys.argv[1], "rb") as manifest:
    print(tomllib.load(manifest)["workspace"]["package"]["version"])
PY
)
    if [[ $tag == --candidate ]]; then tag=v$workspace-rc.1; fi
    if [[ ! $tag =~ ^v$version_pattern$ ]]; then
      echo "expected vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-rc.N, got $tag" >&2
      exit 1
    fi
    if [[ $workspace != "${BASH_REMATCH[1]}" ]]; then
      echo "tag $tag does not match workspace version $workspace" >&2
      exit 1
    fi
    prerelease=false
    if [[ $tag == *-rc* ]]; then prerelease=true; fi
    printf 'version=%s\nprerelease=%s\n' "${tag#v}" "$prerelease"
    ;;
  notes-base)
    # Candidate tags must not cut changes out of the final release notes.
    git -C "$root" describe --first-parent --abbrev=0 --tags \
      --match 'v[0-9]*.[0-9]*.[0-9]*' --exclude 'v*-*' "${2:-HEAD}"
    ;;
  pkgver)
    check_version "$2"
    pkgver "$2"
    ;;
  pkgfile)
    check_version "$2"
    pkgfile "$2" "$3"
    ;;
  assemble)
    version=$2
    check_version "$version"
    cd "$3"
    assets=(
      "fell-$version-aarch64.AppImage"
      "fell-$version-aarch64-linux.tar.gz"
      "$(pkgfile "$version" aarch64)"
      "fell-$version-x86_64.AppImage"
      "fell-$version-x86_64-linux.tar.gz"
      "$(pkgfile "$version" x86_64)"
    )
    # Write the manifest only after every checksum has been calculated.
    sums=$(sha256sum "${assets[@]}")
    printf '%s\n' "$sums" > SHA256SUMS
    sha256sum -c SHA256SUMS
    ;;
  *)
    echo "usage: $0 plan TAG|--candidate | notes-base [REV] | pkgver VERSION | pkgfile VERSION ARCH | assemble VERSION ASSET_DIR" >&2
    exit 2
    ;;
esac
