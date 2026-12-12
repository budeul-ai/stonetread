#!/usr/bin/env bash
# Loads the migration into an empty database and runs the schema checks against it.
#
#   scripts/schema-checks.sh
#
# The checks contain statements that must fail: eleven of them (nine duplicate keys, error 1062,
# and two check constraints, error 3819). The script fails when the count is anything else or
# when the migration itself does not load.
#
# MYSQL is the client command. STONETREAD_CHECK_DB can name an unused database for this run.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
migrations="$here/crates/stonetread-store/migrations"
checks="$here/crates/stonetread-store/tests/schema_checks.sql"
db="${STONETREAD_CHECK_DB:-st_check_$$_$RANDOM}"
quoted_db="${db//\`/\`\`}"
read -r -a mysql <<<"${MYSQL:-${PODMAN:-podman} exec -i ${COMPOSE_PROJECT_NAME:-stonetread}-mysql mysql -uroot -pstonetread-root}"

"${mysql[@]}" -e "CREATE DATABASE \`$quoted_db\`;"
trap '"${mysql[@]}" -e "DROP DATABASE \`$quoted_db\`;" 2>/dev/null' EXIT

for migration in "$migrations"/*.sql; do
  "${mysql[@]}" --database="$db" <"$migration"
done
tables="$("${mysql[@]}" --database="$db" -N -e "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE();")"

# Count only diagnostics. With docker exec, query output and errors can
# arrive in separate chunks, even in the middle of one ERROR line.
out="$("${mysql[@]}" --force --database="$db" <"$checks" 2>&1 >/dev/null || true)"
errors="$(grep -c '^ERROR' <<<"$out" || true)"
dup="$(grep -c '^ERROR 1062' <<<"$out" || true)"
chk="$(grep -c '^ERROR 3819' <<<"$out" || true)"

echo "tables: $tables, statements that failed: $errors (1062: $dup, 3819: $chk)"
if [[ "$tables" != 14 || "$errors" != 11 || "$dup" != 9 || "$chk" != 2 ]]; then
  echo "$out" | grep '^ERROR' >&2 || true
  echo "expected 14 tables and 11 failing statements (nine 1062, two 3819)" >&2
  exit 1
fi
