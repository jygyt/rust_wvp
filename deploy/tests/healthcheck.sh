#!/usr/bin/env bash
set -eu
check="$(cd "$(dirname "$0")/../scripts" && pwd)/healthcheck.sh"
docker() {
  if [[ "$*" == *--doctor* && "$scenario" == doctor ]]; then return 1; fi
  return 0
}
curl() {
  case "$*" in
    *healthz*) [[ "$scenario" != health ]] ;;
    *18081*) if [[ "$scenario" == hook ]]; then echo '{"code":1}'; else echo '{"code":0}'; fi ;;
    *) if [[ "$scenario" == public ]]; then echo 200; else echo 403; fi ;;
  esac
}
export WVP_HOOK_URL=http://127.0.0.1:18081
scenario=ok
(source "$check") >/dev/null
set +e
for scenario in health doctor hook public; do
  (source "$check") >/dev/null 2>&1
  if [[ $? == 0 ]]; then echo "Missed failure: $scenario" >&2; exit 1; fi
done
echo "Health checks passed"
