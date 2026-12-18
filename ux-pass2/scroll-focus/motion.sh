#!/bin/bash
# Usage: BIN='$HOME/bins/fell-pr1-slow' motion.sh OUTDIR
# Slowed clock (FELL_SLOW_CLOCK=1, motion at 1/10). "A letter from Alder Reach"
# (row 14 of a fresh Inbox) at 1440 x 900. Strip A: Ctrl-d, then a line scroll
# (Down). Strip B: Ctrl-d, then wheel notches and small touchpad scrolls.
source "$(dirname "$0")/lib.sh"
out="$SF/motion/$1"; mkdir -p "$out"
M=$FELL_DEV_MACHINE
V=/Users/caleb/fell-orchestration/kinetic/vptr
run() { orb run -m $M bash -lc "eval \"\$(fell-dev env)\"; $*"; }
ptr_start() {
  run "systemctl --user stop sfvp >/dev/null 2>&1; rm -f /tmp/sf.fifo; mkfifo /tmp/sf.fifo; systemd-run --user --unit=sfvp --setenv=WAYLAND_DISPLAY=\$WAYLAND_DISPLAY --setenv=XDG_RUNTIME_DIR=\$XDG_RUNTIME_DIR bash -c 'while :; do cat /tmp/sf.fifo; done | $V 1440 900' >/dev/null 2>&1; sleep 0.7"
}
ptr() { printf "%b" "$1" > "$SF/motion/.cmds"; run "cat $SF/motion/.cmds > /tmp/sf.fifo"; }
open_row() { k -k Escape; k -k Escape; k gg; k "${1}j"; sleep 0.5; k -k Return; sleep 4; }
# grab NAME N DT: N frames of the reader's lower half, DT seconds apart, in the VM.
grab() {
  local d="$out/$1"; rm -rf "$d"; mkdir -p "$d"
  run "for i in \$(seq -w 1 $2); do grim -g '560,430 880x470' $d/f\$i.png; sleep $3; done" &
}
tile() {
  run "ffmpeg -y -v error -framerate 1 -pattern_type glob -i '$out/$1/f*.png' -vf \"drawtext=text='%{frame_num}':x=6:y=4:fontcolor=red:fontsize=18,scale=iw/2:-1,tile=${2:-4}x${3:-6}:padding=4:color=gray\" -frames:v 1 $out/$1.png"
  echo "$out/$1.png"
}
fell-dev theme tokyo-night >/dev/null
launch 1440x900 FELL_SLOW_CLOCK=1
open_row 13; k gg; sleep 3
# A: a page glides in (about 1.6 s slowed), the cover settles, then Down moves
# the reader a line and the cover fades as it goes.
grab a-page-then-line 24 0.25; sleep 1
fell-dev keys -M ctrl -k d -m ctrl; sleep 3.5
fell-dev keys -k Down; wait
tile a-page-then-line 4 6
# B: back to the top, page again, then scroll with the wheel and a touchpad.
k gg; sleep 4
fell-dev keys -M ctrl -k d -m ctrl; sleep 4
ptr_start; ptr "move 900 500\n"
grab b-page-then-wheel 24 0.25; sleep 1
ptr "wheel 1\n"; sleep 1.5
ptr "wheel 1\n"; sleep 1.5
ptr "fscroll 3\nsleep 40\nfscroll 3\nsleep 40\nfscroll 3\nsleep 40\nfstop\n"; wait
tile b-page-then-wheel 4 6
