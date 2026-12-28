#!/usr/bin/env bash
# 3-minute rollback script for Rust WVP (image rollback + optional SQLite --restore).
# Usage:
#   ./deploy/scripts/rollback.sh <rollback_tag_timestamp>
#   ./deploy/scripts/rollback.sh <rollback_tag_timestamp> --with-db /app/data/backups/pre-upgrade-XXXX.db
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <rollback_timestamp> [--with-db <backup_path_inside_container>]" >&2
  exit 1
fi

TS="$1"
shift
RESTORE_DB=""
if [[ "${1:-}" == "--with-db" ]]; then
  RESTORE_DB="${2:-}"
  [[ -n "${RESTORE_DB}" ]] || { echo "--with-db requires a backup file path" >&2; exit 1; }
fi

WVP_DIR="${WVP_DIR:-/home/rust_wvp}"
COMPOSE_FILE="${COMPOSE_FILE:-${WVP_DIR}/deploy/docker-compose.prod.yml}"
ENV_FILE="${ENV_FILE:-${WVP_DIR}/deploy/.env}"
PROJECT="${COMPOSE_PROJECT_NAME:-rust_wvp}"
ROLLBACK_IMG="rust-wvp:rollback-${TS}"

if [[ -d "/home/wvp-docker" ]]; then
  export HOME="${HOME_OVERRIDE:-/home/wvp-docker}"
  export DOCKER_CONFIG="${DOCKER_CONFIG:-/home/wvp-docker/docker-cli-config}"
  export TMPDIR="${TMPDIR:-/home/wvp-docker/tmp}"
fi

compose() {
  docker compose -p "${PROJECT}" -f "${COMPOSE_FILE}" --env-file "${ENV_FILE}" "$@"
}

docker image inspect "${ROLLBACK_IMG}" >/dev/null 2>&1 || {
  echo "Rollback image not found: ${ROLLBACK_IMG}" >&2
  exit 1
}

docker tag "${ROLLBACK_IMG}" rust-wvp:latest

if [[ -n "${RESTORE_DB}" ]]; then
  echo "== Stopping wvp-server before SQLite restore =="
  compose stop wvp-server
  docker run --rm -v "${WVP_DIR}/data:/app/data" rust-wvp:latest \
    wvp-server --restore "${RESTORE_DB}" /app/data/wvp.db
fi
compose up -d --no-deps --no-build --force-recreate wvp-server

for _ in $(seq 1 30); do
  if curl --max-time 3 -fsS "${WVP_HEALTH_URL:-http://127.0.0.1:18080}/healthz" >/dev/null 2>&1; then
    echo "Rollback healthy:"
    curl --max-time 3 -fsS "${WVP_HEALTH_URL:-http://127.0.0.1:18080}/healthz" && echo ""
    bash "$SCRIPT_DIR/healthcheck.sh"
    exit 0
  fi
  sleep 1
done

echo "Rollback timed out waiting for /healthz" >&2
exit 1
