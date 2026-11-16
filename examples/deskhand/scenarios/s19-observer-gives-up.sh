#!/bin/bash
# S19 (round 2): a failing observer is retried for observer_retry_for (here 20 s instead of
# the default 24 h) and then given up on, with one ERROR line (D8). Scripted.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
export DESKHAND_OBSERVER_RETRY_SECS=20
start_pair --scripted || exit 1
reset_flags
fail=0
T=$(new_thread s19)
t0=$(now)
cli send "$T" mia "hello" >/dev/null
row() { sql "SELECT o.attempt, IFNULL(o.abandoned_at,'-') FROM st_observer_outbox o JOIN st_runs r ON o.run_id=r.id JOIN st_threads t ON r.thread_id=t.id WHERE t.thread_key='$T' AND o.observer='audit'"; }
echo "audit row at once: $(row)"
took=$(wait_until 90 "row | awk -F'\t' '\$2!=\"-\"' | grep -q .")
echo "given up ${took}s after the run (retry window 20 s): $(row)"
echo "-- log lines about it:"; grep -h -E "ERROR|gave up|giving up|given up" "$VAR"/desk-*.log | tail -3 | cut -c1-260
[ "$took" != TIMEOUT ] || fail=1
grep -h -q "ERROR" "$VAR"/desk-*.log || { echo "no ERROR line"; fail=1; }
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
