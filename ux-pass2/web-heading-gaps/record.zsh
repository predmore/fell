#!/bin/zsh
# Usage: record.zsh OUTDIR  (run from the checkout, built with levels-patch.py applied)
# Records "Venue for the launch" at 1440 x 900 as `w` switches Priya's first
# message from the native reader to the web view, then extracts every frame.
set -euo pipefail
out=$1
mkdir -p "$out"
: ${FELL_DEV_MACHINE:?pin FELL_DEV_MACHINE}
fd() { local i; for i in 1 2 3 4; do fell-dev "$@" && return 0; sleep 3; done; return 1; }
k() { fd keys "$@"; sleep 1.2; }

fd theme tokyo-night
fd stop >/dev/null || true
fd size 1440x900
fd demo >/dev/null
sleep 5
k /; k Two options; k -k Return; sleep 1; k -M alt l -m alt; sleep 3
video="$out/1440-web-load-supplement.mp4"
rm -f "$video"
fell-dev record -t 6 "$video" >/dev/null 2>&1 &
recorder=$!
sleep 1.5
fd keys w
wait $recorder || true
fd stop >/dev/null || true
frames="$out/web-load-frames"
rm -rf "$frames"
mkdir -p "$frames"
orb -m "$FELL_DEV_MACHINE" bash -lc "ffmpeg -loglevel error -i '$video' -vsync 0 -frame_pts 1 '$frames/%06d.bmp' && ffprobe -loglevel error -select_streams v -show_entries frame=pts_time -of csv=p=0 '$video' > '$frames/times.txt'"
ls "$frames" | wc -l
