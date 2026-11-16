#!/bin/bash
# S14: archive, then delete, a thread while a run is in it (slow_report 10 s). Scripted.
#
# Expected (api.md "thread를 보관한다/지운다", server.md error table):
# - archive: no new run, message or answer (THREAD_ARCHIVED, 409); what happens to the run
#   that is running is not said: recorded here;
# - delete: "표시하고 멈춘 뒤 내용을 나눠서 지운다": the run stops; afterwards run/receive/
#   subscribe/snapshot answer THREAD_DELETED (410); a watching screen's stream ends.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
script='@ops
#script ops
call slow_report {"seconds": 10}
text Report done.'
say "archive during a run"
T=$(new_thread s14a)
cli send "$T" erin "$script" >"$VAR/s14-a.out" &
s=$!
wait_until 20 "effects '$T' | grep -q start" >/dev/null
curl -s -o /dev/null -w "archive: HTTP %{http_code}\n" -X POST "$A/threads/$T/archive"
cli send "$T" erin "another message" | head -2
wait $s
grep -E 'TOOL_CALL_RESULT|RUN_FINISHED|RUN_ERROR|END' "$VAR/s14-a.out"
jruns "$A" "$T"; effects "$T"
curl -s -o /dev/null -w "snapshot of the archived thread: HTTP %{http_code}\n" -H 'x-user: erin' "$A/threads/$T"

say "delete during a run, with a screen watching"
T=$(new_thread s14d)
cli --base "$B" watch "$T" frank --follow >"$VAR/s14-d-watch.out" 2>&1 &
w=$!
sleep 0.5
cli send "$T" erin "$script" >"$VAR/s14-d.out" &
s=$!
wait_until 20 "effects '$T' | grep -q start" >/dev/null
t0=$(now)
curl -s -o /dev/null -w "delete: HTTP %{http_code} in %{time_total}s\n" -X DELETE "$A/threads/$T"
wait $s
sleep 2
echo "-- the sender's screen:"; grep -E 'TOOL_CALL_RESULT|RUN_FINISHED|RUN_ERROR|END|BROKEN|CUT' "$VAR/s14-d.out"
echo "-- the watching screen:"; grep -E 'TOOL_CALL_RESULT|RUN_FINISHED|RUN_ERROR|END|BROKEN|CUT' "$VAR/s14-d-watch.out"
kill $w 2>/dev/null
echo "-- rows left: runs=$(sql "SELECT COUNT(*) FROM st_runs r JOIN st_threads t ON r.thread_id=t.id WHERE t.thread_key='$T'") messages=$(sql "SELECT COUNT(*) FROM st_messages m JOIN st_threads t ON m.thread_id=t.id WHERE t.thread_key='$T'") events=$(sql "SELECT COUNT(*) FROM st_events e JOIN st_threads t ON e.thread_id=t.id WHERE t.thread_key='$T'")"
effects "$T"
sleep 8; echo "-- effects 8 s later (did the tool go on?)"; effects "$T"
for path in "/threads/$T" "/threads/$T/events"; do
  curl -s -o /dev/null -w "GET $path: HTTP %{http_code}\n" -H 'x-user: erin' "$A$path"
done
code=$(cli send "$T" erin "hello again" | head -1)
echo "send to the deleted thread: $code"
echo "$code" | grep -q 410 || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
