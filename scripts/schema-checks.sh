#!/usr/bin/env bash
# Loads the migration into an empty database and runs the schema checks against it.
#
#   scripts/schema-checks.sh
#
# The checks contain statements that must fail: ten of them (nine duplicate keys, error 1062,
# and one check constraint, error 3819). The script fails when the count is anything else or
# when the migration itself does not load.
#
# MYSQL is the client command. By default it runs the client inside the compose container.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
migration="$here/crates/stonetread-store/migrations/0001_init.sql"
checks="$here/crates/stonetread-store/tests/schema_checks.sql"
db="${STONETREAD_CHECK_DB:-st_check}"
read -r -a mysql <<<"${MYSQL:-${PODMAN:-podman} exec -i stonetread-mysql mysql -uroot -pstonetread-root}"

"${mysql[@]}" -e "DROP DATABASE IF EXISTS \`$db\`; CREATE DATABASE \`$db\`;" 2>/dev/null
trap '"${mysql[@]}" -e "DROP DATABASE IF EXISTS \`$db\`;" 2>/dev/null || true' EXIT

"${mysql[@]}" "$db" <"$migration" 2>/dev/null
tables="$("${mysql[@]}" -N -e "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = '$db';" 2>/dev/null)"

out="$("${mysql[@]}" --force "$db" <"$checks" 2>&1 || true)"
errors="$(grep -c '^ERROR' <<<"$out" || true)"
dup="$(grep -c '^ERROR 1062' <<<"$out" || true)"
chk="$(grep -c '^ERROR 3819' <<<"$out" || true)"

echo "tables: $tables, statements that failed: $errors (1062: $dup, 3819: $chk)"
if [[ "$tables" != 10 || "$errors" != 10 || "$dup" != 9 || "$chk" != 1 ]]; then
  echo "$out" | grep '^ERROR' >&2 || true
  echo "expected 10 tables and 10 failing statements (nine 1062, one 3819)" >&2
  exit 1
fi
