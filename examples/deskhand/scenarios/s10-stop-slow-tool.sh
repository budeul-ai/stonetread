#!/bin/bash
# S10: stop during the slow tool, then send a new message. Twice: slow_report (listens to the
# stop) and slow_export (does not). Scripted.
#
# Expected (multi-agent.md "멈추기", api.md "멈춘다"):
# - slow_report stops within the 2 s grace: its call is `cancelled`;
# - slow_export does not stop within 2 s: its call becomes `unknown`;
# - "멈춘 run이 unknown으로 남긴 호출은 그대로 끝이다": a new message does not run either call
#   again; the new run reads them as stopped / unknown.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
for tool in slow_report slow_export; do
  T=$(new_thread "s10-$tool")
  say "$tool: thread $T"
  cli send "$T" dave "@ops
#script ops
call $tool {\"seconds\": 12}
text The $tool finished." >"$VAR/s10-$tool.out" &
  sender=$!
  wait_until 20 "effects '$T' | grep -q start" >/dev/null
  t0=$(now)
  cli stop "$T" dave
  echo "stop answered after $(python3 -c "print(round($(now)-$t0,1))")s"
  wait $sender
  grep -E 'TOOL_CALL|RUN_FINISHED|RUN_ERROR|END' "$VAR/s10-$tool.out" | grep -v ARGS
  echo "-- calls"; calls "$T"
  sleep 12   # longer than the tool: did it go on in the background?
  echo "-- effects 12 s later"; effects "$T"
  cli send "$T" dave "@ops what happened with the last step?" --after 1000 >"$VAR/s10-$tool-b.out"
  grep -E 'RUN_FINISHED|TEXT_MESSAGE_CONTENT' "$VAR/s10-$tool-b.out" | tr -d '\n' | head -c 600; echo
  starts=$(effects "$T" | grep -c start)
  echo "$tool started $starts time(s)"
  [ "$starts" = 1 ] || { echo "UNEXPECTED: the stopped call ran again"; fail=1; }
  call=$(calls "$T" | awk -F'\t' -v t=$tool '$2==t{print $1}')
  for w in desk-a desk-b; do echo "model on $w read for the stopped call: $(model_saw_tool $w "$call")"; done
done
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
