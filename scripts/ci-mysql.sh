#!/usr/bin/env bash
# CI runners each get a disposable server. Overlap initialization with the build.
set -euo pipefail

case "${1:-}" in
  start)
    docker run --detach --name stonetread-mysql -p 127.0.0.1:3316:3306 \
      -e MYSQL_ROOT_PASSWORD=stonetread-root \
      docker.io/library/mysql:9.7.4 \
      --skip-log-bin \
      --character-set-server=utf8mb4 \
      --collation-server=utf8mb4_0900_ai_ci \
      --default-time-zone=+00:00 \
      --sql-mode=STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION,ONLY_FULL_GROUP_BY \
      --max-connections=1000 \
      --innodb-redo-log-capacity=1G
    ;;
  wait)
    for _ in {1..60}; do
      if docker exec stonetread-mysql mysql -uroot -pstonetread-root -h127.0.0.1 -e 'SELECT 1' >/dev/null 2>&1; then
        exit 0
      fi
      sleep 2
    done
    docker logs stonetread-mysql
    exit 1
    ;;
  *)
    echo "usage: $0 start|wait" >&2
    exit 2
    ;;
esac
