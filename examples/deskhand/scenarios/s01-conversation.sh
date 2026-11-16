#!/bin/bash
# S1: a plain conversation with the real model: streaming, several turns; a person writes a
# second message while the model is answering; two people in one thread.
#
# Expected (quickstart.md, multi-agent.md "돌고 있는 agent를 다시 부를 때", server.md):
# - text arrives in pieces (TEXT_MESSAGE_CONTENT), turns build on each other;
# - a message by the same person while support works: merged into the running run if a next
#   step is left, else queued and answered after ("잃는 메시지는 없다");
# - another person's message: queued, answered in its own run; the model sees each person's
#   name in front of their words.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
DESKHAND_CHARS_PER_SEC=60 start_pair || exit 1
fail=0
T=$(new_thread s1)
say "turn 1 (thread $T)"
cli --name Alice send "$T" alice "Hi! Where is my order A-1001?" >"$VAR/s1-1.out"
grep -c TEXT_MESSAGE_CONTENT "$VAR/s1-1.out" | sed 's/^/text pieces: /'
grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s1-1.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n'; echo
L=$(grep -o 'last_seq=[0-9]*' "$VAR/s1-1.out" | tail -1 | cut -d= -f2)
say "turn 2, and a second message while support answers"
cli --name Alice send "$T" alice "Thanks. Please list all my orders (I am user:alice) and tell me which one is still processing." --after "$L" >"$VAR/s1-2.out" &
s=$!
sleep 1.2
cli --name Alice post "$T" alice "Oh, and what is your refund policy for a chipped mug?"
sleep 0.5
cli --name Bob post "$T" bob "@support I am Bob from the same household. Can you also check order B-2001?"
wait $s
grep -E 'RUN_STARTED|RUN_FINISHED|TOOL_CALL_START|CUSTOM' "$VAR/s1-2.out"
L=$(grep -o 'last_seq=[0-9]*' "$VAR/s1-2.out" | tail -1 | cut -d= -f2)
sleep 2
cli watch "$T" alice --after "$L" >"$VAR/s1-3.out"
grep -E 'RUN_STARTED|RUN_FINISHED|TOOL_CALL_START' "$VAR/s1-3.out"
echo "-- runs"; jruns "$A" "$T"
echo "-- the conversation"
curl -s -H 'x-user: alice' "$A/threads/$T" | python3 -c '
import json,sys
for m in json.load(sys.stdin)["messages"]:
    if m["role"] in ("user","assistant") and m.get("content"):
        who=m.get("name") or m["metadata"]["stonetread"].get("author")
        print("  %-9s %s: %r" % (m["role"], who, m["content"][:160]))'
echo "-- how the model saw the others (last request on each process):"
for w in desk-a desk-b; do python3 - "$VAR/model-requests-$w.jsonl" "$T" <<'PY'
import json,sys
last=None
for l in open(sys.argv[1]):
    r=json.loads(l)
    if any("B-2001" in m["content"] for m in r["messages"]): last=r
if last:
    for m in last["messages"]:
        if m["role"]=="user": print("  user:", m["content"][:120].replace("\n"," "))
PY
done
answered=$(jruns "$A" "$T" | grep -c '"status": "succeeded"')
echo "succeeded runs: $answered"
grep -q "B-2001" "$VAR"/model-requests-desk-*.jsonl || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
