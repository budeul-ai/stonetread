#!/bin/bash
# S11: a run of about 30 tool steps with a small context window (6,000 tokens, compaction at
# 80 %, keep the latest 6 messages), with the real model. Then the step limit (max_steps 3).
#
# Expected (operations.md "압축과 run 요약", api.md max_steps / TOO_MANY_STEPS):
# - compaction happens during the run (st_compactions gets a row), the run finishes;
# - the model still knows what the compaction summary kept (a code word given at the start);
# - at max_steps the run fails with TOO_MANY_STEPS; the person sees RUN_ERROR (and what else?).
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
export DESKHAND_CONTEXT_WINDOW=6000 DESKHAND_KEEP_RECENT=6 DESKHAND_MAX_TOKENS=300
start_pair || exit 1
reset_flags
flag ops_max_steps 40
flag handoff_off 1
fail=0
T=$(new_thread s11)
before=$(cat "$VAR"/model-requests-desk-*.jsonl 2>/dev/null | wc -l | tr -d ' ')
if [ -z "${S11_ONLY_LIMIT:-}" ]; then
say "a 30-step run (thread $T)"
cli --name Alice send "$T" alice "@ops The code word for this job is TEAPOT-42; keep it in mind. Then call lookup_order exactly 30 times, ONE call per step, never two at once, cycling through A-1001, A-1002, B-2001, C-3001 in that order. After the 30th call, reply with only: the code word, and how many of the 30 results had status processing." >"$VAR/s11-a.out"
grep -c 'TOOL_CALL_START' "$VAR/s11-a.out" | sed 's/^/tool calls on the screen: /'
grep -E 'RUN_FINISHED|RUN_ERROR' "$VAR/s11-a.out"
echo "final answer: $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s11-a.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n' | tail -c 400)"
echo "-- compactions:"; sql "SELECT c.agent_key, c.through_seq, LENGTH(c.summary), LEFT(REPLACE(c.summary, '\n', ' '), 300) FROM st_compactions c JOIN st_threads t ON c.thread_id=t.id WHERE t.thread_key='$T'"
sql "SHOW COLUMNS FROM st_compactions" | cut -f1 | tr '\n' ' '; echo
jruns "$A" "$T"
after=$(cat "$VAR"/model-requests-desk-*.jsonl | wc -l | tr -d ' ')
echo "model requests in this part: $((after - before))"
python3 - "$VAR" "$T" <<'PY'
import json,sys,glob
var,t=sys.argv[1:]
for f in sorted(glob.glob(var+"/model-requests-desk-*.jsonl")):
    for l in open(f):
        r=json.loads(l)
        if not any("TEAPOT-42" in m["content"] or "lookup_order exactly 30" in m["content"] for m in r["messages"]) and not any("A-1001" in m["content"] for m in r["messages"]): continue
        n=sum(len(m["content"]) for m in r["messages"])
        tools=r["tools"]
        first_user=next((m["content"][:60] for m in r["messages"] if m["role"]=="user"), "")
        if not tools: print("  summary request:", n, "chars")
PY
say "does it still know? (a new run in the same thread)"
cli --name Alice send "$T" alice "@ops What was the code word I gave you at the start of this thread? Answer with the code word only." --after 100000 >"$VAR/s11-b.out"
echo "answer: $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s11-b.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n')"
python3 - "$VAR" <<'PY'
import json,sys,glob
last=None
for f in glob.glob(sys.argv[1]+"/model-requests-desk-*.jsonl"):
    for l in open(f):
        r=json.loads(l)
        if any("What was the code word" in m["content"] for m in r["messages"]): last=r
if last:
    print("the last request:", len(last["messages"]), "messages,", sum(len(m["content"]) for m in last["messages"]), "chars; contains TEAPOT-42:", any("TEAPOT-42" in m["content"] for m in last["messages"]))
    for m in last["messages"][:3]:
        print("  ", m["role"], repr(m["content"][:200]))
PY
fi   # S11_ONLY_LIMIT
say "the step limit: max_steps 3"
flag ops_max_steps 3
T2=$(new_thread s11-limit)
cli --name Alice send "$T2" alice "@ops Call lookup_order for A-1001, then A-1002, then B-2001, then C-3001, one call per step, then summarise." >"$VAR/s11-c.out"
grep -E 'TOOL_CALL_START|RUN_FINISHED|RUN_ERROR' "$VAR/s11-c.out"
jruns "$A" "$T2"
echo "-- what the person sees in the thread:"
curl -s -H 'x-user: alice' "$A/threads/$T2" | python3 -c '
import json,sys
for m in json.load(sys.stdin)["messages"]:
    print("  ", m["role"], repr((m.get("content") or "")[:120]), [c["function"]["name"] for c in m.get("toolCalls",[])] if m.get("toolCalls") else "")'
calls_made=$(grep -c 'TOOL_CALL_START' "$VAR/s11-c.out")
if [ "$calls_made" -ge 3 ]; then
  grep -q 'TOO_MANY_STEPS' "$VAR/s11-c.out" || { echo "3 steps used and no TOO_MANY_STEPS on the screen"; fail=1; }
else
  echo "the model stopped after $calls_made call(s) on its own: the limit was not reached this time (not a failure)"
fi
unflag ops_max_steps; unflag handoff_off
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
