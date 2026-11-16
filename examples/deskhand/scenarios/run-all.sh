#!/bin/bash
# Runs every scenario in order and prints one line per scenario. Output of each goes to
# var/<scenario>.out. The real-model scenarios (S1, S11, S16e) cost model requests.
cd "$(dirname "$0")/.."
for s in scenarios/s[0-9][0-9]-*.sh; do
  name=$(basename "$s" .sh)
  start=$(date +%s)
  bash "$s" >"var/$name.out" 2>&1
  verdict=$(grep -o 'RESULT: [A-Z]*' "var/$name.out" | tail -1)
  echo "$name ${verdict:-RESULT: NONE} ($(( $(date +%s) - start ))s)"
done
