#!/bin/bash
# S15: (a) the failing observer (audit always fails); (b) a tool that panics, over HTTP;
# (c) the app's gate never returns, then a stop. Scripted.
#
# Expected:
# a. until_idle is not held by a failing observer ("실패한 시도도 친다"); the observer is
#    retried with growing delays; the pages do not say whether it is ever given up on;
# b. the model is told the tool failed; the run goes on (not documented, see D5);
# c. the run waits in the gate; the stop ends it (the pages do not say what a stop does to a
#    hung gate).
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
reset_flags
fail=0
say "a. audit fails"
T=$(new_thread s15a)
t0=$(now)
cli send "$T" gina "hello" >/dev/null
echo "the response stream ended $(python3 -c "print(round($(now)-$t0,1))")s after the request"
sleep 3
sql "SELECT o.observer, o.attempt, IFNULL(o.abandoned_at,'-'), LEFT(o.last_error,90) FROM st_observer_outbox o JOIN st_runs r ON o.run_id=r.id JOIN st_threads t ON r.thread_id=t.id WHERE t.thread_key='$T'"
echo "oldest audit rows of earlier runs:"; sql "SELECT observer, attempt, IFNULL(abandoned_at,'-'), next_attempt_at FROM st_observer_outbox WHERE observer='audit' ORDER BY attempt DESC LIMIT 3"

say "b. a tool panics"
T=$(new_thread s15b)
cli send "$T" gina "@ops
#script ops
call run_diagnostics {}
text Diagnostics are done." >"$VAR/s15-b.out"
grep -E 'TOOL_CALL_RESULT|RUN_FINISHED|RUN_ERROR' "$VAR/s15-b.out"
calls "$T"; jruns "$A" "$T"
grep -h -A2 "panicked" "$VAR"/desk-*.log | tail -4

say "c. the gate hangs; then a stop"
T=$(new_thread s15c)
flag gate_hang 1
cli send "$T" gina "@ops
#script ops
call lookup_order {\"order_id\":\"A-1001\"}
text Looked up." >"$VAR/s15-c.out" &
s=$!
sleep 4
echo "after 4 s:"; jruns "$A" "$T"; calls "$T"
t0=$(now)
cli stop "$T" gina
wait_until 30 "[ \"\$(run_field $A $T status)\" = cancelled ]" >/dev/null
echo "run status $(python3 -c "print(round($(now)-$t0,1))")s after the stop: $(run_field $A $T status)"
wait $s
grep -E 'TOOL_CALL|RUN_FINISHED|RUN_ERROR|END' "$VAR/s15-c.out" | grep -v ARGS
calls "$T"
[ "$(run_field $A $T status)" = cancelled ] || { echo "UNEXPECTED: the stop did not end the run stuck in the gate"; fail=1; }
unflag gate_hang
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
