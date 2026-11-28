#!/usr/bin/env bash
# Set up an OrbStack Linux machine for Fell development on macOS and install
# the fell-dev command. Safe to run again to update the machine or the
# installed command.
#
# usage: scripts/fell-dev/setup-macos.sh [MACHINE]   (default: fell)
#   FELL_DEV_SHOTS  where screenshots and recordings go (default: ~/Pictures/fell-dev)
#   FELL_DEV_BIN    where to install fell-dev (default: ~/.local/bin)
set -euo pipefail

machine=${1:-fell}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
shots=${FELL_DEV_SHOTS:-$HOME/Pictures/fell-dev}
bin=${FELL_DEV_BIN:-$HOME/.local/bin}

[[ $(uname -s) == Darwin ]] || { echo "This script is for macOS. On Linux, see scripts/fell-dev/README.md." >&2; exit 1; }
command -v orb >/dev/null || { echo "Install OrbStack first: https://orbstack.dev" >&2; exit 1; }
# OrbStack shares /Users and /Volumes with its machines at the same paths.
shared() { [[ $1 == /Users/* || $1 == /Volumes/* ]]; }
if ! shared "$repo" || ! shared "$bin"; then
  echo "The checkout and $bin must be under /Users or /Volumes so the machine can see them." >&2
  exit 1
fi

if ! orb list -q | grep -qx "$machine"; then
  echo "==> Creating OrbStack machine '$machine' (Ubuntu 26.04)"
  orb create ubuntu:resolute "$machine"
fi
orb start "$machine" >/dev/null 2>&1 || true

orb -m "$machine" bash "$here/provision-vm.sh" "$repo" "$shots"

echo "==> Installing fell-dev to $bin"
mkdir -p "$bin" "$shots"
install -m 755 "$here/fell-dev" "$bin/fell-dev"
# The same file on the machine's PATH for interactive `orb -m $machine` shells.
orb -m "$machine" bash -lc "mkdir -p ~/.local/bin && ln -sfn '$bin/fell-dev' ~/.local/bin/fell-dev"

case ":$PATH:" in *":$bin:"*) ;; *) echo "Add $bin to your PATH." ;; esac
echo
echo "Ready. In a Fell checkout:"
echo "  fell-dev cargo test --workspace     # build and test in Linux"
echo "  fell-dev demo                       # sample inbox on the headless display"
echo "  fell-dev view                       # watch and drive it in Screen Sharing"
