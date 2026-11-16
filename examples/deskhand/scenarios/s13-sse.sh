#!/bin/bash
# S13: SSE. (a) reconnect with Last-Event-ID in the middle of an answer; (b) join a thread in
# the middle of a run while another agent's approval is open; (c) a second screen for the
# same thread. Scripted; output paced at 20 chars/s so an answer takes seconds.
#
# Expected (server.md, output.md "시작하는 방법", api.md Subscribe::after):
# a. after(n) inside a run: catch-up frames reopen the run, then n+1...; no text twice;
# b. join: the whole state first (MESSAGES_SNAPSHOT), the open approval of the other agent as
#    a catch-up run, then the live run;
# c. two screens get the same events with the same sequence numbers.
. "$(dirname "$0")/lib.sh"
stop_all; start_mcp
DESKHAND_CHARS_PER_SEC=20 start_pair --scripted || exit 1
fail=0
T=$(new_thread s13)
say "b-setup: ops asks for an approval (stays open)"
cli send "$T" alice "@ops
#script ops
call refund_order {\"order_id\":\"A-1001\",\"amount_cents\":100,\"reason\":\"test\"}
text ok" >/dev/null
say "a: support answers slowly; a screen reads part of it, drops, and reconnects with Last-Event-ID"
cli send "$T" alice "@support
#script support
slowtext 200 One two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty." --after 1000 >"$VAR/s13-full.out" &
full=$!
sleep 0.4
"$BIN/deskhand-cli" watch "$T" bob --follow >"$VAR/s13-part.out" 2>&1 &
part=$!
"$BIN/deskhand-cli" --base "$B" watch "$T" carol --follow >"$VAR/s13-second.out" 2>&1 &
second=$!
sleep 2
kill $part
cut=$(grep -o '^#[0-9]*' "$VAR/s13-part.out" | tail -1 | tr -d '#')
echo "the screen dropped after seq $cut"
cli watch "$T" bob --after "$cut" >"$VAR/s13-resume.out" 2>&1   # until idle
wait $full
sleep 1; kill $second
echo "-- (b) what the joining screen got first:"; head -12 "$VAR/s13-part.out"
echo "-- (a) after reconnect from $cut:"; grep -v TEXT_MESSAGE_CONTENT "$VAR/s13-resume.out" | head -8
python3 - "$VAR/s13-part.out" "$VAR/s13-resume.out" "$VAR/s13-full.out" "$VAR/s13-second.out" "$cut" <<'PY'
import re,sys
def text(path, upto=None, after=None):
    out=[]
    for line in open(path):
        m=re.match(r'#(\d+|-) \+\d+ms TEXT_MESSAGE_CONTENT msg=\S+ "(.*)"$', line.strip())
        if not m: continue
        seq=None if m.group(1)=='-' else int(m.group(1))
        out.append((seq, m.group(2)))
    return out
part=text(sys.argv[1]); resume=text(sys.argv[2]); full=text(sys.argv[3]); second=text(sys.argv[4])
cut=int(sys.argv[5]); joined=''.join(d for s,d in part if s is not None and s<=cut)+''.join(d for _,d in resume)
whole=''.join(d for _,d in full)
print("part+resume:", repr(joined[-80:]))
print("full stream:", repr(whole[-80:]))
same=joined==whole
print("dropped screen + reconnect == full answer:", same, "| twice:", joined.count("One two")>1)
seqs_full={s for s,_ in full if s}; seqs_second={s for s,_ in second if s}
common=seqs_full & seqs_second
print(f"second screen: {len(seqs_second)} text frames, {len(common)} with the same seq as the first screen's")
# The second screen may join after the first words (they come to it in a catch-up frame
# without a seq): every seq it got must be the first screen's.
sys.exit(0 if same and seqs_second and seqs_second <= seqs_full else 3)
PY
[ $? = 0 ] || fail=1
leak_check || fail=1
stop_all
[ $fail = 0 ] && result PASS || result FAIL
