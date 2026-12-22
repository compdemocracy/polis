#!/usr/bin/env bash
# Usage: bash scripts/rust-api-switch.sh ROUTES [docker compose global options...]
# Pass '' to move every route to Node, drain nginx, then stop polis-api (and
# polis-api-writers if running). Starts polis-api-writers only when postVotes
# or postComments is selected. Never recreates nginx or Node.
set -euo pipefail
[[ $# -ge 1 ]] || { echo "Usage: $0 ROUTES [compose options...]" >&2; exit 2; }
routes=$1
shift
if [[ -n "${POLIS_COMPOSE_BIN:-}" ]]; then
  compose=("$POLIS_COMPOSE_BIN" "$@")
else
  compose=(docker compose "$@")
fi
proxy=$("${compose[@]}" ps -q nginx-proxy)
[[ -n "$proxy" ]] || { echo 'nginx-proxy is not running' >&2; exit 1; }
# Lock the entire lifecycle, not only each individual render/reload. A crashed
# caller leaves a visible lock and requires an operator to inspect before retry.
docker exec "$proxy" mkdir /var/lib/polis-routing/switch.lock
cleanup() { docker exec "$proxy" rmdir /var/lib/polis-routing/switch.lock >/dev/null; }
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
apply() {
  local target_routes=$1 action=$2
  shift 2
  if [[ $# -gt 0 ]]; then
    docker exec "$@" -e "RUST_API_ROUTES=$target_routes" "$proxy" /usr/local/bin/polis-rust-routes "$action"
  else
    docker exec -e "RUST_API_ROUTES=$target_routes" "$proxy" /usr/local/bin/polis-rust-routes "$action"
  fi
}
writer_env_args() {
  local wid=$1 line key
  WRITER_ENV_ARGS=()
  while IFS= read -r line; do
    key=${line%%=*}
    case "$key" in
      POLIS_API_POST_VOTES_CONVERSATIONS|POLIS_API_POST_VOTES_IDENTITY_NO_WRITE|POLIS_API_POST_VOTES_FIRST_CONTACT|POLIS_API_POST_VOTES_WAIT|\
      POLIS_API_POST_COMMENTS_CONVERSATIONS|POLIS_API_POST_COMMENTS_IDENTITY_NO_WRITE|POLIS_API_POST_COMMENTS_FIRST_CONTACT|POLIS_API_POST_COMMENTS_WAIT|POLIS_API_POST_COMMENTS_SEEDS|POLIS_API_POST_COMMENTS_MODERATION_EMAIL)
        WRITER_ENV_ARGS+=(-e "$line")
        ;;
    esac
  done < <(docker inspect --format '{{range .Config.Env}}{{println .}}{{end}}' "$wid")
}
# Reject unknown routes before changing the current selection or any service.
apply "$routes" --check
# Old workers may have a Rust response in flight; do not stop Rust under them.
apply '' --reload
stop_writers_if_running() {
  local wid
  wid=$("${compose[@]}" ps -q polis-api-writers 2>/dev/null || true)
  if [[ -n "$wid" ]]; then
    "${compose[@]}" stop polis-api-writers
  fi
}
writers_selected=0
for route in ${routes//,/ }; do
  if [[ "$route" = postVotes ]]; then
    writers_selected=1
  elif [[ "$route" = postComments ]]; then
    writers_selected=1
  fi
done
if [[ -z "${routes//[,$' \t\r\n']/}" ]]; then
  "${compose[@]}" stop polis-api
  stop_writers_if_running
else
  RUST_API_ROUTES="$routes" "${compose[@]}" up -d --no-deps --no-build polis-api
  # Probe from nginx's own network namespace. The diagnostic host is the same
  # host:port its validated map uses, and the response must be HTTP success.
  ready=0
  for ((attempt=0; attempt<30; attempt++)); do
    if docker exec "$proxy" sh -c 'wget -q -T 2 -O /dev/null "http://${RUST_API_UPSTREAM:-polis-api:5100}/health"'; then
      ready=1
      break
    fi
    sleep 1
  done
  [[ "$ready" = 1 ]] || { echo 'Rust health failed; selection remains on Node' >&2; exit 1; }
  if [[ "$writers_selected" = 1 ]]; then
    RUST_API_ROUTES="$routes" "${compose[@]}" up -d --no-deps --no-build polis-api-writers
    writers_ready=0
    for ((attempt=0; attempt<30; attempt++)); do
      if docker exec "$proxy" sh -c 'wget -q -T 2 -O /dev/null "http://${RUST_API_WRITERS_UPSTREAM:-polis-api-writers:5103}/health"'; then
        writers_ready=1
        break
      fi
      sleep 1
    done
    [[ "$writers_ready" = 1 ]] || { echo 'Writers health failed; selection remains on Node' >&2; exit 1; }
  else
    stop_writers_if_running
  fi
  WRITER_ENV_ARGS=()
  if [[ "$writers_selected" = 1 ]]; then
    wid=$("${compose[@]}" ps -q polis-api-writers)
    [[ -n "$wid" ]] && writer_env_args "$wid"
  fi
  if [[ "${#WRITER_ENV_ARGS[@]}" -gt 0 ]]; then
    apply "$routes" --reload "${WRITER_ENV_ARGS[@]}"
  else
    apply "$routes" --reload
  fi
fi
[[ "$proxy" = "$("${compose[@]}" ps -q nginx-proxy)" ]] || { echo 'nginx identity changed unexpectedly' >&2; exit 1; }
echo 'Route switch complete; nginx container retained'
