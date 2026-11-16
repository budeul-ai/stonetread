#!/bin/bash
# S2: approvals. Scripted model (the flow must be the same every time).
# Staff member sam asks ops for refunds on alice's order; only the order's owner (alice) may
# approve (the app's may_answer).
#
# Expected (tools.md, permissions.md, api.md "멈춘다"):
# a. the refund asks; sam's approval is refused with 403 and changes nothing;
# b. alice approves "for this thread": the refund runs, the second refund of the same order
#    runs without a question (allowed_by=grant);
# c. a refusal reaches the model with its reason; the run goes on;
# d. approve, then stop before the continuing run starts: the approved call never runs
#    (cancelled), and nothing starts by itself afterwards.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
T=$(new_thread s2)
say "a. sam asks; thread $T"
cli send "$T" sam "@ops
#script ops
call refund_order {\"order_id\":\"A-1001\",\"amount_cents\":300,\"reason\":\"chipped mug\"}
call refund_order {\"order_id\":\"A-1001\",\"amount_cents\":100,\"reason\":\"late delivery\"}
text Both refunds are done." >"$VAR/s2-a.out"
grep -E 'RUN_FINISHED|TOOL_CALL_START' "$VAR/s2-a.out"
Q=$(first_interrupt <"$VAR/s2-a.out")
echo "question $Q"
say "a. sam approves through the screen's resume: must be 403"
cli resume "$T" sam "$Q" thread | tee "$VAR/s2-a2.out" | head -3
grep -q 'HTTP 403' "$VAR/s2-a2.out" || { echo "sam's approval was not refused"; fail=1; }
pending=$(curl -s -H 'x-user: sam' "$A/threads/$T" | python3 -c 'import json,sys;print(len((lambda d: d.get("pendingQuestions", d.get("pending_questions", [])))(json.load(sys.stdin))))')
echo "pending questions after the refused answer: $pending; refunds so far: $(effects "$T" | grep -c refund)"
[ "$pending" = 1 ] || fail=1

say "b. alice approves for this thread (through the feed's answer endpoint, on the other process)"
cli --base "$B" answer "$T" alice "$Q" thread
wait_until 30 "[ \"\$(run_field $A $T status)\" = succeeded ]" >/dev/null
calls "$T"
grants=$(calls "$T" | awk -F'\t' '$2=="refund_order"{print $5}' | tr '\n' ' ')
echo "allowed_by of the two refunds: $grants"
[ "$grants" = "approval grant " ] || { echo "UNEXPECTED: the second refund should run on the remembered approval"; fail=1; }
effects "$T"
# One result shape (D14): what the model reads of each refund is the tool's own output, whether
# a person's approval or the remembered one let it run, never a JSON wrapper.
for call in $(calls "$T" | awk -F'\t' '$2=="refund_order"{print $1}' | head -2); do
  w=$(effects "$T" | awk -F'\t' -v c="$call" '$3==c{print $2}')
  seen=$(model_saw_tool "$w" "$call")
  echo "the model on $w read for $call: $seen"
  case "$seen" in
    Refunded*) ;;
    *) echo "UNEXPECTED: the result is not the tool's own output"; fail=1 ;;
  esac
done

say "c. a refusal"
cli send "$T" sam "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":500,\"reason\":\"teapot lid\"}
text I could not refund A-1002." --after 1000 >"$VAR/s2-c.out"
Q2=$(first_interrupt <"$VAR/s2-c.out")
cli answer "$T" alice "$Q2" reject --reason "please send a photo first"
wait_until 30 "[ \"\$(run_field $A $T status)\" = succeeded ]" >/dev/null
call=$(calls "$T" | awk -F'\t' '$2=="refund_order"{k=$1} END{print k}')
for w in desk-a desk-b; do echo "model on $w read for the refused call: $(model_saw_tool $w "$call")"; done
calls "$T" | tail -1

say "d. approve, then stop before the continuing run starts"
# support is busy for ~6 s, so ops' continuation waits in the queue behind it.
cli send "$T" sam "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":200,\"reason\":\"lid again\"}
text Refunded." --after 1000 >"$VAR/s2-d.out"
Q3=$(first_interrupt <"$VAR/s2-d.out")
cli send "$T" sam "@support
#script support
slowtext 300 Let me look into the shipping times for you while ops handles the refund, this takes a moment to write out." --after 1000 >"$VAR/s2-d2.out" &
sleep 1
cli answer "$T" alice "$Q3" once
cli stop "$T" alice
t_stop=$(now)
sleep 8
echo "-- runs after the stop"; jruns "$A" "$T" | tail -4
echo "-- the approved call"; calls "$T" | tail -1
st=$(calls "$T" | tail -1 | cut -f3)
refunds=$(effects "$T" | grep -c "lid again")
echo "approved-then-stopped call: status=$st, ran=$refunds"
[ "$st" = cancelled ] && [ "$refunds" = 0 ] || { echo "UNEXPECTED: an approved call ran or stayed open after the stop"; fail=1; }
later=$(jruns "$A" "$T" | python3 -c "
import json,sys
n=0
for l in sys.stdin:
    r=json.loads(l)
    if r['status'] in ('queued','running'): n+=1
print(n)")
echo "runs queued or running 8 s after the stop: $later"
[ "$later" = 0 ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
