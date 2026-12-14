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
  docker exec -e "RUST_API_ROUTES=$1" "$proxy" /usr/local/bin/polis-rust-routes "$2"
}
post_votes_selected=0
for route in ${routes//,/ }; do
  if [[ "$route" = postVotes ]]; then
    post_votes_selected=1
    break
  fi
done
if [[ "$post_votes_selected" = 1 ]]; then
  # Before touching routes or starting polis-api-writers, refuse a retained-proxy
  # reload whose vote pre-route settings disagree with Compose or lack the script.
  if ! docker exec "$proxy" test -s /etc/nginx/vote-pre-route.js; then
    echo 'Retained nginx-proxy lacks /etc/nginx/vote-pre-route.js; recreate nginx-proxy instead of reloading' >&2
    exit 1
  fi
  if ! { "${compose[@]}" config --format json &&
         docker inspect --format '{{json .Config.Env}}' "$proxy"; } |
    jq -se '
      def code: test("^[A-Za-z0-9]{1,100}$");
      def codes: if . == null or . == "" then []
        else split(",") as $c | if all($c[]; code) and ($c | unique | length) == ($c | length) then $c | sort else null end end;
      def sw: if . == null or . == "" or . == "0" then "0" elif . == "1" then "1" else null end;
      def envval($arr; $k): [($arr // [])[] | select(startswith($k + "=")) | .[($k | length) + 1:]] | last;
      def envhas($arr; $k): [($arr // [])[] | select(startswith($k + "="))] | length > 0;
      (.[0].services["polis-api-writers"].environment // {}) as $we
      | (.[0].services["nginx-proxy"].environment // {}) as $pe
      | ($we.POLIS_API_POST_VOTES_CONVERSATIONS | codes) as $wl
      | ($pe.POLIS_API_POST_VOTES_CONVERSATIONS | codes) as $pl
      | (envval(.[1]; "POLIS_API_POST_VOTES_CONVERSATIONS") | codes) as $rl
      | ($we.POLIS_API_POST_VOTES_IDENTITY_NO_WRITE | sw) as $wi
      | ($pe.POLIS_API_POST_VOTES_IDENTITY_NO_WRITE | sw) as $pi
      | (envval(.[1]; "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE") | sw) as $ri
      | ($we.POLIS_API_POST_VOTES_FIRST_CONTACT | sw) as $wf
      | ($pe.POLIS_API_POST_VOTES_FIRST_CONTACT | sw) as $pf
      | (envval(.[1]; "POLIS_API_POST_VOTES_FIRST_CONTACT") | sw) as $rf
      | $wl != null and $pl != null and $rl != null
        and $wi != null and $pi != null and $ri != null
        and $wf != null and $pf != null and $rf != null
        and envhas(.[1]; "POLIS_API_POST_VOTES_CONVERSATIONS")
        and $wl == $pl and $wl == $rl
        and $wi == $pi and $wi == $ri
        and $wf == $pf and $wf == $rf' >/dev/null 2>&1; then
    echo 'Retained nginx-proxy vote pre-route settings do not match Compose; recreate nginx-proxy instead of reloading' >&2
    exit 1
  fi
fi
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
  if [[ "$route" = postVotes || "$route" = postComments ]]; then
    writers_selected=1
    break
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
  apply "$routes" --reload
  if [[ "$post_votes_selected" = 1 ]]; then
    if ! docker exec "$proxy" cat /etc/nginx/rust-api/locations.conf | awk '
      /^[[:space:]]*error_page[[:space:]]+419[[:space:]]*=[[:space:]]*@polis_api_vote_pre_route[[:space:]]*;[[:space:]]*$/ { pre++ }
      /^[[:space:]]*error_page[[:space:]]+419[[:space:]]*=[[:space:]]*@polis_api_vote_write[[:space:]]*;[[:space:]]*$/ { direct++ }
      END { exit !(pre == 1 && direct == 0) }'; then
      echo 'Reloaded nginx-proxy vote pre-route link check failed' >&2
      exit 1
    fi
  fi
fi
[[ "$proxy" = "$("${compose[@]}" ps -q nginx-proxy)" ]] || { echo 'nginx identity changed unexpectedly' >&2; exit 1; }
echo 'Route switch complete; nginx container retained'
