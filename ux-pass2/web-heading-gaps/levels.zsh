#!/bin/zsh
# Usage: levels.zsh OUTDIR [sizes...]  (run from the checkout, built with levels-patch.py applied)
set -euo pipefail
out=$1; shift
if (( $# )); then sizes=($@); else sizes=(1440x900 760x900); fi
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }
shot() { sleep 3; fd shot "$out/$1.png" >/dev/null; }

fd theme tokyo-night
for size in $sizes; do
  fd stop >/dev/null || true
  fd size $size
  w=${size%x*}
  fd demo >/dev/null
  sleep 5
  # Ada's Gmail reply: an h1 inside Gmail's wrapper opens it, then h3 to h6.
  k /; k Cabin weekend; k -k Return; sleep 1; k -M alt l -m alt; sleep 1; k j; sleep 2
  shot $w-levels-native-supplement
  k w; sleep 8
  shot $w-levels-web-supplement
  # Priya's Outlook message: an h1 is the body's first element.
  k -k Escape; k -k Escape
  k /; k Two options; k -k Return; sleep 1; k -M alt l -m alt; sleep 2
  shot $w-opening-native-supplement
  k w; sleep 8
  shot $w-opening-web-supplement
done
fd stop >/dev/null || true
fd size 1440x900
