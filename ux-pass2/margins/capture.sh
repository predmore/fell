#!/bin/bash
# Usage: capture.sh before|after [sizes...]
# A fresh demo profile per size; rows are picked by position in the fresh
# Inbox (1 Northpine ... 12 Q1 offsite, 14 Alder Reach letter, 15 Silt &
# Spindle), and every shot is checked by eye afterwards.
set -uo pipefail
cd /Volumes/Builds/worktrees/fell/t3-a1417013-aa1f0ee5b9b2f473
export FELL_DEV_MACHINE=fell-t3-a1417013-aa1f0ee5b9b2f473  # never fall back to the shared base machine
out="$HOME/Pictures/fell-dev/ux-pass2/margins/$1"; shift
mkdir -p "$out"
k() { fell-dev keys "$@"; sleep 0.4; }
fresh() {
  fell-dev size "$1"; sleep 1
  fell-dev demo 2>&1 | grep -v Finished | tail -2
  for i in $(seq 60); do
    sleep 2
    fell-dev shot $HOME/Pictures/fell-dev/ux-pass2/margins/.wait.png >/dev/null 2>&1 || continue
    (( $(stat -f %z $HOME/Pictures/fell-dev/ux-pass2/margins/.wait.png) > 60000 )) && { sleep 2; return 0; }
  done
  echo "demo never loaded at $1" >&2; return 1
}
row() { k -k Escape; k -k Escape; k gg; k "$1"; k j; sleep 0.3; k -k Return; sleep 1.5; }
shot() { sleep 0.8; fell-dev shot "$out/$1.png" >/dev/null && echo "$1"; }
offsite_top() { row 11; k 11gg; k zo; sleep 0.5; k gg; k 9 -M ctrl -k u -m ctrl; sleep 0.8; }
theme=${THEME:-tokyo-night}
fell-dev theme "$theme"
if [[ ${ONLY:-} == reading ]]; then
  fresh 1920x1080; offsite_top
  k -k space -s 200 t -s 200 z; sleep 1.5; shot 1920-thread12-reading; exit 0
fi
if [[ $theme == catppuccin-latte ]]; then
  fresh 1440x900; offsite_top; shot 1440-latte-thread12-top
  fell-dev theme tokyo-night; exit 0
fi
for dims in "${@:-1440x900 1920x1080 760x900}"; do
  w=${dims%x*}
  fresh "$dims"
  offsite_top;          shot "$w-thread12-top"
  k 6gg; k zo;          shot "$w-thread12-middle"
  row 13;               shot "$w-personal-letter"
  row 14; sleep 3;      shot "$w-newsletter"
  if [[ $w == 1920 ]]; then
    fresh "$dims"; offsite_top
    k -k space -s 200 a -s 200 p; sleep 1.5; shot 1920-thread12-agent-panel
    fresh "$dims"; offsite_top
    k -k space -s 200 t -s 200 z; sleep 1.5; shot 1920-thread12-reading
  fi
done
