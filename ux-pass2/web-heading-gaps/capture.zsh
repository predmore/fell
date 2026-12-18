#!/bin/zsh
# Usage: capture.zsh OUTDIR   (run from the checkout to capture, already built)
set -euo pipefail
out=$1
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }
shot() { sleep 3; fd shot "$out/$1.png" >/dev/null; }

fd theme tokyo-night
# The fixture preview: native first, `w` for the web view.
for size in 1440x900 760x900; do
  fd size $size
  w=${size%x*}
  fd stop >/dev/null || true
  sleep 1
  fd run --fixture native-wrapping-headings --theme dark >/dev/null
  sleep 4
  shot $w-native
  k w; sleep 3
  shot $w-web
done
fd stop >/dev/null || true
# The Silt & Spindle newsletter keeps its own colours and margins.
fd size 1440x900
fd demo >/dev/null
sleep 4
k /; k Silt; k -k Return; sleep 1; k -M alt l -m alt; sleep 4
shot 1440-newsletter
fd size 760x900
sleep 4
shot 760-newsletter
fd size 1440x900
