#!/bin/bash
# Saved 30 % split at 1920: open the agent panel, then widen the window by
# 200 px mid-slide (slow-clock build), and record it.
set -uo pipefail
cd /Volumes/Builds/worktrees/fell/t3-a1417013-aa1f0ee5b9b2f473
export FELL_DEV_MACHINE=fell-t3-a1417013-aa1f0ee5b9b2f473
out="$HOME/Pictures/fell-dev/ux-pass2/margins/$1"; mkdir -p "$out"
k() { fell-dev keys "$@"; sleep 0.4; }
fell-dev stop >/dev/null 2>&1
fell-dev size 1720x1080; fell-dev theme tokyo-night
orb -m "$FELL_DEV_MACHINE" bash -lc '
  eval "$(fell-dev env)"; unset DISPLAY
  bin=$(ls -d $HOME/.cache/fell-target/t3-a1417013-aa1f0ee5b9b2f473-*/debug/fell | head -1)
  p=$(mktemp -d "$HOME/.local/share/fell-dev/profiles/margins-slow.XXXXXX"); mkdir -p "$p"/{config/fell,data,state,cache}
  echo "pane_split = 0.3" > "$p/config/fell/settings.toml"
  setsid --fork env FELL_SLOW_CLOCK=1 FELL_OMARCHY_THEME="$HOME/.local/state/fell-dev/omarchy/theme" \
    XDG_CONFIG_HOME="$p/config" XDG_DATA_HOME="$p/data" XDG_STATE_HOME="$p/state" XDG_CACHE_HOME="$p/cache" \
    "$bin" --demo > "$p/fell.log" 2>&1 < /dev/null'
for i in $(seq 60); do sleep 2; fell-dev shot "$out/.wait.png" >/dev/null 2>&1 && (( $(stat -f %z "$out/.wait.png") > 60000 )) && break; done
rm -f "$out/.wait.png"; sleep 3
k -k Escape; k gg; k 11; k j; sleep 0.3; k -k Return; sleep 4
fell-dev record -t 9 "$out/resize-mid-slide.mp4" >/dev/null 2>&1 &
sleep 2
fell-dev keys -k space -s 200 a -s 200 p; sleep 0.5
fell-dev size 1920x1080
wait
fell-dev stop >/dev/null 2>&1
echo "$out/resize-mid-slide.mp4"
