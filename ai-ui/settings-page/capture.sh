#!/bin/bash
# Capture Settings › AI evidence: capture.sh <prefix> <theme> <WxH> [profile]
set -euo pipefail
cd /Volumes/Builds/worktrees/fell/t3-026002a0-5f2606220ba58d48
export FELL_DEV_MACHINE=fell-fell-ai
E=/Users/caleb/fell-evidence/ai-settings; P=$1; PROFILE=${4:-ai-after}
fell-dev stop >/dev/null 2>&1 || true
orb -m fell-fell-ai bash -c "rm -rf \$HOME/.local/share/fell-dev/profiles/$PROFILE/{data,state,cache}"
fell-dev theme "$2" >/dev/null; fell-dev size "$3" >/dev/null
fell-dev sandbox $PROFILE --demo >/dev/null 2>&1
sleep 5; fell-dev keys -k Escape; sleep 0.5
k() { fell-dev keys "$@"; sleep 0.25; }
open_ai() { k -k space; k ,; sleep 0.6; for i in 1 2 3 4 5 6 7; do k j; done; }
open_ai; sleep 0.6
fell-dev shot $E/$P-index.png >/dev/null
k -k Return; sleep 1
fell-dev shot $E/$P-page-off.png >/dev/null
k -k Return; sleep 1
if [[ $PROFILE == ai-none ]]; then
  fell-dev shot $E/$P-enter-notice.png >/dev/null
  k a; sleep 1; fell-dev shot $E/$P-agents.png >/dev/null; exit 0
fi
fell-dev shot $E/$P-confirm-remote.png >/dev/null
k l; sleep 0.8
fell-dev shot $E/$P-confirm-local.png >/dev/null
k y; sleep 1.2
fell-dev shot $E/$P-page-on.png >/dev/null
k a; sleep 1
fell-dev shot $E/$P-agents.png >/dev/null
# Revoke Read outside the page, as a later change in Agents would, then reopen.
k -k Escape; sleep 0.5
orb -m fell-fell-ai bash -c "python3 -c \"
import sqlite3
c=sqlite3.connect('\$HOME/.local/share/fell-dev/profiles/$PROFILE/data/fell/mail.db')
c.execute(\\\"update agent_grants set can_read=0, enabled=0 where agent_id='local-llm'\\\")
c.commit()\""
open_ai; k -k Return; sleep 1.2
fell-dev shot $E/$P-page-blocked.png >/dev/null
# Ask on with the remote panel harness.
k j; k -k Return; sleep 0.8; k y; sleep 1.2
fell-dev shot $E/$P-page-on-remote.png >/dev/null
