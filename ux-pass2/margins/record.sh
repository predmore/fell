#!/bin/bash
# Usage: record.sh before|after [SPLIT]  — needs a build with the throwaway slow-clock patch.
# SPLIT (e.g. 0.3) saves a pane split first and records only the panel opening and closing.
set -uo pipefail
cd /Volumes/Builds/worktrees/fell/t3-a1417013-aa1f0ee5b9b2f473
export FELL_DEV_MACHINE=fell-t3-a1417013-aa1f0ee5b9b2f473
out="$HOME/Pictures/fell-dev/ux-pass2/margins/$1"
split=${2:-}
k() { fell-dev keys "$@"; sleep 0.4; }
fell-dev stop >/dev/null 2>&1
fell-dev size 1920x1080; fell-dev theme tokyo-night
orb -m "$FELL_DEV_MACHINE" bash -lc '
  eval "$(fell-dev env)"; unset DISPLAY
  bin=$(ls -d $HOME/.cache/fell-target/t3-a1417013-aa1f0ee5b9b2f473-*/debug/fell | head -1)
  p=$(mktemp -d "$HOME/.local/share/fell-dev/profiles/margins-slow.XXXXXX"); mkdir -p "$p"/{config/fell,data,state,cache}
  [ -n "'"$split"'" ] && echo "pane_split = '"$split"'" > "$p/config/fell/settings.toml"
  setsid --fork env FELL_SLOW_CLOCK=1 FELL_OMARCHY_THEME="$HOME/.local/state/fell-dev/omarchy/theme" \
    XDG_CONFIG_HOME="$p/config" XDG_DATA_HOME="$p/data" XDG_STATE_HOME="$p/state" XDG_CACHE_HOME="$p/cache" \
    "$bin" --demo > "$p/fell.log" 2>&1 < /dev/null'
for i in $(seq 60); do sleep 2; fell-dev shot "$out/.wait.png" >/dev/null 2>&1 && (( $(stat -f %z "$out/.wait.png") > 60000 )) && break; done
sleep 3
k -k Escape; k gg; k 11; k j; sleep 0.3; k -k Return; sleep 4
if [ -n "$split" ]; then
  fell-dev record -t 20 "$out/1920-split-motion.mp4" >/dev/null 2>&1 &
  sleep 2
  k -k space -s 200 a -s 200 p; sleep 7     # open the agent panel
  k -k space -s 200 a -s 200 p; sleep 7     # close it
  wait
  fell-dev stop >/dev/null 2>&1
  echo "$out/1920-split-motion.mp4"; exit 0
fi
fell-dev record -t 34 "$out/1920-motion.mp4" >/dev/null 2>&1 &
sleep 2
k -k space -s 200 t -s 200 z; sleep 7     # into reading mode
k -k space -s 200 t -s 200 z; sleep 7     # back to the split
k -k space -s 200 a -s 200 p; sleep 7     # open the agent panel
k -k space -s 200 a -s 200 p; sleep 7     # close it
wait
fell-dev stop >/dev/null 2>&1
echo "$out/1920-motion.mp4"
