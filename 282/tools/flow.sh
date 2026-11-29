#!/bin/bash
# Keyboard + mouse flow for the recording. Run on macOS from the worktree.
# Usage: flow.sh <divider x> [width height]
V=/Users/caleb/Pictures/fell-dev/282/tools/vptr.py
VM=fell-t3-d0c03208-e17239e3382417c2
W=${2:-1440}; H=${3:-900}
ptr() { orb -m $VM bash -lc "set -a; . \$XDG_RUNTIME_DIR/fell-dev.env; set +a; python3 -I $V $W $H $*" >/dev/null; }
k() { local args=(); for key in "$@"; do args+=(-k "$key"); done; fell-dev keys -d 120 "${args[@]}" >/dev/null; }
p() { sleep "$1"; }
ptr move $((W - 140)) $((H - 80))
p 0.6
# Space t d cycles density on the list; a toast names it.
k space t d; p 1.2
k space t d; p 1.2
k space t d; p 1.2
# Settings > Appearance > Density with h/l.
k space comma; p 0.6
k j Return; p 0.6
k j j; p 0.6
k h; p 0.9
k h; p 0.9
k l; p 0.9
k l; p 0.9
# Pane split with h/l: the divider below the card moves.
k j; p 0.6
k h; p 0.6
k h; p 0.6
k l; p 0.6
k l; p 0.8
# Click the chevrons: back twice, forward twice.
ptr move 913 370 sleep 0.4 click sleep 0.7 click sleep 0.7 move 958 370 sleep 0.4 click sleep 0.7 click
p 0.8
# Close Settings, drag the divider, then reopen to show the synced value.
k Escape; p 0.3; k Escape; p 0.6
x=$1
ptr drag $x 700 $((x + 120)) 20 0.8
p 0.6
ptr move $((W - 140)) $((H - 80))
k space comma; p 0.6
k j Return; p 0.6
k j j j; p 1.6
k Escape; p 0.3; k Escape; p 0.6
