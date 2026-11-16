#!/bin/bash
# S20 (round 3): ten SIGTERM handovers in one run, measuring each takeover; a lease renewal
# must not undo a release ("A lease renewal can no longer undo a release"). Scripted;
# shutdown_timeout 10 s; steps of slow_report 3 s.
#
# Expected: every handover is taken at the next sweep (seconds), none waits for the 15 s
# lease; each step runs once; failed_attempts stays 0.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
export DESKHAND_SHUTDOWN_SECS=10
start_pair --scripted || exit 1
reset_flags
flag ops_max_steps 40   # 30 tool steps and the answer
N=${S20_N:-10}
port_of() { [ "$1" = desk-a ] && echo 18081 || echo 18082; }
base_of() { [ "$1" = desk-a ] && echo "$A" || echo "$B"; }
other() { [ "$1" = desk-a ] && echo desk-b || echo desk-a; }
restart() { DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$1" "$(port_of "$1")" --scripted; }
T=$(new_thread s20)
cli --base "$A,$B" send "$T" ray --reconnect 40 "@ops
#script ops
repeat 30 call slow_report {\"seconds\": 3}
text Thirty reports." >"$VAR/s20-send.out" &
s=$!
times=()
fail=0
for i in $(seq 1 "$N"); do
  starts=$(effects "$T" | grep -c report-start)
  wait_until 30 "[ \$(effects '$T' | grep -c report-start) -gt $starts ]" >/dev/null || { echo "no new step"; fail=1; break; }
  holder=$(run_field "$A" "$T" owner 2>/dev/null); { [ -z "$holder" ] || [ "$holder" = None ]; } && holder=$(run_field "$B" "$T" owner)
  { [ -z "$holder" ] || [ "$holder" = None ]; } && { echo "handover $i: no holder seen"; continue; }
  taker=$(other "$holder")
  age=$(( $(date +%s) - $(stat -f %m "$VAR/$taker.pid") ))
  attempt=$(run_field "$(base_of "$taker")" "$T" attempt)
  stop_server "$holder" TERM
  took=$(wait_until 40 "[ \"\$(run_field $(base_of "$taker") $T attempt)\" -gt $attempt ]")
  echo "handover $i: $holder -> $taker (up ${age}s): taken ${took}s after the exit"
  times+=("$took")
  [ "$took" = TIMEOUT ] && fail=1
  restart "$holder"
done
wait_until 200 "[ \"\$(run_field $A $T status)\" = succeeded ] || [ \"\$(run_field $A $T status)\" = failed ]" >/dev/null
wait $s
jruns "$A" "$T"
starts=$(effects "$T" | grep -c report-start); dones=$(effects "$T" | grep -c report-done)
echo "report starts: $starts, dones: $dones"
printf '%s\n' "${times[@]}" | python3 -c "import sys; v=[float(x) for x in sys.stdin if x.strip() and x.strip()!='TIMEOUT']; print(f'takeovers: {len(v)}; median {sorted(v)[len(v)//2]:.1f}s; slowest {max(v):.1f}s; all {v}') if v else print('no takeover measured')"
[ "$(run_field $A $T status)" = succeeded ] && [ "$(run_field $A $T failed_attempts)" = 0 ] || fail=1
[ "$starts" = 30 ] && [ "$dones" = 30 ] || { echo "a step ran twice or not at all"; fail=1; }
unflag ops_max_steps
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
