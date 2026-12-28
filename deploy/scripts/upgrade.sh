#!/usr/bin/env bash
# Back up SQLite and replace the Rust WVP container.
# Usage: ./deploy/scripts/upgrade.sh [release_tarball.tar.gz]
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"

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

cfg_dir="${WVP_DIR}/data/backups/cfg-${TS}"
mkdir -p "$cfg_dir"
cp "$ENV_FILE" "$COMPOSE_FILE" "$WVP_DIR/deploy/nginx.prod.conf" "$cfg_dir/"
for cfg in sip.json zlm.json zlm.config.ini; do
  if [[ -f "$WVP_DIR/data/$cfg" ]]; then cp "$WVP_DIR/data/$cfg" "$cfg_dir/"; fi
done

running_image="$(docker inspect --format '{{.Image}}' "$CONTAINER")"
docker tag "$running_image" "rust-wvp:rollback-${TS}"
echo "Tagged rollback image: rust-wvp:rollback-${TS}"

if [[ -n "${TARBALL}" ]]; then
  echo "== 3. Unpacking Release Archive (${TARBALL}) =="
  [[ -f "${TARBALL}" ]] || { echo "Tarball not found: ${TARBALL}" >&2; exit 1; }
  mkdir -p "$WVP_DIR/releases"
  release="$(mktemp -d "$WVP_DIR/releases/build.XXXXXXXX")"
  tar -xzf "$TARBALL" --no-same-owner -C "$release"
  [[ -f "$release/Cargo.toml" && -f "$release/deploy/Dockerfile" && -d "$release/web/src" ]] || {
    echo "Invalid release layout" >&2
    exit 1
  }
  export WVP_BUILD_CONTEXT="$release"
fi

echo "== 4. Building wvp-server (BuildKit + Mirror Fallback) =="
cd "${WVP_DIR}"
if ! compose build wvp-server; then
  echo "Primary cargo mirror failed; retrying with ustc..."
  compose build --build-arg CARGO_MIRROR=ustc wvp-server
fi

echo "== 5. Rolling Replace wvp-server (Zero Interruption to Nginx/ZLM/Redis/PG) =="
compose up -d --no-deps --no-build wvp-server
ready=0

for _ in $(seq 1 30); do
  if curl --max-time 3 -fsS "${WVP_HEALTH_URL:-http://127.0.0.1:18080}/healthz" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 1
done

echo "== 6. Post-Upgrade Acceptance =="
if [[ $ready -ne 1 ]] || ! bash "$SCRIPT_DIR/healthcheck.sh"; then
  echo "Upgrade verification failed. Rollback command: bash $SCRIPT_DIR/rollback.sh $TS" >&2
  exit 1
fi
echo "Upgrade complete. Rollback tag: rust-wvp:rollback-${TS} | Backup: ${BACKUP_IN_CONTAINER}"
