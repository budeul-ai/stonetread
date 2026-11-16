#!/bin/bash
# S3: a client tool (confirm_address, run by the screen) round trip; the result first sent by
# a person who may not (mallory, another member of the thread), then by alice.
# Scripted model.
#
# Expected (client-tools.md, api.md "AG-UI 요청 받기"):
# - support's run ends `success` with a call that has no result; the stream ends (until idle);
# - mallory's tool message: 403 (the app's may_answer: only the requester), nothing stored;
# - alice's tool message: support's run carries on (received.continued) and reads the result.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
T=$(new_thread s3)
say "alice asks; thread $T"
cli send "$T" mallory "hi, I am also on this thread" >/dev/null
cli send "$T" alice --tools "@support
#script support
call confirm_address {\"order_id\":\"A-1002\",\"address\":\"12 Elm Street, Springfield\"}
text Thanks, I noted your answer about the address." --after 1000 | tee "$VAR/s3-a.out" | grep -E 'TOOL_CALL_START|RUN_FINISHED|END'
CALL=$(grep -o 'TOOL_CALL_START call=[^ ]*' "$VAR/s3-a.out" | head -1 | cut -d= -f2)
echo "client tool call $CALL; questions:"; questions "$T"
say "mallory's screen sends the result"
cli result "$T" mallory "$CALL" "the address is 1 Other Road" | tee "$VAR/s3-b.out" | head -3
grep -q 'HTTP 403' "$VAR/s3-b.out" || { echo "UNEXPECTED: mallory's result was taken"; fail=1; }
say "alice's screen sends the result"
cli --base "$B" result "$T" alice "$CALL" "confirmed: 12 Elm Street, Springfield" | tee "$VAR/s3-c.out" | grep -v TEXT_MESSAGE_CONTENT
wait_until 20 "[ \"\$(run_field $A $T status)\" = succeeded ]" >/dev/null
for w in desk-a desk-b; do echo "model on $w read: $(model_saw_tool $w "$CALL")"; done
calls "$T"
grep -q "confirmed: 12 Elm" "$VAR"/model-requests-desk-*.jsonl || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
