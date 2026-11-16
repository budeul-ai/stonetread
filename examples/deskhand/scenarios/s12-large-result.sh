#!/bin/bash
# S12: a tool result over 1 MiB (export_order_history returns ~1.6 MB). Scripted.
#
# Expected (operations.md "넘으면 잘리거나 빠지는 것", api.md 한도):
# - the model reads the first 1 MiB, cut at a character boundary, ending with
#   "[Cut: the result was {n} bytes; only the first {kept} bytes are kept.]";
# - what the store keeps and what the screen gets: the pages do not say. Recorded here.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0
T=$(new_thread s12)
cli send "$T" alice "@ops
#script ops
call export_order_history {\"order_id\":\"A-1001\"}
text Here is the history." --raw >"$VAR/s12.out"
python3 - "$VAR/s12.out" <<'PY'
import json,sys
for line in open(sys.argv[1]):
    if line.startswith('RAW data: ') and '"TOOL_CALL_RESULT"' in line:
        e=json.loads(line[len('RAW data: '):])
        c=e['content']
        print(f"screen: TOOL_CALL_RESULT content {len(c.encode())} bytes; SSE line {len(line)} bytes; ends with {c[-110:]!r}")
PY
call=$(calls "$T" | awk -F'\t' '$2=="export_order_history"{print $1}')
for w in desk-a desk-b; do
  python3 - "$VAR/model-requests-$w.jsonl" "$call" "$w" <<'PY'
import json,sys
path,call,w=sys.argv[1:]
for line in open(path):
    r=json.loads(line)
    for m in r["messages"]:
        if m.get("role")=="tool" and m.get("tool_call_id")==call:
            c=m["content"]; print(f"model on {w}: {len(c.encode())} bytes; ends with {c[-110:]!r}")
            sys.exit()
PY
done
echo "store: $(sql "SELECT LENGTH(m.body) FROM st_messages m JOIN st_threads t ON m.thread_id=t.id WHERE t.thread_key='$T' AND m.role='tool'") bytes in st_messages.body"
echo "store: $(sql "SELECT COUNT(*), MAX(LENGTH(e.payload)) FROM st_events e JOIN st_threads t ON e.thread_id=t.id WHERE t.thread_key='$T'" 2>/dev/null) (events, largest payload)"
snap=$(curl -s -H 'x-user: alice' "$A/threads/$T" | wc -c | tr -d ' ')
echo "snapshot GET /threads/{id}: $snap bytes"
grep -q '\[Cut: the result was' "$VAR"/model-requests-desk-*.jsonl || { echo "the model was not told the result was cut"; fail=1; }
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
