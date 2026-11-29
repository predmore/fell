#!/usr/bin/env bash
# Sign the release's Arch packages and build the signed [fell] repository:
#
#   FELL_SIGNING_KEY="$(cat secret.asc)" packaging/arch/publish.sh ASSET_DIR SITE_DIR
#
# ASSET_DIR holds the assembled release assets. Each fell-*.pkg.tar.zst gets
# a .sig next to it, and fell.asc (the public key) is added. SITE_DIR becomes
# the static site: pacman/<arch>/ for each architecture and pacman/fell.asc.
#
# FELL_SIGNING_KEY is the armored secret key. Its fingerprint must match
# FELL_PUBLIC_KEY (default: packaging/arch/fell.asc), the key users import.
# Needs gpg and Docker; repo-add and the final pacman check run in a clean
# Arch container (ARCH_IMAGE, default archlinux:base).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
if [[ $# -ne 2 ]]; then
  echo "usage: $0 ASSET_DIR SITE_DIR" >&2
  exit 2
fi
assets=$(realpath "$1")
mkdir -p "$2"
site=$(realpath "$2")
public=$(realpath "${FELL_PUBLIC_KEY:-$here/fell.asc}")
image=${ARCH_IMAGE:-archlinux:base}
if [[ -z ${FELL_SIGNING_KEY:-} ]]; then
  echo "FELL_SIGNING_KEY is not set; it holds the armored secret key that signs packages" >&2
  exit 1
fi
if [[ ! -f $public ]]; then
  echo "missing public key $public" >&2
  exit 1
fi

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'gpgconf --kill all >/dev/null 2>&1 || true; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --import <<<"$FELL_SIGNING_KEY"
key=$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')
published=$(gpg --batch --with-colons --show-keys "$public" | awk -F: '/^fpr:/ { print $10; exit }')
if [[ -z $key || $key != "$published" ]]; then
  echo "the signing key ($key) is not the published key in $public ($published)" >&2
  exit 1
fi

shopt -s nullglob
packages=("$assets"/fell-*.pkg.tar.zst)
if [[ ${#packages[@]} -eq 0 ]]; then
  echo "no fell-*.pkg.tar.zst in $assets" >&2
  exit 1
fi
"$here/sign.sh" "$key" "${packages[@]}"
cp "$public" "$assets/fell.asc"

rm -rf "$site/pacman"
mkdir -p "$site/pacman"
cp "$public" "$site/pacman/fell.asc"
archs=()
for pkg in "${packages[@]}"; do
  pkg_arch=${pkg%.pkg.tar.zst}
  pkg_arch=${pkg_arch##*-}
  archs+=("$pkg_arch")
done

# One repository per architecture, each listing that architecture's package.
docker run --rm --volume "$here:/arch:ro" --volume "$assets:/assets:ro" --volume "$site:/site" \
  "$image" bash -euc '
    for arch in "$@"; do
      /arch/repo.sh "/site/pacman/$arch" /assets/fell-*-"$arch".pkg.tar.zst
    done
    chown -R --reference=/site /site/pacman
  ' bash "${archs[@]}"
for pkg_arch in "${archs[@]}"; do
  "$here/sign.sh" "$key" "$site/pacman/$pkg_arch/fell.db" "$site/pacman/$pkg_arch/fell.files"
done

cat >"$site/index.html" <<'EOF'
<!doctype html>
<meta charset="utf-8">
<title>Fell pacman repository</title>
<p>This is Fell's signed pacman repository. See
<a href="https://github.com/predmore/fell/tree/main/packaging/arch">the install guide</a>.</p>
EOF

# Check the result the way pacman will: trust only the published key, then
# sync each repository and download its package with signatures required.
docker run --rm --volume "$public:/fell.asc:ro" --volume "$site:/site:ro" \
  "$image" bash -euc '
    pacman-key --init >/dev/null 2>&1 || true
    pacman-key --add /fell.asc >/dev/null
    pacman-key --lsign-key "$1" >/dev/null
    shift
    for arch in "$@"; do
      root=$(mktemp -d)
      mkdir -p "$root/db" "$root/cache"
      cat >"$root/pacman.conf" <<EOF
[options]
Architecture = $arch
[fell]
SigLevel = Required DatabaseRequired
Server = file:///site/pacman/$arch
EOF
      pacman --config "$root/pacman.conf" --dbpath "$root/db" --cachedir "$root/cache" \
        --noconfirm --noprogressbar --disable-sandbox-filesystem --nodeps --nodeps -Syw fell
      ls "$root/cache"/fell-*-"$arch".pkg.tar.zst >/dev/null
      echo "[fell] $arch: database and package signatures verify"
    done
  ' bash "$key" "${archs[@]}"
