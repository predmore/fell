#!/bin/bash
# Usage: BIN='$HOME/bins/fell-pr3' capture-dates.sh OUTDIR [sizes...]
# The offsite thread (row 12 of a fresh Inbox): oldest messages with the
# folded rows, and Nerin Pell's message open with rows above and below.
source "$(dirname "$0")/lib.sh"
out="$SF/dates/$1"; shift
mkdir -p "$out"
open_row() { k -k Escape; k -k Escape; k gg; k "${1}j"; sleep 0.5; k -k Return; sleep 3.5; }
theme=${THEME:-tokyo-night}
fell-dev theme "$theme" >/dev/null
if [[ $theme == catppuccin-latte ]]; then
  launch 1440x900
  open_row 11; k 6gg; k zo; sleep 3; shot "$out/1440-latte-thread12-middle.png"
  fell-dev theme tokyo-night >/dev/null; exit 0
fi
for dims in "${@:-1440x900 1920x1080 760x900}"; do
  w=${dims%x*}
  launch "$dims"
  open_row 11; k gg; cu_ 9;            shot "$out/$w-thread12-top.png"
  k 6gg; k zo; sleep 3;                shot "$out/$w-thread12-middle.png"
done
