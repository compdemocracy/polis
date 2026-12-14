#!/usr/bin/env bash
# Acceptance test runner for the routing weights slice (Tests 01..15).
#
# Subcommands:
#   ci/local/test-routing-weights.sh package   [--cases 01,10]
#   ci/local/test-routing-weights.sh migration --shape json|jsonb [--cases 02..12]
#   ci/local/test-routing-weights.sh http      --shape json|jsonb --source-agree=+1 [--cases 12,13,14,15]
#
# Requires: docker, cargo, psql, python3. Uses existing PG 17 if
# POLIS_ROUTING_TEST_ADMIN_DSN is provided, otherwise starts a disposable
# `--cpus=2` postgres:17-alpine container on a free loopback port and removes
# it on EXIT.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

CMD="${1:-}"
shift || true

SHAPE="jsonb"
CASES=""
SOURCE_AGREE=""
PG_PORT="${POLIS_ROUTING_TEST_PG_PORT:-25875}"
PG_NAME="${POLIS_ROUTING_TEST_PG_NAME:-polis-rw-test-pg-$$}"
ADMIN_DSN="${POLIS_ROUTING_TEST_ADMIN_DSN:-}"
STARTED_PG=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --shape) SHAPE="$2"; shift 2 ;;
    --shape=*) SHAPE="${1#*=}"; shift ;;
    --cases) CASES="$2"; shift 2 ;;
    --cases=*) CASES="${1#*=}"; shift ;;
    --source-agree) SOURCE_AGREE="$2"; shift 2 ;;
    --source-agree=*) SOURCE_AGREE="${1#*=}"; shift ;;
    --port) PG_PORT="$2"; shift 2 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

case "$SHAPE" in
  json|jsonb) ;;
  *) echo "invalid --shape '$SHAPE' (must be json or jsonb)" >&2; exit 2 ;;
esac

cleanup() {
  if [[ "$STARTED_PG" -eq 1 ]]; then
    docker rm -f "$PG_NAME" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

ensure_pg() {
  if [[ -n "$ADMIN_DSN" ]]; then
    return 0
  fi
  docker run -d --name "$PG_NAME" --cpus=2 \
    -p "127.0.0.1:${PG_PORT}:5432" \
    -e POSTGRES_USER=postgres -e POSTGRES_HOST_AUTH_METHOD=trust \
    postgres:17-alpine -c max_connections=150 -c shared_preload_libraries=pg_stat_statements >/dev/null
  STARTED_PG=1
  for _ in $(seq 1 40); do
    if docker exec "$PG_NAME" psql -U postgres -c "SELECT 1" >/dev/null 2>&1; then
      sleep 1
      if docker exec "$PG_NAME" psql -U postgres -c "SELECT 1" >/dev/null 2>&1; then
        ADMIN_DSN="postgresql://postgres@127.0.0.1:${PG_PORT}/postgres"
        export POLIS_ROUTING_TEST_PG_CONTAINER="$PG_NAME"
        return 0
      fi
    fi
    sleep 0.3
  done
  echo "PostgreSQL 17 container failed to become ready" >&2
  exit 1
}

run_package() {
  echo "=== [package] Verify Compose & shell entry points + fail-closed build + two real packaged images ==="
  python3 - "$ROOT/docker-compose.yml" "$ROOT/docker-compose.test.yml" <<'PY'
import sys
dc = open(sys.argv[1]).read()
dct = open(sys.argv[2]).read()
assert dc.count("POLIS_VERSION: ${POLIS_VERSION:-}") == 8, "docker-compose.yml must pass POLIS_VERSION to all 8 delphi builds"
assert dc.count("version-context: .") == 8, "docker-compose.yml must pass version-context to all 8 delphi builds"
assert "POLIS_JOBS_ROUTING_BUILD_RANK" not in dc, "docker-compose.yml must not carry empty POLIS_JOBS_ROUTING_BUILD_RANK"
rov = open("docker-compose.routing-rank.yml").read()
assert "POLIS_JOBS_ROUTING_BUILD_RANK" in rov
assert dct.count("POLIS_VERSION: ${POLIS_VERSION:-}") == 2, "docker-compose.test.yml must pass POLIS_VERSION to both delphi builds"
assert dct.count("version-context: .") == 2, "docker-compose.test.yml must pass version-context to both delphi builds"
print("Compose checks OK (8/8 prod + 2/2 test blocks)")
PY

  python3 -m unittest discover -s ci/tls -p 'test_images.py'
  POLIS_MATH_QUEUE_ENV=math-2 POLIS_ROUTING_QUEUE_ENV=routing-2 POLIS_JOBS_ROUTING_BUILD_RANK=2053007 \
    docker compose --env-file /dev/null -f docker-compose.yml -f docker-compose.routing-rank.yml \
      --profile '*' config --no-env-resolution --format json | python3 -c '
import json, sys
services = json.load(sys.stdin)["services"]
scores = services["scores-worker"]["environment"]
assert scores["POLIS_JOBS_ROUTING_BUILD_RANK"] == "2053007"
assert scores["QUEUE_ENV"] == services["polis-api-shadow"]["environment"]["POLIS_API_ROUTING_WEIGHTS_ENV"] == "routing-2"
assert services["math-worker"]["environment"]["QUEUE_ENV"] == "math-2"
'
  echo "Explicit rollback override file (docker-compose.routing-rank.yml) render: PASS"

  old_img="polis-rw-pkg-old-$$:local"
  new_img="polis-rw-pkg-new-$$:local"
  test_img="polis-rw-pkg-test-$$:local"
  final_img="polis-rw-pkg-final-$$:local"
  pkg_net="polis-rw-pkg-net-$$"
  pkg_pg="polis-rw-pkg-pg-$$"

  pkg_cleanup() {
    docker rm -f "$pkg_pg" "polis-rw-run-$$" >/dev/null 2>&1 || true
    docker network rm "$pkg_net" >/dev/null 2>&1 || true
    docker rmi -f "$old_img" "$new_img" "$test_img" "$final_img" >/dev/null 2>&1 || true
    cleanup
  }
  trap pkg_cleanup EXIT

  echo "--- 1. Fail-closed check: omitting POLIS_VERSION in queue-rs-only build MUST fail ---"
  if docker build --no-cache --target polis-jobs --build-context queue-rs="$ROOT/queue-rs" \
      -f "$ROOT/delphi/Dockerfile" "$ROOT/delphi" >${TMPDIR:-/tmp}/polis_rw_failclosed_$$.log 2>&1; then
    echo "ERROR: build succeeded without POLIS_VERSION!" >&2
    rm -f "${TMPDIR:-/tmp}/polis_rw_failclosed_$$.log"
    exit 1
  fi
  grep -q "requires release version metadata" "${TMPDIR:-/tmp}/polis_rw_failclosed_$$.log"
  rm -f "${TMPDIR:-/tmp}/polis_rw_failclosed_$$.log"
  echo "Fail-closed build check: PASS"

  echo "--- 2. Build OLD (2.53.5 -> 2053005) and NEW (2.53.6 -> 2053006) polis-jobs images ---"
  docker build --target polis-jobs --build-context queue-rs="$ROOT/queue-rs" \
    --build-arg POLIS_VERSION=2.53.5 -t "$old_img" -f "$ROOT/delphi/Dockerfile" "$ROOT/delphi" >/dev/null
  docker build --target polis-jobs --build-context queue-rs="$ROOT/queue-rs" \
    --build-arg POLIS_VERSION=2.53.6 -t "$new_img" -f "$ROOT/delphi/Dockerfile" "$ROOT/delphi" >/dev/null

  echo "--- 3. Verify --target test and --target final with version-context (Compose default) ---"
  docker build --target test --build-context queue-rs="$ROOT/queue-rs" --build-context version-context="$ROOT" \
    --build-arg USE_CPU_TORCH=true -t "$test_img" -f "$ROOT/delphi/Dockerfile" "$ROOT/delphi" >/dev/null
  docker build --target final --build-context queue-rs="$ROOT/queue-rs" --build-context version-context="$ROOT" \
    --build-arg USE_CPU_TORCH=true -t "$final_img" -f "$ROOT/delphi/Dockerfile" "$ROOT/delphi" >/dev/null
  docker run --rm --entrypoint /usr/local/bin/polis-routing-jobs "$final_img" --version
  echo "Packaged --target test & --target final builds: PASS"

  echo "--- 4. Live 4-step packaged-image upgrade & rollback sequence (expected ticks: 1, 2, 2, 3) ---"
  (cd "$ROOT/queue-rs" && cargo build --locked -p polis-migrate >/dev/null)
  local mig_bin="${CARGO_TARGET_DIR:-$ROOT/queue-rs/target}/debug/polis-migrate"

  docker network create "$pkg_net" >/dev/null
  docker run -d --name "$pkg_pg" --network "$pkg_net" --cpus=2 \
    -p "127.0.0.1:$((PG_PORT + 1)):5432" \
    -e POSTGRES_USER=postgres -e POSTGRES_HOST_AUTH_METHOD=trust \
    postgres:17-alpine >/dev/null
  for _ in $(seq 1 40); do
    if docker exec "$pkg_pg" psql -U postgres -c "SELECT 1" >/dev/null 2>&1; then
      sleep 1
      if docker exec "$pkg_pg" psql -U postgres -c "SELECT 1" >/dev/null 2>&1; then break; fi
    fi
    sleep 0.3
  done

  docker exec "$pkg_pg" psql -U postgres -v ON_ERROR_STOP=1 -c "CREATE DATABASE pkg_test;" >/dev/null
  DATABASE_URL="postgresql://postgres@127.0.0.1:$((PG_PORT + 1))/pkg_test?sslmode=disable" \
    POLIS_MIGRATE_TRANSPORT=loopback \
    "$mig_bin" apply --dir "$ROOT/server/postgres/migrations" >/dev/null
  docker exec "$pkg_pg" psql -U postgres -d pkg_test -v ON_ERROR_STOP=1 -c "
    INSERT INTO public.users DEFAULT VALUES;
    INSERT INTO public.conversations(zid, owner, topic) SELECT 1, max(uid), 'pkg' FROM public.users;
    CREATE ROLE pkg_worker LOGIN;
    GRANT polis_queue_executor, polis_math_worker TO pkg_worker;
  " >/dev/null

  seed_pkg_tick() {
    local tk="$1"
    local ts="$2"
    docker exec -i "$pkg_pg" psql -U postgres -d pkg_test -v ON_ERROR_STOP=1 >/dev/null <<SQL
INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified)
VALUES (1, 'prod', '{"comment-priorities":{"1":2.0,"2":1.0},"tids":[1,2],"consensus":{"agree":[],"disagree":[]},"group-votes":{},"meta-tids":[],"mod-out":[],"n":2}'::jsonb, $ts, $tk, 1, $ts)
ON CONFLICT (zid, math_env) DO UPDATE SET math_tick = EXCLUDED.math_tick, modified = EXCLUDED.modified, last_vote_timestamp = EXCLUDED.last_vote_timestamp;
SQL
  }

  run_pkg_worker() {
    local img="$1"
    local expect_tick="$2"
    local extra_rank="${3:-}"
    local args=(
      -d --name "polis-rw-run-$$" --network "container:${pkg_pg}"
      -e POLIS_JOBS_ROUTING_WORKER=1
      -e "QUEUE_DATABASE_URL=postgresql://pkg_worker@127.0.0.1:5432/pkg_test"
      -e QUEUE_ENV=routing-pkg-env
      -e POLIS_JOBS_TRANSPORT=loopback
      -e POLIS_JOBS_POLL_SECONDS=1
      -e POLIS_JOBS_ROUTING_CONVERSATIONS=1
      -e 'POLIS_JOBS_ROUTING_RULES={"rule":"stored-weights/1","params":{},"terms":[]}'
      -e POLIS_JOBS_ROUTING_MATH_ENV=prod
    )
    if [[ -n "$extra_rank" ]]; then
      args+=(-e "POLIS_JOBS_ROUTING_BUILD_RANK=${extra_rank}")
    fi
    docker rm -f "polis-rw-run-$$" >/dev/null 2>&1 || true
    docker run "${args[@]}" "$img" /polis-routing-jobs >/dev/null
    if [[ "$expect_tick" == "STAY" ]]; then
      sleep 3.0
      local wlogs
      wlogs="$(docker logs "polis-rw-run-$$" 2>&1 || true)"
      echo "$wlogs" | grep -q "polis_jobs math started" || { echo "lower-rank worker never started: $wlogs" >&2; exit 1; }
      echo "$wlogs" | grep -q "admitting routing_weights" || { echo "lower-rank worker never configured admission: $wlogs" >&2; exit 1; }
    else
      local ok=0
      for _ in $(seq 1 40); do
        local cur
        cur="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT COALESCE((SELECT order_key::text FROM public.math_routing_weights WHERE env='routing-pkg-env' AND zid=1), 'none')")"
        if [[ "$cur" == "$expect_tick" ]]; then ok=1; break; fi
        sleep 0.25
      done
      if [[ "$ok" -ne 1 ]]; then
        docker logs "polis-rw-run-$$" >&2 || true
        exit 1
      fi
    fi
    docker rm -f "polis-rw-run-$$" >/dev/null 2>&1 || true
  }

  seed_pkg_tick 1 1000
  run_pkg_worker "$old_img" 1
  local t1 r1 t2 r2 t3 r3 t4 r4
  t1="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT order_key FROM public.math_routing_weights WHERE env='routing-pkg-env' AND zid=1")"
  r1="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT build_rank FROM public.math_routing_heads WHERE env='routing-pkg-env' AND zid=1")"

  seed_pkg_tick 2 2000
  run_pkg_worker "$new_img" 2
  t2="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT order_key FROM public.math_routing_weights WHERE env='routing-pkg-env' AND zid=1")"
  r2="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT build_rank FROM public.math_routing_heads WHERE env='routing-pkg-env' AND zid=1")"

  seed_pkg_tick 3 3000
  run_pkg_worker "$old_img" STAY
  t3="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT order_key FROM public.math_routing_weights WHERE env='routing-pkg-env' AND zid=1")"
  r3="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT build_rank FROM public.math_routing_heads WHERE env='routing-pkg-env' AND zid=1")"

  run_pkg_worker "$old_img" 3 2053007
  t4="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT order_key FROM public.math_routing_weights WHERE env='routing-pkg-env' AND zid=1")"
  r4="$(docker exec "$pkg_pg" psql -XAtq -U postgres -d pkg_test -c "SELECT build_rank FROM public.math_routing_heads WHERE env='routing-pkg-env' AND zid=1")"

  echo "PACKAGED_4STEP ticks=[$t1, $t2, $t3, $t4] ranks=[$r1, $r2, $r3, $r4]"
  [[ "$t1,$t2,$t3,$t4" == "1,2,2,3" ]]
  [[ "$r1,$r2,$r3,$r4" == "2053005,2053006,2053006,2053007" ]]
  echo "PACKAGE ACCEPTANCE (01, 10): PASS"
}

run_migration() {
  ensure_pg
  echo "=== [migration] shape=${SHAPE} cases=${CASES:-all} ==="
  (cd "$ROOT/queue-rs" && cargo build --locked -p polis-migrate >/dev/null)
  local mig_bin="${CARGO_TARGET_DIR:-$ROOT/queue-rs/target}/debug/polis-migrate"

  if [[ -z "$CASES" || ",$CASES," == *",08,"* ]]; then
    python3 "$ROOT/ci/local/routing_weights_migration_bench.py" \
      --admin-dsn "${ADMIN_DSN}?sslmode=disable" \
      --mig-dir "$ROOT/server/postgres/migrations" \
      --mig-bin "$mig_bin" \
      --shape "$SHAPE"
  fi

  if [[ -z "$CASES" || "$CASES" != "08" ]]; then
    export POLIS_JOBS_TEST_DATABASE_URL="$ADMIN_DSN"
    export POLIS_TEST_MATH_MAIN_SHAPE="$SHAPE"
    (cd "$ROOT/queue-rs" && cargo build --locked -p polis-queue-adapter --bin polis-jobs)
    export POLIS_MATH_JOBS_BIN="${CARGO_TARGET_DIR:-$ROOT/queue-rs/target}/debug/polis-jobs"
    (cd "$ROOT/queue-rs" && cargo test --locked -p polis-math-routing --features jobs-integration --test weights_slice_races -- --include-ignored --test-threads=1)
    (cd "$ROOT/queue-rs" && cargo test --locked -p polis-math-routing --features jobs-integration --test run -- --test-threads=1)
  fi
  echo "MIGRATION ACCEPTANCE (${SHAPE}): PASS"
}

run_http() {
  if [[ "$SOURCE_AGREE" != "+1" ]]; then
    echo "ERROR: http mode requires explicit --source-agree=+1 for public biodiversity CSV import" >&2
    exit 2
  fi
  ensure_pg
  echo "=== [http] shape=${SHAPE} source_agree=${SOURCE_AGREE} cases=${CASES:-all} ==="
  (cd "$ROOT/queue-rs" && cargo build --locked -p polis-math-routing --bin polis-routing-jobs >/dev/null)
  export POLIS_ROUTING_JOBS_BIN="${CARGO_TARGET_DIR:-$ROOT/queue-rs/target}/debug/polis-routing-jobs"
  export POLIS_API_TEST_DATABASE_URL="${ADMIN_DSN}?sslmode=disable"
  export POLIS_API_TEST_MATH_MAIN_SHAPE="$SHAPE"
  export POLIS_TEST_MATH_MAIN_SHAPE="$SHAPE"
  export POLIS_TEST_SOURCE_AGREE="$SOURCE_AGREE"

  cd "$ROOT/queue-rs"
  if [[ -z "$CASES" || ",$CASES," == *",12,"* || ",$CASES," == *",13,"* ]]; then
    cargo test --locked -p polis-api --features db-tests --bin polis-api routing_weights::load_database_tests:: -- --test-threads=1
    cargo test --locked -p polis-api --features db-tests --bin polis-api no_lookup_misses_for_elapsed_time -- --test-threads=1
  fi
  if [[ -z "$CASES" || ",$CASES," == *",14,"* ]]; then
    cargo test --locked -p polis-api --features db-tests --bin polis-api next_comment::stored_weights_tests:: -- --test-threads=1
    cargo test --locked -p polis-api --features db-tests --bin polis-api post_votes::stored_weights_tests::acceptance_14_biodiversity_and_six_convs_1000_draws_all_four_switches -- --exact --nocapture --test-threads=1
  fi
  if [[ -z "$CASES" || ",$CASES," == *",15,"* ]]; then
    if [[ -n "${POLIS_TEST_PROXY_PORT:-}" ]]; then
      # Three consecutive loopback ports, psycopg2, installed server dependencies
      # and a local nginx image with host.docker.internal access.
      export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/queue-rs/target}"
      cargo build --locked -p polis-api --bin polis-api
      cargo build --locked -p polis-queue-adapter --bin polis-jobs
      cargo test --locked -p polis-api --features db-tests --bin polis-api test_proxy_participation -- --ignored --nocapture --test-threads=1
    fi
    cargo test --locked -p polis-api --features db-tests --bin polis-api slower_reads_cannot_occupy_next_statement_slots -- --test-threads=1
    cargo test --locked -p polis-api --features db-tests --bin polis-api post_votes::stored_weights_tests::acceptance_15_isolation_under_parked_pools_and_comparative_benchmark -- --exact --nocapture --test-threads=1
  fi
  echo "HTTP ACCEPTANCE (${SHAPE}, source_agree=${SOURCE_AGREE}): PASS"
}

case "$CMD" in
  package) run_package ;;
  migration) run_migration ;;
  http) run_http ;;
  *)
    echo "Usage: $0 {package|migration|http} [--shape json|jsonb] [--cases ...] [--source-agree=+1]" >&2
    exit 2
    ;;
esac
