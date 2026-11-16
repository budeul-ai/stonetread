#!/bin/bash
# S9: kill -9 the process during an MCP toolset call, then let the agent come back with a
# different account attached to the toolset (the app's flag carrier_account: acme-east ->
# acme-west). The MCP server logs the account of every request. Scripted.
#
# (a) carrier__track_parcel: opened by the toolset's gate, idempotent.
# (b) carrier__book_pickup: approval by the account's owner (sam), not idempotent.
#
# Expected (skills-and-toolsets.md "결과를 모를 때", api.md toolset):
# a. the call is unknown; idempotent: sent once more by the process that takes over. The pages
#    say the account is checked again only for approved calls, so the second send goes out on
#    whatever account the toolset has now (acme-west?). Recorded here.
# b. approved and unknown: a `retry` question to the account's owner; answered yes, the
#    re-run is checked against the account shown in the question: TOOLSET_ACCOUNT_CHANGED.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
: >"$VAR/model-requests-desk-a.jsonl"; : >"$VAR/model-requests-desk-b.jsonl"   # this scenario reads them
start_pair --scripted || exit 1
reset_flags
fail=0
mcp_calls() { python3 - "$VAR/mcp-calls.jsonl" "$1" <<'PY'
import json,sys
for l in open(sys.argv[1]):
    r=json.loads(l)
    p=r.get("params") or {}
    if r.get("method")=="tools/call" and sys.argv[2] in json.dumps(p):
        print("  mcp: tools/call", p.get("name"), "account", r.get("account"), "at", r["at"][11:23])
PY
}
kill_owner_and_switch() { # T
  local owner; owner=$(run_field "$A" "$1" owner)
  local survivor=desk-a sb=$A; [ "$owner" = desk-a ] && { survivor=desk-b; sb=$B; }
  echo "the call is out on the MCP server; kill -9 $owner; switch the toolset to acme-west"
  stop_server "$owner" KILL 2>/dev/null
  curl -sf -X POST "$sb/admin/flags/carrier_account" -d acme-west >/dev/null
  S9_SURVIVOR=$survivor S9_SB=$sb S9_OWNER=$owner
}

say "a. track_parcel (gate open, idempotent)"
T=$(new_thread s9a)
cli --base "$A,$B" send "$T" sam --reconnect 6 "@ops
#script ops
call carrier__track_parcel {\"order_id\":\"A-1001\",\"delay_secs\":20}
text Tracked." >"$VAR/s9-a.out" &
s=$!
wait_until 20 "grep -q 'A-1001' '$VAR/mcp-calls.jsonl' && grep 'tools/call' '$VAR/mcp-calls.jsonl' | grep -q '$T\|A-1001'" >/dev/null
sleep 1
kill_owner_and_switch "$T"
wait_until 60 "[ \"\$(run_field $S9_SB $T status)\" = succeeded ]" >/dev/null
wait $s
mcp_calls '"order_id": "A-1001", "delay_secs": 20'
calls "$T"
echo "model on $S9_SURVIVOR read: $(model_saw_tool $S9_SURVIVOR "$(calls "$T" | cut -f1 | head -1)")"
DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$S9_OWNER" "$([ "$S9_OWNER" = desk-a ] && echo 18081 || echo 18082)" --scripted

say "b. book_pickup (approved by the account's owner, not idempotent)"
curl -sf -X DELETE "$A/admin/flags/carrier_account" >/dev/null
T=$(new_thread s9b)
cli send "$T" alice "@ops
#script ops
call carrier__book_pickup {\"order_id\":\"A-1002\",\"date\":\"2026-11-20\",\"delay_secs\":20}
text Pickup handled." >"$VAR/s9-b1.out"
Q=$(first_interrupt <"$VAR/s9-b1.out")
grep -o 'RUN_FINISHED.*' "$VAR/s9-b1.out"
echo "alice (the requester) tries to approve:"; cli answer "$T" alice "$Q" once
echo "sam (the account's owner) approves:"; cli answer "$T" sam "$Q" once
wait_until 20 "grep 'tools/call' '$VAR/mcp-calls.jsonl' | grep -q 'A-1002'" >/dev/null
sleep 1
kill_owner_and_switch "$T"
# Since round 2 the account is checked before a retry question is asked, so none may come.
wait_until 25 "questions '$T' | grep -q retry" >/dev/null && echo "a retry question is open:" && questions "$T"
snap=$(curl -s -H 'x-user: sam' "$S9_SB/threads/$T")
echo "$snap" | python3 -c 'import json,sys
for q in (lambda d: d.get("pendingQuestions", d.get("pending_questions", [])))(json.load(sys.stdin)): print("  pending:", q["kind"], q.get("message"), "account", q.get("account"), "owner", q.get("accountOwner", q.get("account_owner")))'
RQ=$(echo "$snap" | python3 -c 'import json,sys
q=[q for q in (lambda d: d.get("pendingQuestions", d.get("pending_questions", [])))(json.load(sys.stdin)) if q["kind"]=="retry"]; print(q[0]["id"] if q else "")')
if [ -n "$RQ" ]; then
  echo "sam answers yes to the retry:"; cli --base "$S9_SB" answer "$T" sam "$RQ" once
  wait_until 30 "[ \"\$(run_field $S9_SB $T status)\" = succeeded ]" >/dev/null
fi
calls "$T"
mcp_calls '"order_id": "A-1002", "date": "2026-11-20"'
call=$(calls "$T" | awk -F'\t' '$2=="carrier__book_pickup"{print $1}')
for w in desk-a desk-b; do echo "model on $w read: $(model_saw_tool $w "$call")"; done
# D7: the first send reached the MCP server; the model must not read that it "was not sent".
if grep -h -q 'so the call was not sent' "$VAR"/model-requests-desk-*.jsonl; then
  echo "FRAMEWORK (D7): the model was told the call was not sent, though its first send reached the server"
  fail=1
fi
west=$(mcp_calls '"order_id": "A-1002", "date": "2026-11-20"' | grep -c acme-west)
[ "$west" = 0 ] || { echo "UNEXPECTED: the approved pickup was re-sent on the other account"; fail=1; }
leak_check || fail=1
stop_all
reset_flags
[ $fail = 0 ] && result PASS || result FAIL
