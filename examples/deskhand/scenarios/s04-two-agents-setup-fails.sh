#!/bin/bash
# S4: two agents answering in one thread; then an agent whose setup fails while an answer for
# it is unread (an approval answered, its continuing run queued). Scripted.
#
# Expected (multi-agent.md, api.md AGENT_SETUP_FAILED):
# - "@support @ops": support answers first, ops starts only after support succeeds and reads
#   support's answer as "[Support] ...";
# - the continuing run of ops fails at start with AGENT_SETUP_FAILED (the screen sees
#   RUN_ERROR); what becomes of the approved call is not said: recorded here. The answer
#   should not be lost silently: either the call runs once the agent works again, or the
#   person/model is told.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
: >"$VAR/model-requests-desk-a.jsonl"; : >"$VAR/model-requests-desk-b.jsonl"   # this scenario reads them
start_pair --scripted || exit 1
reset_flags
fail=0
T=$(new_thread s4)
say "two agents in one message (thread $T)"
cli send "$T" ivy "@support @ops
#script support
text Support here: A-1002 is still processing, ops will take it from here.
#script ops
call lookup_order {\"order_id\":\"A-1002\"}
text Ops here: I looked at A-1002." >"$VAR/s4-a.out"
grep -E 'RUN_STARTED|RUN_FINISHED|TOOL_CALL_START' "$VAR/s4-a.out"
call=$(calls "$T" | awk -F'\t' '$2=="lookup_order"{print $1}')
[ -n "$call" ] || { echo "ops did not run lookup_order"; fail=1; }
grep -h '"Support here' "$VAR"/model-requests-desk-*.jsonl | python3 -c '
import json,sys
for l in sys.stdin:
    r=json.loads(l)
    if "Your agent id is ops" in r["messages"][0]["content"]:
        print("ops saw:", [m["content"][:70] for m in r["messages"] if m["role"]=="user" and "Support here" in m["content"]][:1]); break'

for broken in ops_broken notices_broken; do
  say "$broken: the continuing run of ops fails at start while the approval's answer is unread"
  T=$(new_thread "s4-$broken")
  cli send "$T" alice "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":150,\"reason\":\"lid\"}
text Refund done." >"$VAR/s4-$broken-1.out"
  Q=$(first_interrupt <"$VAR/s4-$broken-1.out")
  cli send "$T" alice "@support
#script support
slowtext 250 Let me write a longer answer about delivery times while ops waits for your approval of the refund." --after 1000 >"$VAR/s4-$broken-2.out" &
  s=$!
  sleep 1
  cli answer "$T" alice "$Q" once
  flag "$broken" 1
  wait $s
  wait_until 20 "jruns $A $T | grep -q '\"status\": \"failed\"'" >/dev/null
  sleep 1
  cli watch "$T" alice --after 0 | grep -E 'RUN_ERROR|RUN_FINISHED' | tail -3
  echo "-- runs"; jruns "$A" "$T"
  echo "-- calls"; calls "$T"
  echo "-- questions"; questions "$T"
  unflag "$broken"
  say "$broken off again: alice writes to ops"
  cli send "$T" alice "@ops are you there?" --after 1000 >"$VAR/s4-$broken-3.out"
  grep -E 'TOOL_CALL_START|TOOL_CALL_RESULT|RUN_FINISHED|RUN_ERROR' "$VAR/s4-$broken-3.out"
  calls "$T"
  echo "refunds that ran: $(effects "$T" | grep -c refund)"
  # D10: the approved refund must run once the agent works again (or be closed and told).
  st=$(calls "$T" | awk -F'\t' '$2=="refund_order"{print $3}')
  if [ "$st" = approved ] && [ "$(effects "$T" | grep -c refund)" = 0 ]; then
    echo "FRAMEWORK (D10): the approved call stays 'approved' and never runs; the model read: $(grep -h -o 'Not run: this call was approved[^"]*' "$VAR"/model-requests-desk-*.jsonl | head -1)"
    fail=1
  fi
done
leak_check || fail=1
stop_all; reset_flags
[ $fail = 0 ] && result PASS || result FAIL
