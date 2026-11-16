#!/bin/bash
# S5: kill -9 the process that runs a tool, in the middle of the tool. First the
# non-idempotent add_order_note, then the idempotent sync_inventory. Scripted model, so the
# calls happen the same way every time.
#
# Expected (operations.md "pod가 죽었을 때", tools.md "결과를 모를 때"):
# - the other process takes the run over once the lease (15 s) has run out: attempt 2;
# - add_order_note (opened by the gate, not idempotent): not run again; the call is `unknown`
#   and the model reads that the result is not known;
# - sync_inventory (idempotent): run again once (retries=1); the second run finds its own
#   reservation (same tool_call_id) and changes nothing;
# - the screens' streams break; reconnecting with Last-Event-ID to the other process they see
#   the rest of the run, nothing twice.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
start_pair --scripted || exit 1
fail=0

one() { # one LABEL TOOL ARGS_JSON
  local label=$1 tool=$2 args=$3
  local T; T=$(new_thread "s5-$label")
  say "$label: thread $T, tool $tool"
  # A second screen, open on the thread (follow), reconnecting like an EventSource.
  "$BIN/deskhand-cli" --base "$B,$A" watch "$T" bob --follow --reconnect 6 >"$VAR/s5-$label-watch.out" 2>&1 &
  local watcher=$!
  sleep 0.5
  cli --base "$A,$B" send "$T" bob --reconnect 6 "@ops
#script ops
call $tool $args
text The $tool step is done." >"$VAR/s5-$label-send.out" 2>&1 &
  local sender=$!
  wait_until 20 "effects '$T' | grep -q ." >/dev/null || { echo "tool never started"; fail=1; return; }
  local owner; owner=$(run_field "$A" "$T" owner)
  local survivor=desk-a sport=$A; [ "$owner" = desk-a ] && { survivor=desk-b; sport=$B; }
  echo "the run is held by $owner; kill -9 it; $survivor survives"
  local t_kill; t_kill=$(now)
  stop_server "$owner" KILL 2>/dev/null
  local took; took=$(wait_until 60 "[ \"\$(run_field $sport $T attempt)\" -ge 2 ]")
  echo "taken over by $survivor ${took}s after the kill"
  local done; done=$(wait_until 60 "[ \"\$(run_field $sport $T status)\" = succeeded ]")
  echo "run succeeded $(python3 -c "print(round($(now)-$t_kill,1))")s after the kill"
  wait $sender 2>/dev/null; sleep 1; kill $watcher 2>/dev/null
  echo "-- runs"; jruns "$sport" "$T"
  echo "-- calls (key name status retries allowed_by error)"; calls "$T"
  echo "-- effects (kind worker call)"; effects "$T"
  local call; call=$(calls "$T" | awk -F'\t' -v t="$tool" '$2==t{print $1}' | head -1)
  echo "-- what the model on $survivor read as the result of the call:"
  model_saw_tool "$survivor" "$call"
  echo "-- the sender's screen:"
  grep -v -E 'TOOL_CALL_ARGS' "$VAR/s5-$label-send.out"
  echo "-- the watching screen:"
  grep -v -E 'TOOL_CALL_ARGS' "$VAR/s5-$label-watch.out"
  DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$owner" "$([ "$owner" = desk-a ] && echo 18081 || echo 18082)" --scripted
  S5_T=$T
}

one note add_order_note '{"order_id":"A-1001","note":"customer called","delay_secs":20}'
NOTE_T=$S5_T
notes=$(effects "$NOTE_T" | awk -F'\t' '$1=="note"' | wc -l | tr -d ' ')
status=$(calls "$NOTE_T" | awk -F'\t' '$2=="add_order_note"{print $3}')
echo "non-idempotent: note effects=$notes call status=$status"
[ "$notes" = 1 ] && [ "$status" = unknown ] || { echo "UNEXPECTED for the non-idempotent tool"; fail=1; }

one sync sync_inventory '{"order_id":"A-1001","delay_secs":20}'
SYNC_T=$S5_T
syncs=$(effects "$SYNC_T" | awk -F'\t' '$1=="sync"' | wc -l | tr -d ' ')
retries=$(calls "$SYNC_T" | awk -F'\t' '$2=="sync_inventory"{print $4}')
status=$(calls "$SYNC_T" | awk -F'\t' '$2=="sync_inventory"{print $3}')
echo "idempotent: sync effects=$syncs retries=$retries status=$status"
[ "$syncs" = 1 ] && [ "$retries" = 1 ] && [ "$status" = succeeded ] || { echo "UNEXPECTED for the idempotent tool"; fail=1; }

leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
