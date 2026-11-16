#!/bin/bash
# S8: a slow database. desk-a's store goes through dbproxy (which can hold all bytes back);
# desk-b and the shop's own tables go straight to MySQL. Scripted.
#
# Expected (operations.md "pod가 죽었을 때", runtime.md 담당과 인계):
# - 5 s stall during an answer: the lease (15 s) holds; the run finishes on desk-a; screens see
#   a pause; nothing twice;
# - 30 s stall during a tool (add_order_note, 25 s, not idempotent): desk-a cannot renew its
#   lease; desk-b takes the run over (~15-17 s), marks the call unknown and finishes; when the
#   stall ends desk-a's late writes are refused ("attempt와 쓰기 번호가 맞지 않아 아무것도 쓰지
#   못하고") and it stops; the note is written once; the model is called once per step.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp; start_proxy
ctl() { curl -s -X POST "http://127.0.0.1:18091/$1"; }
DESKHAND_STORE_URL="mysql://root:$MYSQL_PW@127.0.0.1:18090/st_deskhand" DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server desk-a 18081 --scripted || exit 1
DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server desk-b 18082 --scripted || exit 1
fail=0

say "5 s stall during an answer"
T=$(new_thread s8a)
"$BIN/deskhand-cli" --base "$B" watch "$T" hana --follow >"$VAR/s8-a-watch.out" 2>&1 &
w=$!
sleep 0.5
cli --base "$A,$B" send "$T" hana --reconnect 6 "@support
#script support
slowtext 300 Your order A-1001 left the warehouse on Monday and the carrier expects to deliver it on Thursday before noon, so there is nothing you need to do now." >"$VAR/s8-a.out" &
s=$!
sleep 2
ctl "stall?ms=5000"; t0=$(now)
wait $s; sleep 1; kill $w 2>/dev/null
echo "-- the sender's screen (gaps over 1 s between frames):"
python3 - "$VAR/s8-a.out" <<'PY'
import re,sys
prev=None
for l in open(sys.argv[1]):
    m=re.match(r'#\S+ \+(\d+)ms (\S+)', l)
    if not m: print(l.rstrip()); continue
    t=int(m.group(1))
    if prev is not None and t-prev>1000: print(f"  gap of {(t-prev)/1000:.1f}s before: {l.strip()[:100]}")
    prev=t
PY
grep -E 'RUN_FINISHED|RUN_ERROR|END|BROKEN|CUT' "$VAR/s8-a.out"
jruns "$B" "$T"
[ "$(run_field $B $T status)" = succeeded ] || fail=1
[ "$(run_field $B $T attempt)" = 1 ] || { echo "the 5 s stall caused a takeover"; }

say "30 s stall during a tool"
T=$(new_thread s8b)
"$BIN/deskhand-cli" --base "$B" watch "$T" hana --follow >"$VAR/s8-b-watch.out" 2>&1 &
w=$!
sleep 0.5
cli --base "$A,$B" send "$T" hana --reconnect 8 "@ops
#script ops
call add_order_note {\"order_id\":\"A-1001\",\"note\":\"stall test\",\"delay_secs\":25}
text The note is in." >"$VAR/s8-b.out" &
s=$!
wait_until 20 "effects '$T' | grep -q note" >/dev/null
owner=$(run_field "$B" "$T" owner); echo "the run is on $owner"
ctl "stall?ms=30000"; t0=$(now)
took=$(wait_until 45 "[ \"\$(run_field $B $T attempt)\" -ge 2 ]")
echo "desk-b took the run over ${took}s into the stall"
wait_until 45 "[ \"\$(run_field $B $T status)\" = succeeded ]" >/dev/null
echo "run succeeded $(python3 -c "print(round($(now)-$t0,1))")s into the stall"
wait_until 40 "[ \$(python3 -c 'import time;print(int(time.time()))') -ge $(python3 -c "print(int($t0+33))") ]" >/dev/null
sleep 5
wait $s 2>/dev/null; kill $w 2>/dev/null
echo "-- desk-a's log after the stall:"; grep -v -E 'observer failed' "$VAR/desk-a.log" | tail -12
echo "-- runs"; jruns "$B" "$T"
echo "-- calls"; calls "$T"
echo "-- effects"; effects "$T"
echo "-- model requests for this thread per process:"
for wk in desk-a desk-b; do echo "$wk: $(grep -c "stall test" "$VAR/model-requests-$wk.jsonl")"; done
echo "-- the sender's screen:"; grep -v -E 'TEXT_MESSAGE_CONTENT|TOOL_CALL_ARGS' "$VAR/s8-b.out"
echo "-- the watching screen (desk-b):"; grep -v -E 'TEXT_MESSAGE_CONTENT|TOOL_CALL_ARGS' "$VAR/s8-b-watch.out" | tail -8
notes=$(effects "$T" | grep -c note)
[ "$notes" = 1 ] || { echo "UNEXPECTED: the note was written $notes times"; fail=1; }
curl -s http://127.0.0.1:18091/stats; echo
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
