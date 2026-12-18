#!/bin/zsh
# Usage: capture.zsh OUTDIR   (run from the worktree, demo already running)
set -euo pipefail
out=$1
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }
shot() { sleep 2; fd shot "$out/$1.png" >/dev/null; }
home() { k -k Escape; k -k Escape; k g; k g; }
offsite() { home; k 11j; k -k Return; sleep 1; k 7gg; k zo; }
lease() { home; k 15j; k -k Return; sleep 1; }
room() { home; k /; k fits under the cap; k -k Return; sleep 1; k -M alt l -m alt; sleep 1; }
chairs() { home; k 28j; k -k Return; sleep 1; }
proofs() { home; k 29j; k -k Return; sleep 1; }

fd theme tokyo-night
for size in 1440x900 1920x1080 760x900; do
  fd size $size
  sleep 1
  w=${size%x*}
  lease; shot $w-lease-forward
  k q; shot $w-lease-forward-opened
  offsite; shot $w-offsite-forward
  room; shot $w-reading-room-forward
done
fd size 1440x900
sleep 1
chairs; shot 1440-outlook-fw-chairs
proofs; shot 1440-apple-fwd-proofs
fd theme catppuccin-latte
sleep 1
lease; shot 1440-latte-lease-forward
offsite; shot 1440-latte-offsite-forward
fd theme tokyo-night
home
