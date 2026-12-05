#!/usr/bin/env bash
# Linux CFS test: two separate server quotas, clients outside both quotas.
# Run alone on a quiet host. build prepares the release test binary; run uses
# it without compilation. All resources belong to the caller's Compose project.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
: "${COMPOSE_PROJECT_NAME:?set a unique project name}"
: "${CARGO_TARGET_DIR:?set a dedicated absolute target directory}"
case "$CARGO_TARGET_DIR" in /*) ;; *) echo 'target must be an absolute path' >&2; exit 2;; esac
case "$COMPOSE_PROJECT_NAME" in *[!a-z0-9_-]*|'') echo 'invalid project name' >&2; exit 2;; esac
mode=${1:-run}
mkdir -p "$CARGO_TARGET_DIR"
work=$(mktemp -d "$CARGO_TARGET_DIR/isolation.XXXXXX")
export ISOLATION_ROOT="$root" ISOLATION_TARGET="$CARGO_TARGET_DIR"
cat > "$work/compose.yml" <<'YAML'
services:
  build:
    image: rust:1.98.1-slim-bookworm
    working_dir: /src/queue-rs
    environment:
      CARGO_TARGET_DIR: /target
    volumes:
      - ${ISOLATION_ROOT}:/src:ro
      - ${ISOLATION_TARGET}:/target
    command: [bash, -ec, 'apt-get update -qq && apt-get install -y -qq --no-install-recommends pkg-config libssl-dev python3 ca-certificates && cargo test --release --locked -p polis-api --features db-tests --no-run --message-format=json > /target/build.json && python3 -c ''import json,pathlib,shutil; rows=[json.loads(l) for l in pathlib.Path("/target/build.json").read_text().splitlines()]; bins=[r["executable"] for r in rows if r.get("reason")=="compiler-artifact" and r.get("target",{}).get("name")=="polis-api" and r.get("profile",{}).get("test") and r.get("executable")]; assert len(bins)==1,bins; shutil.copy2(bins[0],"/target/isolation-test")''']
  postgres:
    image: postgres:17.11
    environment:
      POSTGRES_HOST_AUTH_METHOD: trust
    command: [postgres, -c, max_connections=200]
    healthcheck:
      test: [CMD-SHELL, pg_isready -U postgres]
      interval: 1s
      timeout: 3s
      retries: 30
  general: &server
    image: rust:1.98.1-slim-bookworm
    cpus: 0.5
    mem_limit: 512m
    volumes:
      - ${ISOLATION_TARGET}:/target:ro
    environment: &server_env
      POLIS_API_TEST_DATABASE_URL: postgres://postgres@postgres:5432/postgres
      POLIS_API_SATURATION_SERVE: 0.0.0.0:7300
    depends_on:
      postgres:
        condition: service_healthy
    command: [/target/isolation-test, connection_bounds_topic_map_saturation_keeps_participation_latency, --test-threads=1, --nocapture]
  participation:
    <<: *server
    environment:
      <<: *server_env
      POLIS_API_SATURATION_PARTICIPATION_ONLY: '1'
  clients:
    image: rust:1.98.1-slim-bookworm
    volumes:
      - ${ISOLATION_TARGET}:/target:ro
    environment:
      POLIS_API_SATURATION_TARGET: participation:7300
      POLIS_API_SATURATION_FLOOD_TARGET: general:7300
    command: [/target/isolation-test, connection_bounds_topic_map_saturation_keeps_participation_latency, --test-threads=1, --nocapture]
YAML
compose=(docker compose -p "$COMPOSE_PROJECT_NAME" -f "$work/compose.yml")
cleanup() {
  "${compose[@]}" logs --no-color > "$CARGO_TARGET_DIR/isolation-services.log" 2>&1 || true
  "${compose[@]}" down -v --remove-orphans
  rm -rf "$work"
}
trap cleanup EXIT
ulimit -n 10240
if [[ "$mode" = build ]]; then
  "${compose[@]}" run --rm build
elif [[ "$mode" = run ]]; then
  test -x "$CARGO_TARGET_DIR/isolation-test"
  "${compose[@]}" up -d general participation
  "${compose[@]}" run --rm clients
else
  echo 'usage: test-participation-isolation.sh build|run' >&2
  exit 2
fi
