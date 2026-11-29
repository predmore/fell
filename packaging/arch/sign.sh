#!/usr/bin/env bash
# Write and check a detached binary signature, FILE.sig, for each FILE:
#
#   packaging/arch/sign.sh FINGERPRINT FILE...
#
# The secret key must already be in gpg's keyring (GNUPGHOME). pacman reads
# binary .sig files, for packages and for the repository database.
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "usage: $0 FINGERPRINT FILE..." >&2
  exit 2
fi
key=$1
shift
for file in "$@"; do
  gpg --batch --yes --no-armor --local-user "$key" --detach-sign --output "$file.sig" "$file"
  status=$(gpg --batch --status-fd 1 --verify "$file.sig" "$file" 2>/dev/null)
  # VALIDSIG names the signing key and, last, its primary key.
  if ! grep '^\[GNUPG:\] VALIDSIG ' <<<"$status" | grep -qw -- "$key"; then
    echo "$file.sig is not a good signature by $key" >&2
    exit 1
  fi
done
