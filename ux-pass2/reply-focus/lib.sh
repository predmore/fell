#!/bin/bash
# Shared helpers: source with BIN=<path in VM> set (e.g. ~/bins/fell-main).
set -uo pipefail
cd /Volumes/Builds/worktrees/fell/t3-03120824-a1874ed73dd67cb3
export FELL_DEV_MACHINE=fell-t3-03120824-a1874ed73dd67cb3
SF=$HOME/Pictures/fell-dev/scroll-focus
k() { fell-dev keys "$@"; sleep 0.5; }
launch() { # launch SIZE [ENV...]
  orb -m "$FELL_DEV_MACHINE" bash -lc "pkill -f -e -- \"[b]ins/fell\" ; true"; sleep 1
  fell-dev size "$1"; shift; sleep 1
  orb -m "$FELL_DEV_MACHINE" bash -lc "
    eval \"\$(fell-dev env)\"; unset DISPLAY
    p=\$(mktemp -d \"\$HOME/.local/share/fell-dev/profiles/sf.XXXXXX\"); mkdir -p \"\$p\"/{config,data,state,cache}
    setsid --fork env $* FELL_OMARCHY_THEME=\"\$HOME/.local/state/fell-dev/omarchy/theme\" \
      XDG_CONFIG_HOME=\"\$p/config\" XDG_DATA_HOME=\"\$p/data\" XDG_STATE_HOME=\"\$p/state\" XDG_CACHE_HOME=\"\$p/cache\" \
      $BIN --demo > \"\$p/fell.log\" 2>&1 < /dev/null"
  for i in $(seq 60); do
    sleep 2
    fell-dev shot "$SF/.wait.png" >/dev/null 2>&1 || continue
    (( $(stat -f %z "$SF/.wait.png") > 60000 )) && { sleep 2; return 0; }
  done
  echo "demo never loaded" >&2; return 1
}
# open a thread by searching a distinctive subject phrase, then Alt-l to read it
open_subject() {
  k -k Escape; k -k Escape
  k /; k "$1"; sleep 1; k -k Return; sleep 1; k -M alt l -m alt; sleep 2
}
shot() { sleep 1; fell-dev shot "$1" >/dev/null && echo "$1"; }
row() { k -k Escape; k -k Escape; k gg; k "$1"; k j; sleep 0.3; k -k Return; sleep 2; }
G() { k -M shift g -m shift; sleep 1; }
cd_() { [[ ${1:-} ]] && k "$1"; k -M ctrl d -m ctrl; sleep 1.5; }
cu_() { [[ ${1:-} ]] && k "$1"; k -M ctrl u -m ctrl; sleep 1.5; }
