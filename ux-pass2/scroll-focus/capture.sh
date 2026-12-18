#!/bin/bash
# Usage: BIN='$HOME/bins/fell-main' capture.sh before|after [sizes...]
# Fresh demo profile per size. Rows by position in the fresh Inbox
# (12 Q1 offsite, 13 Signal Shed project update, 14 A letter from Alder Reach);
# every shot is checked by its reader title afterwards.
source "$(dirname "$0")/lib.sh"
out="$SF/$1"; shift
mkdir -p "$out"
open_row() { k -k Escape; k -k Escape; k gg; k "${1}j"; sleep 0.5; k -k Return; sleep 3.5; }
theme=${THEME:-tokyo-night}
fell-dev theme "$theme" >/dev/null
if [[ $theme == catppuccin-latte ]]; then
  launch 1440x900
  open_row 12; k gg; cd_;              shot "$out/1440-latte-project-update-scrolled.png"
  launch 1440x900
  open_row 11; G; cd_ 9;               shot "$out/1440-latte-thread12-bottom.png"
  fell-dev theme tokyo-night >/dev/null; exit 0
fi
for dims in "${@:-1440x900 1920x1080 760x900}"; do
  w=${dims%x*}
  launch "$dims"
  open_row 11; G; cd_ 9;               shot "$out/$w-thread12-bottom.png"
  open_row 11; k 6gg; k zo; sleep 3; cd_; shot "$out/$w-thread12-middle-scrolled.png"
  cu_;                                 shot "$out/$w-thread12-middle-back.png"
  open_row 12; k gg; cd_;              shot "$out/$w-project-update-scrolled.png"
  open_row 13; k gg; cd_;              shot "$out/$w-personal-letter-scrolled.png"
done
