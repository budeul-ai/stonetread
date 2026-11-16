#!/bin/bash
# Shared helpers for the scenarios. Source it: `. "$(dirname "$0")/lib.sh"`.
# Never prints the model key: the leak checks feed it to grep through a pipe, not argv.

set -u
APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN="${CARGO_TARGET_DIR:-$APP_DIR/../../target/dogfood}/debug"
VAR="$APP_DIR/var"
PODMAN=/opt/podman/bin/podman
MYSQL_PW=stonetread-root
A=http://127.0.0.1:18081
B=http://127.0.0.1:18082
mkdir -p "$VAR"
cd "$APP_DIR"

say() { printf '\n=== %s\n' "$*"; }
cli() { "$BIN/deskhand-cli" "$@"; }

# start_server NAME PORT [extra args...]; environment variables pass through.
start_server() {
  local name=$1 port=$2; shift 2
  local try
  for try in 1 2 3 4 5; do
    # zsh -ic gives the process the model key from the interactive profile; exec keeps the PID.
    zsh -ic "cd '$APP_DIR' && exec '$BIN/deskhand' --port $port --worker $name $*" >>"$VAR/$name.log" 2>&1 &
    echo $! >"$VAR/$name.pid"
    for _ in $(seq 1 100); do
      curl -sf "http://127.0.0.1:$port/admin/whoami" >/dev/null 2>&1 && return 0
      kill -0 "$(pid_of "$name")" 2>/dev/null || break
      sleep 0.1
    done
    # The shared MySQL is busy with other people's tests at times: wait and try again.
    if tail -5 "$VAR/$name.log" | grep -q "Too many connections"; then echo "($name: MySQL has too many connections; retry $try)"; sleep 5; continue; fi
    break
  done
  echo "server $name did not come up"; tail -20 "$VAR/$name.log"; return 1
}

pid_of() { cat "$VAR/$1.pid" 2>/dev/null; }

stop_server() { # stop_server NAME [signal]
  local pid; pid=$(pid_of "$1") || return 0
  [ -n "$pid" ] || return 0
  kill "-${2:-TERM}" "$pid" 2>/dev/null
  for _ in $(seq 1 300); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  kill -9 "$pid" 2>/dev/null
  rm -f "$VAR/$1.pid"
}

stop_all() {
  for f in "$VAR"/*.pid; do [ -e "$f" ] || continue; n=$(basename "$f" .pid); stop_server "$n" TERM; done
}

sql() { # sql "SELECT ..." -> tab-separated rows
  $PODMAN exec stonetread-mysql mysql -uroot -p"$MYSQL_PW" -N -B st_deskhand -e "$1" 2>/dev/null
}

flag() { curl -sf -X POST "$A/admin/flags/$1" -d "$2" >/dev/null; }
unflag() { curl -sf -X DELETE "$A/admin/flags/$1" >/dev/null; }

reset_flags() { sql "DELETE FROM app_flags"; }

# Counts the key in the server logs and in the database; prints only the numbers.
leak_check() {
  local logs db
  logs=$(zsh -ic 'cat '"$VAR"'/*.log '"$VAR"'/*.jsonl 2>/dev/null | grep -c -F -f <(printf "%s\n" "$QWEN_API_KEY")' 2>/dev/null)
  db=$(zsh -ic "$PODMAN exec stonetread-mysql mysqldump -uroot -p$MYSQL_PW --no-tablespaces st_deskhand 2>/dev/null | grep -c -F -f <(printf '%s\n' \"\$QWEN_API_KEY\")" 2>/dev/null)
  echo "LEAK CHECK: key occurrences in logs=${logs:-?} db=${db:-?}"
  [ "${logs:-1}" = 0 ] && [ "${db:-1}" = 0 ]
}

new_thread() { echo "t-$1-$(date +%s)-$RANDOM"; }

result() { # result PASS|FAIL "why"
  echo; echo "RESULT: $1 ${2:-}"
}

start_mcp() {
  "$BIN/deskhand-mcp" --port 18085 --log "$VAR/mcp-calls.jsonl" >"$VAR/mcp.log" 2>&1 &
  echo $! >"$VAR/mcp.pid"
  sleep 0.3
}

start_proxy() {
  "$BIN/dbproxy" >"$VAR/proxy.log" 2>&1 &
  echo $! >"$VAR/proxy.pid"
  sleep 0.3
}

# start_pair [extra args...]: desk-a on 18081 and desk-b on 18082 with the carrier toolset.
start_pair() {
  DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server desk-a 18081 "$@" &&
  DESKHAND_CARRIER_URL=http://127.0.0.1:18085/mcp start_server desk-b 18082 "$@"
}

# Pull the first value of a field out of CLI output: grab 'interrupt id=' etc.
first_interrupt() { grep -o 'interrupt id=[^ ]*' | head -1 | cut -d= -f2; }

# runs THREAD: one line per run (key agent status attempt failed_attempts lease_owner error)
runs() {
  sql "SELECT r.run_key, r.agent_key, r.status, r.attempt, r.failed_attempts, IFNULL(r.lease_owner,'-'), IFNULL(r.error_code,'-'), IFNULL(LEFT(r.error_message,160),'-') FROM st_runs r JOIN st_threads t ON r.thread_id=t.id WHERE t.thread_key='$1' ORDER BY r.id"
}

# calls THREAD: one line per tool call (key name status retries allowed_by error)
calls() {
  sql "SELECT c.tool_call_key, c.name, c.status, c.retries, IFNULL(c.allowed_by,'-'), IFNULL(LEFT(c.error,160),'-') FROM st_tool_calls c JOIN st_threads t ON c.thread_id=t.id WHERE t.thread_key='$1' ORDER BY c.message_seq, c.ordinal"
}

questions() {
  sql "SELECT q.question_key, q.kind, q.status, q.blocking, IFNULL(q.answered_by,'-') FROM st_questions q JOIN st_threads t ON q.thread_id=t.id WHERE t.thread_key='$1' ORDER BY q.id"
}

effects() { sql "SELECT kind, worker, tool_call_id, LEFT(detail,80) FROM app_effects WHERE thread_id='$1' ORDER BY id"; }

# wait_until SECONDS 'shell expression': polls every 0.2 s until it succeeds; prints the
# seconds it took, or TIMEOUT (and fails).
wait_until() {
  local limit=$1 expr=$2
  local start; start=$(now)
  local n=0 max=$((limit * 5))
  while ! eval "$expr" >/dev/null 2>&1; do
    n=$((n + 1)); [ $n -ge $max ] && { echo "TIMEOUT"; return 1; }
    sleep 0.2
  done
  python3 -c "import time;print(round(time.time()-$start,1))"
}

now() { python3 -c 'import time;print(round(time.time(),1))'; }

# The tool messages of a thread as the model saw them: from the recorder of a worker.
model_saw_tool() { # model_saw_tool WORKER CALL_ID
  python3 - "$VAR/model-requests-$1.jsonl" "$2" <<'PY'
import json,sys
path,call=sys.argv[1],sys.argv[2]
last=None
for line in open(path):
    r=json.loads(line)
    for m in r["messages"]:
        if m.get("role")=="tool" and m.get("tool_call_id")==call: last=m["content"]
print(last if last is not None else "(not seen)")
PY
}

# jruns BASE THREAD: the runs of a thread as JSON lines (fast: through the server).
jruns() { curl -sf "$1/admin/runs/$2" | python3 -c 'import json,sys
for r in json.load(sys.stdin): print(json.dumps(r))'; }
# run_field BASE THREAD FIELD [N]: a field of the N-th (default last) real run.
run_field() { curl -sf "$1/admin/runs/$2" | python3 -c "import json,sys
rs=json.load(sys.stdin); n=int('${4:--1}')
print(rs[n]['$3'] if rs else '')"; }
