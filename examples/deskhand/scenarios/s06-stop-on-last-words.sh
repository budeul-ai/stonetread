#!/bin/bash
# S6: stop during the last words of an answer that ends on an approval: the model streams a
# sentence slowly and then calls refund_order (approval) in the same response. Scripted.
#
# Expected (multi-agent.md "멈추기", api.md "멈춘다"):
# - the run ends `cancelled`; the half-written answer is kept with incomplete=true;
# - no approval stays open (either it never opened, or the stop closed it as cancelled);
# - the agent can run again in the thread, and the stopped call does not run.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
T=$(new_thread s6)
say "thread $T"
cli send "$T" alice "@ops
#script ops
say 250 I checked order A-1001 and the chipped mug qualifies for a refund, so I am now going to refund five dollars || refund_order {\"order_id\":\"A-1001\",\"amount_cents\":500,\"reason\":\"chipped\"}
text Done." >"$VAR/s6-a.out" &
sender=$!
sleep 4.3
cli stop "$T" alice
wait $sender
grep -v -E 'TEXT_MESSAGE_CONTENT' "$VAR/s6-a.out"
echo "-- text the screen got: $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s6-a.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n')"
echo "-- runs"; jruns "$A" "$T"
echo "-- calls"; calls "$T"
echo "-- questions"; questions "$T"
open=$(curl -s -H 'x-user: alice' "$A/threads/$T" | python3 -c 'import json,sys;print(len((lambda d: d.get("pendingQuestions", d.get("pending_questions", [])))(json.load(sys.stdin))))')
echo "open questions after the stop: $open"
[ "$open" = 0 ] || { echo "UNEXPECTED: an approval is still open after the stop"; fail=1; }
curl -s "$A/threads/$T/stored" | python3 -c '
import json,sys
for m in json.load(sys.stdin): print(m["seq"], m["role"], "incomplete" if m["incomplete"] else "", repr(m["content"][:90]), [c["name"] for c in m["tool_calls"]])'
say "the agent runs again in the thread"
cli send "$T" alice "@ops
#script ops
call lookup_order {\"order_id\":\"A-1001\"}
text Order looked up." --after 1000 >"$VAR/s6-b.out"
grep -E 'RUN_FINISHED|RUN_ERROR' "$VAR/s6-b.out"
grep -q 'RUN_FINISHED.*outcome=success' "$VAR/s6-b.out" || fail=1
refunds=$(effects "$T" | grep -c refund)
echo "refunds that ran: $refunds"
[ "$refunds" = 0 ] || fail=1
say "part 2: the model's answer (text and the refund call) is complete, but the screen is still getting its last words (15 chars/s)"
stop_all; start_mcp
DESKHAND_CHARS_PER_SEC=15 start_pair --scripted || exit 1
T=$(new_thread s6b)
cli send "$T" alice "@ops
#script ops
say 0 I checked order A-1001 and the chipped mug qualifies for a refund, so I am now going to refund five dollars for you. || refund_order {\"order_id\":\"A-1001\",\"amount_cents\":500,\"reason\":\"chipped\"}
text Done." >"$VAR/s6-c.out" &
sender=$!
# Stop when the screen has the first words: the model's answer (text and call) is complete by
# then, the rest of the words are still being paced out.
wait_until 20 "grep -q TEXT_MESSAGE_CONTENT '$VAR/s6-c.out'" >/dev/null && echo "the screen has the first words; the calls in the store: $(calls "$T")"
cli stop "$T" alice
echo "stopped; the questions at the stop were:"; questions "$T"
wait $sender
grep -v -E 'TEXT_MESSAGE_CONTENT' "$VAR/s6-c.out"
echo "-- text the screen got: $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s6-c.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n')"
echo "-- runs"; jruns "$A" "$T"
echo "-- calls"; calls "$T"
echo "-- questions"; questions "$T"
open=$(curl -s -H 'x-user: alice' "$A/threads/$T" | python3 -c 'import json,sys;print(len((lambda d: d.get("pendingQuestions", d.get("pending_questions", [])))(json.load(sys.stdin))))')
echo "open questions after the stop: $open"
[ "$open" = 0 ] || { echo "UNEXPECTED: an approval is still open after the stop"; fail=1; }
# D6: the stream must not end on an interrupt for a question the stop has closed.
if grep -q 'RUN_FINISHED.*outcome=interrupt' "$VAR/s6-c.out" && [ "$open" = 0 ]; then
  echo "FRAMEWORK (D6): the screen got RUN_FINISHED outcome=interrupt for a question the stop closed; run status $(run_field $A $T status)"
  fail=1
fi
curl -s "$A/threads/$T/stored" | python3 -c '
import json,sys
for m in json.load(sys.stdin):
    if m["role"]!="User": print(m["seq"], m["role"], "incomplete" if m["incomplete"] else "", repr(m["content"][:120]), [c["name"] for c in m["tool_calls"]])'
cli send "$T" alice "@ops
#script ops
call lookup_order {\"order_id\":\"A-1001\"}
text Order looked up." --after 1000 >"$VAR/s6-d.out"
grep -E 'RUN_FINISHED|RUN_ERROR' "$VAR/s6-d.out"
grep -q 'RUN_FINISHED.*outcome=success' "$VAR/s6-d.out" || fail=1
refunds=$(effects "$T" | grep -c refund)
echo "refunds that ran: $refunds"
[ "$refunds" = 0 ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
