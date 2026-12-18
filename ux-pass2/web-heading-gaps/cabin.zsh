#!/bin/zsh
# Usage: cabin.zsh OUTDIR  (run from the checkout, built with cabin-patch.py applied)
set -euo pipefail
out=$1
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }
shot() { sleep 3; fd shot "$out/$1.png" >/dev/null; }

fd theme tokyo-night
for size in 1440x900 760x900; do
  fd stop >/dev/null || true
  fd size $size
  w=${size%x*}
  fd demo >/dev/null
  sleep 4
  # Open "Cabin weekend" from search, focus Ada's reply, show it in the web view.
  k /; k Cabin weekend; k -k Return; sleep 1; k -M alt l -m alt; sleep 1
  k j; k w; sleep 8
  shot $w-cabin-web-supplement
done
fd stop >/dev/null || true
fd size 1440x900
