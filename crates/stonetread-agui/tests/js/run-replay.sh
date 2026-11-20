#!/bin/sh
set -eu
suite=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
out="$suite/out"
streams="$out/rust-streams"
rm -rf "$streams"
mkdir -p "$streams"
STONETREAD_EXPORT_STREAMS="$streams" cargo nextest run --locked --manifest-path "$suite/../../Cargo.toml" -p stonetread-agui --all-features
log="$out/rust-replay.txt"
status=0
node "$suite/rust-replay.mjs" "$streams" > "$log" 2>&1 || status=$?
tail -n 1 "$log"
if [ "$status" -ne 0 ]; then echo "Replay failed; see $log" >&2; fi
exit "$status"
