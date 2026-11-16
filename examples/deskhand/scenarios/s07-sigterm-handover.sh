#!/bin/bash
# S7: SIGTERM (a deploy) during a run, twice in one long run, then once during a step that is
# longer than shutdown_timeout. Scripted model; shutdown_timeout 10 s.
#
# Expected (operations.md "내릴 때", api.md shutdown_timeout):
# - SIGTERM: the process waits for the running step (a tool that takes 6 s) to be saved, lets
#   go of the run, and the other process carries it on at once (no 15 s lease wait);
# - nothing runs twice; failed_attempts stays 0 ("shutdown에서 넘긴 것은 세지 않는다");
# - a step longer than shutdown_timeout: at the deadline the tool is told to stop; slow_export
#   does not listen, so its call becomes `unknown` and the other process tells the model so;
# - the run finishes.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
export DESKHAND_SHUTDOWN_SECS=10
start_pair --scripted || exit 1
fail=0
T=$(new_thread s7)
say "thread $T"
cli --base "$A,$B" send "$T" carol --reconnect 10 "@ops
#script ops
call slow_report {\"seconds\": 6}
call slow_report {\"seconds\": 6}
call slow_report {\"seconds\": 6}
call slow_export {\"seconds\": 25}
text All four steps are done." >"$VAR/s7-send.out" 2>&1 &
sender=$!

restart() { DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$1" "$([ "$1" = desk-a ] && echo 18081 || echo 18082)" --scripted; }
other_base() { [ "$1" = desk-a ] && echo "$B" || echo "$A"; }

term_during_step() { # term_during_step N KIND: wait for the N-th effect of KIND, then SIGTERM the owner
  wait_until 60 "[ \$(effects '$T' | awk -F'\t' '\$1==\"$2\"' | wc -l) -ge $1 ]" >/dev/null || { echo "step $1 never started"; fail=1; return; }
  local owner; owner=$(run_field "$A" "$T" owner 2>/dev/null); [ -z "$owner" ] || [ "$owner" = None ] && owner=$(run_field "$B" "$T" owner)
  local ob; ob=$(other_base "$owner")
  local t0; t0=$(now)
  echo "step $1 ($2) is running on $owner: SIGTERM"
  stop_server "$owner" TERM
  echo "  $owner exited $(python3 -c "print(round($(now)-$t0,1))")s after SIGTERM"
  local took; took=$(wait_until 40 "[ \"\$(run_field $ob $T owner)\" != \"$owner\" ] && [ \"\$(run_field $ob $T owner)\" != None ]")
  echo "  the other process holds the run ${took}s after $owner exited (owner now $(run_field $ob $T owner), attempt $(run_field $ob $T attempt), failed_attempts $(run_field $ob $T failed_attempts))"
  grep -E "shutdown|let go|WARN|ERROR" "$VAR/$owner.log" | tail -5 | sed 's/^/  log: /'
  restart "$owner"
}

term_during_step 1 report-start
term_during_step 2 report-start
term_during_step 1 export-start
wait_until 90 "[ \"\$(run_field $A $T status)\" = succeeded ] || [ \"\$(run_field $A $T status)\" = failed ]" >/dev/null
wait $sender
echo "-- runs"; jruns "$A" "$T"
echo "-- calls (key name status retries allowed_by error)"; calls "$T"
echo "-- effects"; effects "$T"
echo "-- the screen (without deltas)"
grep -v -E 'TOOL_CALL_ARGS|TEXT_MESSAGE_CONTENT' "$VAR/s7-send.out"
starts=$(effects "$T" | awk -F'\t' '$1=="report-start"' | wc -l | tr -d ' ')
dones=$(effects "$T" | awk -F'\t' '$1=="report-done"' | wc -l | tr -d ' ')
fa=$(run_field "$A" "$T" failed_attempts)
st=$(run_field "$A" "$T" status)
export_status=$(calls "$T" | awk -F'\t' '$2=="slow_export"{print $3}')
echo "report starts=$starts dones=$dones failed_attempts=$fa status=$st slow_export=$export_status"
[ "$starts" = 3 ] && [ "$dones" = 3 ] || { echo "a report step ran twice or not at all"; fail=1; }
[ "$fa" = 0 ] || { echo "a handover was counted as a failed attempt"; fail=1; }
[ "$st" = succeeded ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
