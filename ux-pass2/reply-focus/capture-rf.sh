#!/bin/bash
# Usage: BIN='$HOME/bins/fell-rf' capture-rf.sh OUTDIR [sizes...]
# Rows by position in a fresh Inbox: 12 Q1 offsite, 13 Signal Shed project
# update; every shot is checked by its reader title.
source "$(dirname "$0")/lib.sh"
out="$SF/rf/$1"; shift
mkdir -p "$out"
open_row() { k -k Escape; k -k Escape; k gg; k "${1}j"; sleep 0.5; k -k Return; sleep 3.5; }
theme=${THEME:-tokyo-night}
fell-dev theme "$theme" >/dev/null
if [[ $theme == catppuccin-latte ]]; then
  launch 1440x900
  open_row 11; k 6gg; k zo; sleep 3;  shot "$out/1440-latte-thread12-open.png"
  fell-dev theme tokyo-night >/dev/null; exit 0
fi
for dims in "$@"; do
  w=${dims%x*}
  launch "$dims"
  open_row 12;                         shot "$out/$w-project-update.png"
  open_row 11; k gg; cu_ 9;            shot "$out/$w-thread12-top.png"
  k j;  sleep 2;                       shot "$out/$w-thread12-fold.png"
  k 6gg; k zo; sleep 3;                shot "$out/$w-thread12-open.png"
done
