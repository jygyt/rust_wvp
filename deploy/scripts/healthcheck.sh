#!/usr/bin/env bash
# Rust WVP production health, security isolation, and doctor verification script.
set -euo pipefail

WVP_DIR="${WVP_DIR:-/home/rust_wvp}"
COMPOSE_FILE="${COMPOSE_FILE:-${WVP_DIR}/deploy/docker-compose.prod.yml}"
ENV_FILE="${ENV_FILE:-${WVP_DIR}/deploy/.env}"
PROJECT="${COMPOSE_PROJECT_NAME:-rust_wvp}"
CONTAINER="${WVP_CONTAINER:-${PROJECT}-wvp-server-1}"
HTTP_URL="${WVP_HEALTH_URL:-http://127.0.0.1:18080}"
PUBLIC_URL="${WVP_PUBLIC_URL:-http://127.0.0.1}"
HOOK_URL="${WVP_HOOK_URL:-http://127.0.0.1:18081}"
HOOK_NODE="${WVP_HOOK_NODE:-default-zlm}"

if [[ -d "/home/wvp-docker" ]]; then
  export HOME="${HOME_OVERRIDE:-/home/wvp-docker}"
  export DOCKER_CONFIG="${DOCKER_CONFIG:-/home/wvp-docker/docker-cli-config}"
  export TMPDIR="${TMPDIR:-/home/wvp-docker/tmp}"
fi

echo "== 1. Container Status =="
docker compose -p "${PROJECT}" -f "${COMPOSE_FILE}" --env-file "${ENV_FILE}" ps

echo "== 2. Control Plane /healthz =="
curl --max-time 8 -fsS "${HTTP_URL}/healthz"

echo "== 3. Built-in Doctor Diagnostics =="
docker exec "${CONTAINER}" wvp-server --doctor

echo "== 4. Loopback Hook Check (${HOOK_URL}) =="
hook_response="$(curl --max-time 8 -fsS -X POST -H "Content-Type: application/json" \
  -d "{\"mediaServerId\":\"${HOOK_NODE}\"}" \
  "${HOOK_URL}/hooks/zlm/on_stream_none_reader")"
grep -Eq '"code"[[:space:]]*:[[:space:]]*0[[:space:]]*[,}]' <<<"$hook_response" || exit 1

echo "== 5. Public Security Isolation (expect 403) =="
FAIL=0
for ep in /metrics /hooks/zlm/on_stream_none_reader /internal/cluster/forward; do
  code="$(curl --max-time 8 -sS -o /dev/null -w '%{http_code}' "${PUBLIC_URL}${ep}")"
  echo "  ${ep} -> ${code}"
  if [[ "${code}" != "403" ]]; then
    echo "  ERROR: ${ep} expected 403, got ${code}" >&2
    FAIL=1
  fi
done

echo "== 6. Recent Server Logs =="
docker logs --tail 20 "${CONTAINER}"

exit "${FAIL}"
