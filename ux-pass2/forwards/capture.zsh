#!/bin/zsh
# Usage: capture.zsh OUTDIR   (demo already running, Inbox at top)
set -euo pipefail
out=$1
mkdir -p "$out"
k() { fell-dev keys "$@"; sleep 1.2; }
shot() { sleep 2; fell-dev shot "$out/$1.png" >/dev/null; }
home() { k -k Escape; k -k Escape; k g; k g; }
forward() { home; k 11j; k -k Return; sleep 1; k 7gg; k zo; }
lease() { home; k 15j; k -k Return; sleep 1; }
above() { home; k /; k fits under the cap; k -k Return; sleep 1; k -M alt l -m alt; sleep 1; }

fell-dev theme tokyo-night
for size in 1440x900 1920x1080 760x900; do
  fell-dev size $size
  sleep 1
  w=${size%x*}
  forward; shot $w-thread12-forward
  lease; shot $w-lease-forward
  if [[ -n ${HISTORY:-} ]]; then above; shot $w-history-above-forward; fi
done
fell-dev theme catppuccin-latte
fell-dev size 1440x900
sleep 1
forward; shot 1440-latte-thread12-forward
lease; shot 1440-latte-lease-forward
fell-dev theme tokyo-night
home
