#!/bin/bash
# Usage: BIN='$HOME/bins/fell-pr1' record.sh before|after
# Records the paging flow and shoots the settled reader after every key;
# the shots become the frame strip (wf-recorder writes frames only on damage).
source "$(dirname "$0")/lib.sh"
out="$SF/$1"; mkdir -p "$out/frames"
fell-dev theme tokyo-night >/dev/null
launch 1440x900
k -k Escape; k gg; k 11j; sleep 0.5; k -k Return; sleep 2.5
k 6gg; k zo; sleep 3; k gg; sleep 1.5
fell-dev record -t 40 "$out/1440-paging-keys.mp4" >/dev/null 2>&1 &
rec=$!
sleep 1.5
n=0
step() { # step LABEL KEYS...
  local label=$1; shift
  fell-dev keys "$@"; sleep 1.8
  n=$((n+1)); fell-dev shot "$out/frames/$(printf %02d $n)-$label.png" >/dev/null
}
fell-dev shot "$out/frames/00-start.png" >/dev/null
step ctrl-d -M ctrl -k d -m ctrl
step ctrl-d -M ctrl -k d -m ctrl
step ctrl-d -M ctrl -k d -m ctrl
step ctrl-u -M ctrl -k u -m ctrl
step ctrl-u -M ctrl -k u -m ctrl
step G -M shift -k g -m shift
fell-dev keys 9
step 9-ctrl-d -M ctrl -k d -m ctrl
step j j
step k k
kill -INT $rec 2>/dev/null; wait "$rec"
cd "$out/frames"
rm -f c-*.png
for f in [0-9]*.png; do
  magick "$f" -crop 880x860+560+0 +repage -resize 62% -gravity NorthWest -background '#000' \
    -splice 0x28 -font "/Library/Fonts/Arial Unicode.ttf" -fill white -pointsize 20 -annotate +8+4 "${f%.png}" "c-$f"
done
magick montage c-*.png -tile 3x -geometry +5+5 -background '#444' "$out/1440-paging-keys-frames.png"
echo "$out/1440-paging-keys-frames.png"
