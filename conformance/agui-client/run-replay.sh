#!/bin/sh
# Runs stonetread-agui's tests with STONETREAD_EXPORT_STREAMS set, so that groups A, B and F write
# their streams to out/rust-streams/, then feeds them to the real client (rust-replay.mjs).
cd "$(dirname "$0")" || exit 1
here=$(pwd)
rm -rf out/rust-streams
mkdir -p out/rust-streams
(cd ../.. && STONETREAD_EXPORT_STREAMS="$here/out/rust-streams" cargo nextest run -p stonetread-agui --all-features) || exit 1
node rust-replay.mjs out/rust-streams > out/rust-replay.txt 2>&1
status=$?
tail -n 1 out/rust-replay.txt
exit $status
