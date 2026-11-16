#!/bin/bash
# S21 (round 3): a long thread through the HTTP endpoints: 100 finished runs, a request with
# the whole history (~200 messages, as the standard client sends it), /messages with it,
# cancel_thread on that thread, 30 threads at once, a screen that reads the thread from the
# start. Scripted. With PERF_BIN and PERF_DB it runs another build on another database (the
# comparison with round 2).
. "$(dirname "$0")/lib.sh"
stop_all
PORT=${PERF_PORT:-18081}
BINDIR=${PERF_BIN:-$BIN}
DB=${PERF_DB:-st_deskhand}
zsh -ic "cd '$APP_DIR' && DATABASE_URL='mysql://root:$MYSQL_PW@127.0.0.1:3316/$DB' exec '$BINDIR/deskhand' --port $PORT --worker perf --scripted" >"$VAR/perf.log" 2>&1 &
echo $! >"$VAR/perf.pid"
for _ in $(seq 1 100); do curl -sf "http://127.0.0.1:$PORT/admin/whoami" >/dev/null && break; sleep 0.2; done
flag_on() { curl -sf -X POST "http://127.0.0.1:$PORT/admin/flags/$1" -d 1 >/dev/null; }
flag_on audit_ok; flag_on handoff_off
python3 -I "$APP_DIR/scenarios/perf_long_thread.py" "http://127.0.0.1:$PORT" "p$(date +%s)"
ok=$?
stop_server perf TERM
leak_check || ok=1
[ $ok = 0 ] && result PASS || result FAIL
