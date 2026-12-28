#!/usr/bin/env bash
# Safe zero-data-loss rolling upgrade for Rust WVP (follows docs/upgrade-and-ops.md).
# Usage: ./deploy/scripts/upgrade.sh [release_tarball.tar.gz]
set -euo pipefail

WVP_DIR="${WVP_DIR:-/home/rust_wvp}"
COMPOSE_FILE="${COMPOSE_FILE:-${WVP_DIR}/deploy/docker-compose.prod.yml}"
ENV_FILE="${ENV_FILE:-${WVP_DIR}/deploy/.env}"
PROJECT="${COMPOSE_PROJECT_NAME:-rust_wvp}"
CONTAINER="${WVP_CONTAINER:-${PROJECT}-wvp-server-1}"
TARBALL="${1:-}"
TS="$(date +%F-%H%M%S)"

if [[ -d "/home/wvp-docker" ]]; then
  export HOME="${HOME_OVERRIDE:-/home/wvp-docker}"
  export DOCKER_CONFIG="${DOCKER_CONFIG:-/home/wvp-docker/docker-cli-config}"
  export TMPDIR="${TMPDIR:-/home/wvp-docker/tmp}"
fi
export DOCKER_BUILDKIT=1

compose() {
  docker compose -p "${PROJECT}" -f "${COMPOSE_FILE}" --env-file "${ENV_FILE}" "$@"
}

echo "== 1. Disk Space Check =="
df -h "${WVP_DIR}"

echo "== 2. Online Transaction Backup & Isolated Drill Verification =="
BACKUP_IN_CONTAINER="/app/data/backups/pre-upgrade-${TS}.db"
docker exec "${CONTAINER}" wvp-server --backup "${BACKUP_IN_CONTAINER}"
docker exec "${CONTAINER}" wvp-server --verify-backup "${BACKUP_IN_CONTAINER}"

mkdir -p "${WVP_DIR}/data/backups/cfg-${TS}"
cp "${ENV_FILE}" "${COMPOSE_FILE}" "${WVP_DIR}/deploy/nginx.prod.conf" \
   "${WVP_DIR}/data/sip.json" "${WVP_DIR}/data/zlm.json" "${WVP_DIR}/data/zlm.config.ini" \
   "${WVP_DIR}/data/backups/cfg-${TS}/" 2>/dev/null || true

docker tag rust-wvp:latest "rust-wvp:rollback-${TS}"
echo "Tagged rollback image: rust-wvp:rollback-${TS}"

if [[ -n "${TARBALL}" ]]; then
  echo "== 3. Unpacking Release Archive (${TARBALL}) =="
  [[ -f "${TARBALL}" ]] || { echo "Tarball not found: ${TARBALL}" >&2; exit 1; }
  rm -rf "${WVP_DIR}/crates" "${WVP_DIR}/web/src"
  tar -xzf "${TARBALL}" -C "${WVP_DIR}"
  chmod +x "${WVP_DIR}/deploy/scripts"/*.sh 2>/dev/null || true
fi

echo "== 4. Building wvp-server (BuildKit + Mirror Fallback) =="
cd "${WVP_DIR}"
if ! compose build wvp-server; then
  echo "Primary cargo mirror failed; retrying with ustc..."
  compose build --build-arg CARGO_MIRROR=ustc wvp-server
fi

echo "== 5. Rolling Replace wvp-server (Zero Interruption to Nginx/ZLM/Redis/PG) =="
compose up -d --no-deps wvp-server

for _ in $(seq 1 30); do
  if curl -fsS http://127.0.0.1:18080/healthz >/dev/null 2>&1; then
    break
  fi
  sleep 1
done

echo "== 6. Post-Upgrade Acceptance =="
bash "$(dirname "$0")/healthcheck.sh"
echo "Upgrade complete. Rollback tag: rust-wvp:rollback-${TS} | Backup: ${BACKUP_IN_CONTAINER}"
