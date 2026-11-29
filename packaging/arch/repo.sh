#!/usr/bin/env bash
# Build one architecture of the [fell] pacman repository:
#
#   packaging/arch/repo.sh OUT_DIR fell-0.1.0-1-x86_64.pkg.tar.zst
#
# OUT_DIR ends up with the package, its detached signature, and the repo
# database as plain files (fell.db, fell.files), ready for a static host.
# Sign each package first: repo-add copies PKG.sig into the database, and
# pacman checks that. Sign fell.db and fell.files afterwards, with sign.sh.
# Run on Arch, for repo-add. OUT_DIR must not exist yet.
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: $0 OUT_DIR PKG..." >&2
  exit 2
fi
out=$1
shift
# A new directory, so the database lists only these packages.
mkdir "$out"
for pkg in "$@"; do
  if [[ ! -f $pkg.sig ]]; then
    echo "$pkg has no detached signature; sign it before building the repository" >&2
    exit 1
  fi
  cp "$pkg" "$pkg.sig" "$out/"
done

(
  cd "$out"
  repo-add --quiet --new fell.db.tar.zst ./*.pkg.tar.zst
  # repo-add makes fell.db and fell.files symlinks. Static hosts serve
  # files, so replace the links with the archives they point at.
  for db in fell.db fell.files; do
    rm "$db"
    mv "$db.tar.zst" "$db"
  done
  rm -f ./*.old
)
ls -l "$out"
