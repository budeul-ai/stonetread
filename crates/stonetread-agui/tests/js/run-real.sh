#!/bin/sh
set -eu
suite=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
manifest="$suite/../../Cargo.toml"
out="$suite/out"
mkdir -p "$out"

# Read Cargo's executable path so target-dir and cross-target directory layouts are honored.
cargo build --locked --manifest-path "$manifest" --example probe_server --message-format=json-render-diagnostics > "$out/build.jsonl"
server_bin=$(node --input-type=module - "$out/build.jsonl" <<'JS'
import { readFileSync } from "node:fs";
const artifacts = readFileSync(process.argv[2], "utf8").trim().split("\n").map(line => JSON.parse(line));
const server = artifacts.find(item => item.target?.name === "probe_server" && item.executable);
if (!server) throw new Error("Cargo did not report a probe_server executable");
console.log(server.executable);
JS
)
log="$out/probe-server.log"
"$server_bin" 0 > "$log" 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || :; wait "$server" 2>/dev/null || :' EXIT
trap 'exit 1' HUP INT TERM
tries=0
until grep -q '^listening on ' "$log"; do
  tries=$((tries + 1))
  if ! kill -0 "$server" 2>/dev/null || [ "$tries" -gt 100 ]; then
    cat "$log" >&2
    exit 1
  fi
  sleep 0.1
done
STONETREAD_PROBE_URL=$(sed -n 's/^listening on //p' "$log" | head -n 1)
export STONETREAD_PROBE_URL
echo "server at $STONETREAD_PROBE_URL"
failed=0
for probe in "$suite"/real/r*.mjs; do
  name=$(basename "$probe" .mjs)
  result="$out/real-${name%%-*}.txt"
  if node "$probe" > "$result" 2>&1; then
    echo "ok   $name"
  else
    echo "FAIL $name ($result)"
    failed=$((failed + 1))
  fi
done
echo "$failed failed"
[ "$failed" -eq 0 ]
