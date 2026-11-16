#!/bin/bash
# S17 (round 2): an approved call whose carrying runs all fail before the call starts (D10).
# While ops' approval is open, the same person and another person also write to ops (their
# runs wait in the queue); the agent's setup is broken (resolver) for 20 s around the answer,
# so every ops run that starts in that time fails. Scripted.
#
# Expected (ruling on D10): the approved call is closed `failed` once its last carrier ended
# before the call started; the model and the screen are told ("Not run: this call was
# approved, but ..."); no later run executes it.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
reset_flags
fail=0
T=$(new_thread s17)
say "ops asks (thread $T); alice and bob write to ops while it waits"
"$BIN/deskhand-cli" watch "$T" carol --follow >"$VAR/s17-watch.out" 2>&1 &
w=$!
cli send "$T" alice "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":180,\"reason\":\"handle\"}
text Refund done." >"$VAR/s17-1.out"
Q=$(first_interrupt <"$VAR/s17-1.out")
cli post "$T" alice "@ops and tell me when it is done"
cli post "$T" bob "@ops bob here, any news on B-2001?"
echo "-- runs while the approval is open"; jruns "$A" "$T" | cut -c1-200
flag ops_broken 1
t0=$(now)
cli answer "$T" alice "$Q" once
wait_until 30 "calls '$T' | awk -F'\t' '\$2==\"refund_order\" && \$3!=\"approved\"' | grep -q ." >/dev/null
echo "the approved call left 'approved' $(python3 -c "print(round($(now)-$t0,1))")s after the answer: $(calls "$T" | awk -F'\t' '$2=="refund_order"')"
sleep 20
echo "-- runs after 20 s with the agent broken"; jruns "$A" "$T" | cut -c1-260
unflag ops_broken
say "the agent works again: alice writes to ops"
cli send "$T" alice "@ops are you there?" --after 100000 >"$VAR/s17-2.out"
grep -E 'RUN_FINISHED|RUN_ERROR' "$VAR/s17-2.out"
sleep 1; kill $w 2>/dev/null
echo "-- calls"; calls "$T"
echo "-- what the watching screen got about the call:"
grep -E "$Q|RUN_ERROR" "$VAR/s17-watch.out" | grep -v -E 'TOOL_CALL_ARGS' | cut -c1-260
call_status=$(calls "$T" | awk -F'\t' '$2=="refund_order"{print $3}')
refunds=$(effects "$T" | grep -c refund)
told=$(grep -h -o 'Not run: this call was approved, but[^"]*' "$VAR"/model-requests-desk-*.jsonl | sort -u | head -2)
echo "call=$call_status refunds=$refunds; the model read: ${told:-nothing}"
[ "$call_status" = failed ] && [ "$refunds" = 0 ] && [ -n "$told" ] || fail=1
grep -q "$Q" "$VAR/s17-watch.out" && grep -E "TOOL_CALL_RESULT call=$Q" "$VAR/s17-watch.out" | grep -q 'Not run' || { echo "the screen never got the call's end"; fail=1; }
leak_check || fail=1
stop_all; reset_flags
[ $fail = 0 ] && result PASS || result FAIL
