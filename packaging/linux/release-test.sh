#!/usr/bin/env bash
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/packaging/linux"
cp "$here/release.sh" "$work/packaging/linux/"
cd "$work"
release=packaging/linux/release.sh

manifest() {
  printf '[workspace.package]\nversion = "%s"\n' "$1" > Cargo.toml
}

manifest 0.1.1
test "$("$release" plan v0.1.1)" = $'version=0.1.1\nprerelease=false'
if "$release" plan v0.2.0-rc.1 2>/dev/null; then
  echo "accepted a release tag for a different workspace version" >&2
  exit 1
fi
manifest 0.2.0
test "$("$release" plan v0.2.0-rc.1)" = $'version=0.2.0-rc.1\nprerelease=true'
test "$("$release" pkgfile 0.2.0-rc.1 aarch64)" = fell-0.2.0rc1-1-aarch64.pkg.tar.zst

git init --quiet --initial-branch=main
git config commit.gpgsign false
git config tag.gpgSign false
git config user.name 'Fell release test'
git config user.email 'release-test@example.invalid'
git commit --quiet --allow-empty -m 'First release'
if "$release" notes-base 2>/dev/null; then
  echo "found a stable tag in an untagged history" >&2
  exit 1
fi
git tag v0.1.0
git commit --quiet --allow-empty -m 'Release candidate'
git tag v0.2.0-rc.1
git commit --quiet --allow-empty -m 'Candidate follow-up'
test "$("$release" notes-base HEAD^)" = v0.1.0
git tag v0.2.0
git commit --quiet --allow-empty -m 'Next cycle'
test "$("$release" notes-base)" = v0.2.0
