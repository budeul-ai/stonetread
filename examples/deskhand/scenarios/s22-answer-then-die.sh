#!/bin/bash
# S22 (round 3): (a) the process that took an approval's answer is killed right after it
# answered: the other process must still carry the call out, once (the carrier is made in
# the answer's transaction now; there is no continuation sweep). (b) a screen reads part of a
# slow answer from desk-a, drops, and reconnects to desk-b with Last-Event-ID: every event
# once, in order (the tailer keeps recent events as text only now). Scripted.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
DESKHAND_CHARS_PER_SEC=25 start_pair --scripted || exit 1
fail=0
say "a. answer, then kill -9 the process that took it"
for i in 1 2 3; do
  T=$(new_thread "s22a$i")
  cli send "$T" alice "@ops
#script ops
call refund_order {\"order_id\":\"A-1002\",\"amount_cents\":11$i,\"reason\":\"r3\"}
text Refunded." >"$VAR/s22-a$i.out"
  Q=$(first_interrupt <"$VAR/s22-a$i.out")
  curl -s -o /dev/null -X POST -H 'x-user: alice' -H 'content-type: application/json' -d '{"choice":"once"}' "$A/threads/$T/questions/$Q/answer" && stop_server desk-a KILL 2>/dev/null
  t0=$(now)
  took=$(wait_until 40 "[ \"\$(run_field $B $T status)\" = succeeded ]")
  refunds=$(effects "$T" | grep -c refund)
  echo "round $i: killed desk-a right after it answered; the refund done ${took}s later; ran $refunds time(s); by $(effects "$T" | awk -F'\t' '$1=="refund"{print $2}')"
  [ "$refunds" = 1 ] || fail=1
  DESKHAND_CHARS_PER_SEC=25 DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server desk-a 18081 --scripted >/dev/null
done

say "b. drop in the middle of an answer on desk-a, reconnect to desk-b with Last-Event-ID"
T=$(new_thread s22b)
cli send "$T" alice "@support
#script support
slowtext 150 alpha bravo charlie delta echo foxtrot golf hotel india juliett kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu." >"$VAR/s22-full.out" &
s=$!
sleep 0.3
"$BIN/deskhand-cli" watch "$T" bob --follow >"$VAR/s22-part.out" 2>&1 &
p=$!
sleep 2
kill $p
cut=$(grep -o '^#[0-9]*' "$VAR/s22-part.out" | tail -1 | tr -d '#')
"$BIN/deskhand-cli" --base "$B" watch "$T" bob --after "$cut" >"$VAR/s22-resume.out" 2>&1
wait $s
python3 - "$VAR/s22-part.out" "$VAR/s22-resume.out" "$VAR/s22-full.out" "$cut" <<'PY'
import re,sys
def frames(p):
    out=[]
    for l in open(p):
        m=re.match(r'#(\d+|-) \+\d+ms (\S+)(.*)$', l.strip())
        if m: out.append((None if m.group(1)=='-' else int(m.group(1)), m.group(2), m.group(3)))
    return out
part,res,full=frames(sys.argv[1]),frames(sys.argv[2]),frames(sys.argv[3]); cut=int(sys.argv[4])
seqs=[s for s,_,_ in part if s is not None and s<=cut]+[s for s,_,_ in res if s is not None and s>cut]
fullseqs=[s for s,_,_ in full if s is not None]
text=lambda fs,keep: ''.join(re.search(r'"(.*)"$',x).group(1) for s,t,x in fs if t=='TEXT_MESSAGE_CONTENT' and keep(s))
joined=text(part,lambda s: s is not None and s<=cut)+text(res,lambda s: s is not None and s>cut)
whole=text(full,lambda s: s is not None)
in_order = seqs==sorted(seqs) and len(seqs)==len(set(seqs))
tail=[s for s in fullseqs if s>=min(seqs)] if seqs else []
print(f"dropped after seq {cut}; reconnected to desk-b: {len([s for s in seqs if s>cut])} events after it")
print(f"each seq once and in order: {in_order}; same seqs as a screen that stayed: {seqs==tail}; same text: {joined==whole}")
sys.exit(0 if in_order and seqs==tail and joined==whole else 3)
PY
[ $? = 0 ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
