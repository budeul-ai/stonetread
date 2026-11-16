#!/bin/sh
# Builds and starts examples/probe_server.rs (a real server: two engines, the scripted model,
# this crate's output part), runs every real/r*.mjs probe against it with the standard
# TypeScript client, writes out/real-rNN.txt, and stops the server.
cd "$(dirname "$0")" || exit 1
mkdir -p out
(cd ../.. && cargo build -q -p stonetread-agui --example probe_server) || exit 1
target=${CARGO_TARGET_DIR:-../../target}
log=out/probe-server.log
rm -f "$log"
"$target/debug/examples/probe_server" 0 > "$log" 2>&1 &
server=$!
trap 'kill $server 2>/dev/null' EXIT
tries=0
until grep -q '^listening on ' "$log" 2>/dev/null; do
  tries=$((tries + 1))
  if [ $tries -gt 100 ]; then echo "the server did not start"; cat "$log"; exit 1; fi
  sleep 0.1
done
STONETREAD_PROBE_URL=$(sed -n 's/^listening on //p' "$log" | head -n 1)
export STONETREAD_PROBE_URL
echo "server at $STONETREAD_PROBE_URL"
failed=0
for probe in real/r*.mjs; do
  name=$(basename "$probe" .mjs)
  short=$(echo "$name" | cut -d- -f1)
  if node "$probe" > "out/real-$short.txt" 2>&1; then
    echo "ok   $name"
  else
    echo "FAIL $name (out/real-$short.txt)"
    failed=$((failed + 1))
  fi
done
echo "$failed failed"
[ $failed -eq 0 ]
