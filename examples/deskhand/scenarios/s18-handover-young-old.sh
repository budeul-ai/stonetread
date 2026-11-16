#!/bin/bash
# S18 (round 2): how fast a run handed over at SIGTERM is taken, by a young process (started
# a second or two before) and by an old one (up for 30 s). Scripted; shutdown_timeout 10 s;
# steps of slow_report 5 s.
#
# Expected (ruling on D23): "taken at the next sweep even by a process that started seconds
# ago"; operations.md: "다른 pod가 담당 기한이 지나기를 기다리지 않고 바로 인계받는다".
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
export DESKHAND_SHUTDOWN_SECS=10
start_pair --scripted || exit 1
port_of() { [ "$1" = desk-a ] && echo 18081 || echo 18082; }
base_of() { [ "$1" = desk-a ] && echo "$A" || echo "$B"; }
other() { [ "$1" = desk-a ] && echo desk-b || echo desk-a; }
restart() { DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$1" "$(port_of "$1")" --scripted; }
T=$(new_thread s18)
cli --base "$A,$B" send "$T" lee --reconnect 20 "@ops
#script ops
repeat 18 call slow_report {\"seconds\": 5}
text Eighteen reports." >"$VAR/s18-send.out" &
s=$!
results=()
measure() { # measure LABEL TAKER_AGE: SIGTERM the holder at the start of a step, time the takeover after it exited
  local label=$1 want_age=$2
  local holder; holder=$(run_field "$A" "$T" owner)
  { [ -z "$holder" ] || [ "$holder" = None ]; } && { sleep 0.3; holder=$(run_field "$A" "$T" owner); }
  local taker; taker=$(other "$holder")
  if [ "$want_age" = young ]; then stop_server "$taker" TERM; restart "$taker"; sleep 1; fi
  if [ "$want_age" = old ]; then
    while [ $(( $(date +%s) - $(stat -f %m "$VAR/$taker.pid") )) -lt 25 ]; do sleep 1; done
  fi
  local starts; starts=$(effects "$T" | grep -c report-start)
  wait_until 30 "[ \$(effects '$T' | grep -c report-start) -gt $starts ]" >/dev/null
  local attempt; attempt=$(run_field "$A" "$T" attempt)
  local age=$(( $(date +%s) - $(stat -f %m "$VAR/$taker.pid") ))
  local t0; t0=$(now)
  stop_server "$holder" TERM
  local exited; exited=$(python3 -c "print(round($(now)-$t0,1))")
  local took; took=$(wait_until 40 "[ \"\$(run_field $(base_of "$taker") $T attempt)\" -gt $attempt ]")
  echo "$label: $holder got SIGTERM, exited after ${exited}s; $taker (up ~${age}s) held the run ${took}s after that exit"
  results+=("$label taker-age=${age}s takeover=${took}s")
  restart "$holder"
}
sleep 2
measure "young 1" young
measure "old 1" old
measure "young 2" young
measure "old 2" old
wait_until 200 "[ \"\$(run_field $A $T status)\" = succeeded ] || [ \"\$(run_field $A $T status)\" = failed ]" >/dev/null
wait $s
echo "-- run"; jruns "$A" "$T"
echo "report starts: $(effects "$T" | grep -c report-start), dones: $(effects "$T" | grep -c report-done)"
echo "-- takeover log lines (D4):"; grep -h -i -E "took over|handed|took the run|picked up|lease" "$VAR"/desk-*.log | grep -v "observer" | tail -6 | cut -c1-220
printf '%s\n' "${results[@]}"
fail=0
[ "$(run_field $A $T status)" = succeeded ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
