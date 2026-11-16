#!/bin/bash
# S16: scenarios of my own, from what the pages made me doubt.
#  a. six deploys (SIGTERM) in one run, max_attempts 5: is a handover counted as an attempt?
#     (api.md: "shutdown에서 넘긴 것은 세지 않는다"; the builder's rustdoc: "How many times a run
#     may be taken on before it fails")                                          [scripted]
#  b. the model provider fails: what the screen and the thread show             [scripted]
#  c. an approval's answer and a new message in one request (CopilotKit sends both): both kept,
#     the continuing run reads the message (server.md "하나도 빠지지 않는다")       [scripted]
#  d. the same person writes while the agent is in a tool step: merged into the running run;
#     another person: queued (multi-agent.md)                                    [scripted]
#  e. run summaries across threads with the real model: what alice told support in one thread
#     is known in her next thread (RecentRuns), not in bob's                     [real model]
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
fail=0
restart() { DESKHAND_SHUTDOWN_SECS=10 DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server "$1" "$([ "$1" = desk-a ] && echo 18081 || echo 18082)" --scripted; }
restart desk-a && restart desk-b || exit 1
reset_flags

say "a. six SIGTERMs in one run"
T=$(new_thread s16a)
cli --base "$A,$B" send "$T" kim --reconnect 20 "@ops
#script ops
repeat 7 call slow_report {\"seconds\": 3}
text Seven reports done." >"$VAR/s16-a.out" &
s=$!
for i in 1 2 3 4 5 6; do
  wait_until 30 "[ \$(effects '$T' | awk -F'\t' '\$1==\"report-start\"' | wc -l) -ge $i ]" >/dev/null || break
  owner=$(run_field "$A" "$T" owner 2>/dev/null); { [ -z "$owner" ] || [ "$owner" = None ]; } && owner=$(run_field "$B" "$T" owner)
  [ -z "$owner" ] || [ "$owner" = None ] && { sleep 0.5; owner=$(run_field "$A" "$T" owner); }
  echo "step $i on $owner: SIGTERM"
  stop_server "$owner" TERM; restart "$owner"
done
wait_until 120 "[ \"\$(run_field $A $T status)\" = succeeded ] || [ \"\$(run_field $A $T status)\" = failed ]" >/dev/null
wait $s
jruns "$A" "$T"
echo "report starts: $(effects "$T" | grep -c report-start), dones: $(effects "$T" | grep -c report-done)"
[ "$(run_field $A $T status)" = succeeded ] || { echo "UNEXPECTED: deploys made the run fail"; fail=1; }

say "b. the model provider fails"
T=$(new_thread s16b)
cli send "$T" kim "@ops
#script ops
fail the provider answered 503 Service Unavailable" >"$VAR/s16-b.out"
grep -E 'RUN_STARTED|RUN_FINISHED|RUN_ERROR' "$VAR/s16-b.out"
jruns "$A" "$T"

say "c. an answer and a new message in one request"
T=$(new_thread s16c)
cli send "$T" alice "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":120,\"reason\":\"dent\"}
text Refund done." >"$VAR/s16-c1.out"
Q=$(first_interrupt <"$VAR/s16-c1.out")
body=$(python3 -c "
import json,sys
print(json.dumps({'threadId':'$T','runId':'r-c','state':{},'tools':[],'context':[],'forwardedProps':{},
 'messages':[{'id':'m-c-1','role':'user','content':'@ops and please add a note: customer prefers email'}],
 'resume':[{'interruptId':'$Q','status':'resolved','payload':{'approved':True}}]}))")
curl -s -N -H 'x-user: alice' -H 'content-type: application/json' -d "$body" "$A/threads/$T/runs?after=1000" | grep -o '"type":"[A-Z_]*"' | sort | uniq -c | tr '\n' ' '; echo
sleep 2
calls "$T"; jruns "$A" "$T"
grep -h -c 'customer prefers email' "$VAR"/model-requests-desk-*.jsonl | paste -sd+ - | bc | sed 's/^/model requests that carry the new message: /'

say "d. the same person writes during a tool step; another person too"
T=$(new_thread s16d)
cli send "$T" alice "@ops
#script ops
call slow_report {\"seconds\": 4}
text Report done." >"$VAR/s16-d.out" &
s=$!
wait_until 20 "effects '$T' | grep -q report-start" >/dev/null
cli post "$T" alice "@ops also include last week"
cli post "$T" bob "@ops bob here, how long will it take?"
wait $s
sleep 3
jruns "$A" "$T"
grep -E 'CUSTOM|RUN_STARTED|RUN_FINISHED' "$VAR/s16-d.out" | cut -c1-160
merged=$(jruns "$A" "$T" | grep -c '"status": "merged"')
echo "merged runs: $merged"
[ "$merged" -ge 1 ] || { echo "UNEXPECTED: alice's message during a tool step was not merged"; fail=1; }

say "e. run summaries across threads, real model"
stop_all; start_mcp; start_pair || exit 1
X=$(new_thread s16e-x); Y=$(new_thread s16e-y); Z=$(new_thread s16e-z)
cli --name Lena send "$X" lena "@support Please note for the future: my parcels should always be delivered in the morning, before 10 am, because I work afternoons." >/dev/null
cli --name Lena send "$Y" lena "@support Hi again. Do you remember when I prefer my deliveries? Answer in one sentence." >"$VAR/s16-e-y.out"
cli --name Omar send "$Z" omar "@support Hi. Do you know when I prefer my deliveries? Answer in one sentence." >"$VAR/s16-e-z.out"
echo "lena's second thread: $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s16-e-y.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n')"
echo "omar's thread:        $(grep -o 'TEXT_MESSAGE_CONTENT msg=[^ ]* .*' "$VAR/s16-e-z.out" | sed 's/.*msg=[^ ]* //' | tr -d '"\n')"
curl -s "$A/threads/$Y/stored" | python3 -c '
import json,sys
for m in json.load(sys.stdin):
    if not m["visible"]: print("hidden in lena'"'"'s 2nd thread (for", m["for_agent"], "):", repr(m["content"][:200]))'
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
