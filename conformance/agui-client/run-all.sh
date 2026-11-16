#!/bin/sh
# Re-runs every probe and stores the raw output under out/.
cd "$(dirname "$0")" || exit 1
mkdir -p out
for f in q01-join q02-replay q03-snapshot q04-q05-multi-run q06-outside-run q07-q08-q09 q10-run-end q11-rewind q12-is-running q13-run-while-connected q14-tools q15-mid-run q16-resume-remember x-http-sanity; do
  echo "== $f"
  node "$f.mjs" > "out/$f.txt" 2>&1 || echo "   (exit $?)"
done
ls -la out
