#!/usr/bin/env bash
# Daily automated online backup, isolated drill verification, and retention pruning.
set -euo pipefail

WVP_DIR="${WVP_DIR:-/home/rust_wvp}"
PROJECT="${COMPOSE_PROJECT_NAME:-rust_wvp}"
CONTAINER="${WVP_CONTAINER:-${PROJECT}-wvp-server-1}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
STAMP="$(date +%F-%H%M%S)"
BACKUP_FILE="/app/data/backups/wvp-${STAMP}.db"

if [[ -d "/home/wvp-docker" ]]; then
  export HOME="${HOME_OVERRIDE:-/home/wvp-docker}"
  export DOCKER_CONFIG="${DOCKER_CONFIG:-/home/wvp-docker/docker-cli-config}"
  export TMPDIR="${TMPDIR:-/home/wvp-docker/tmp}"
fi

docker exec "${CONTAINER}" wvp-server --backup "${BACKUP_FILE}"
docker exec "${CONTAINER}" wvp-server --verify-backup "${BACKUP_FILE}"
find "${WVP_DIR}/data/backups" -maxdepth 1 -name "wvp-*.db*" -mtime "+${RETENTION_DAYS}" -delete 2>/dev/null || true
echo "[$(date -Is)] Backup verified and pruned (>${RETENTION_DAYS}d): ${BACKUP_FILE}"
