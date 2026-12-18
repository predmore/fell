#!/bin/zsh
# Usage: supplement.zsh OUTDIR [dates]  (run from the worktree, demo already running)
# Opened forward headers for the Apple Mail and in-reply forwards. With
# `dates`, the build carries the throwaway date patch and only the compact
# lines are captured.
set -euo pipefail
out=$1
mode=${2:-opened}
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }
shot() { sleep 2; fd shot "$out/$1.png" >/dev/null; }
home() { k -k Escape; k -k Escape; k g; k g; }
offsite() { home; k 11j; k -k Return; sleep 1; k 7gg; k zo; }
lease() { home; k 15j; k -k Return; sleep 1; }
room() { home; k /; k fits under the cap; k -k Return; sleep 1; k -M alt l -m alt; sleep 1; }
proofs() { home; k 29j; k -k Return; sleep 1; }

fd theme tokyo-night
fd size 1440x900
sleep 1
if [[ $mode == dates ]]; then
  lease; shot 1440-lease-forward-recent-date-supplement
  room; shot 1440-reading-room-unparsed-date-supplement
  proofs; shot 1440-apple-fwd-proofs-zoned-time-supplement
  offsite; shot 1440-offsite-forward-today-supplement
else
  proofs; k q; shot 1440-apple-fwd-proofs-opened
  offsite; k q; shot 1440-offsite-forward-opened
  room; k q; shot 1440-reading-room-forward-opened
fi
home
