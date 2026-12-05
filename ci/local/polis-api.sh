#!/usr/bin/env bash
# One ordered inventory serves the whole check and each independent shard.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
shard=all
list=0
case "${1:-}" in
  '') [ "$#" = 0 ] || exit 2 ;;
  --shard) [ "$#" = 2 ] || exit 2; shard="$2" ;;
  --list) [ "$#" -le 2 ] || exit 2; list=1; shard="${2:-all}" ;;
  *) echo "usage: $0 [--shard NAME | --list [NAME]]" >&2; exit 2 ;;
esac
case "$shard" in
  all|format|clippy|clippy-db|db-current|sustained-votes|db-older|images|nginx-routing|shadow-failures) ;;
  *) echo "Unknown API shard: $shard" >&2; exit 2 ;;
esac
inventory() {
  awk -F '\t' -v shard="$shard" '!/^#/ && NF && (shard == "all" || $2 == shard)' "$here/polis-api-steps.tsv"
}
plan="$(inventory)"
[ -n "$plan" ] || { echo "Empty API step inventory" >&2; exit 2; }
if [ "$list" = 1 ]; then printf '%s\n' "$plan"; exit; fi
. "$here/runtime.sh"
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_API_TEST_DATABASE_URL POLIS_AUTH_TEST_DATABASE_URL IMPORTANCE_PG_PORT IMPORTANCE_API_PORT IMPORTANCE_OFF_PORT X54_NGINX_PORT X54_FILES_PORT SHADOW_STACK_PORT SHADOW_STACK_TLS_PORT
GITHUB_SHA="${GITHUB_SHA:-$(git rev-parse --verify HEAD)}"
export GITHUB_SHA
export POLIS_API_TEST_IMAGE="${POLIS_API_TEST_IMAGE:-polis-api:ci}"
export IMPORTANCE_API_IMAGE="${IMPORTANCE_API_IMAGE:-$POLIS_API_TEST_IMAGE}"
export POLIS_VERSION_SERVER_IMAGE="${POLIS_VERSION_SERVER_IMAGE:-polis-version-server:ci}"
export IMPORTANCE_PROJECT="${IMPORTANCE_PROJECT:-statement-importance-ci}"
export IMPORTANCE_PG_PORT="${IMPORTANCE_PG_PORT:-25463}"
export IMPORTANCE_API_PORT="${IMPORTANCE_API_PORT:-25464}"
export IMPORTANCE_OFF_PORT="${IMPORTANCE_OFF_PORT:-25465}"
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_API_TEST_DATABASE_URL POLIS_AUTH_TEST_DATABASE_URL IMPORTANCE_PG_PORT IMPORTANCE_API_PORT IMPORTANCE_OFF_PORT X54_NGINX_PORT X54_FILES_PORT SHADOW_STACK_PORT SHADOW_STACK_TLS_PORT

export SHADOW_STACK_PROJECT="${SHADOW_STACK_PROJECT:-shadow-stack-ci}"


case "$shard" in
  all)
    : "${POLIS_API_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"
    : "${POLIS_AUTH_TEST_DATABASE_URL:?provide the authority test database}"
    ;;
  db-current|db-older|sustained-votes)
    export POLIS_API_CHECK_PG_PORT="${POLIS_API_CHECK_PG_PORT:-25460}"
    python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_API_CHECK_PG_PORT
    pg_name="${COMPOSE_PROJECT_NAME:-polis-api-check-$$}-$shard-pg"
    check_absent container "$pg_name"
    pg_id=""
    cleanup_pg() {
      if [ -n "$pg_id" ]; then docker rm -fv "$pg_id" >/dev/null; fi
    }
    trap cleanup_pg EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    pg_id="$(docker run -d --name "$pg_name" \
      -e POSTGRES_USER=postgres -e POSTGRES_DB=polis_api_test \
      -e POSTGRES_HOST_AUTH_METHOD=trust \
      -p "127.0.0.1:$POLIS_API_CHECK_PG_PORT:5432" postgres:17-alpine)"
    ready=0
    for ((attempt=0; attempt<30; attempt++)); do
      if docker exec "$pg_id" pg_isready -U postgres -d polis_api_test >/dev/null; then ready=1; break; fi
      sleep 2
    done
    [ "$ready" = 1 ] || { docker logs "$pg_id" >&2; exit 1; }
    export POLIS_API_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:$POLIS_API_CHECK_PG_PORT/polis_api_test"
    export POLIS_AUTH_TEST_DATABASE_URL="$POLIS_API_TEST_DATABASE_URL"
    ;;
esac
if [ "$shard" = all ] || [ "$shard" = images ]; then
  check_project "$IMPORTANCE_PROJECT"
  check_project "$SHADOW_STACK_PROJECT"
fi

step_dependency_rule() (
  cd "$CHECK_ROOT/queue-rs"
  TREE="$(cargo tree --locked -p polis-api -e normal,build,dev --prefix none)"
  if grep -Eq '^polis-routing-(equation|plan) ' <<<"$TREE"; then
    echo 'check-polis-api: polis-api depends on a crate that computes routing weights' >&2
    exit 1
  fi
  if grep -rlE 'polis[-_]routing[-_](equation|plan)' polis-api --include='*.rs' --include=Cargo.toml; then
    echo 'check-polis-api: a polis-api source or manifest names a crate that computes routing weights' >&2
    exit 1
  fi
  if grep -rnE 'StoredWeights[[:space:]]*::[[:space:]]*computed|CorrectedProvenance[[:space:]]*::[[:space:]]*from_parts|HistoricalProvenance[[:space:]]*::[[:space:]]*new' polis-api --include='*.rs'; then
    echo 'check-polis-api: a polis-api source calls a hidden constructor that only the equation crate may call' >&2
    exit 1
  fi
  echo 'dependency rule: polis-api reaches no crate that computes routing weights'
)

step_vendor_postgres() (
  python3 "$CHECK_ROOT/ci/vendor_postgres.py"
)

step_vendor_tests() (
  python3 -m unittest discover -s "$CHECK_ROOT/ci" -p test_vendor_postgres.py -v
)

step_toolchain() (
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
)

step_format() (
  cd "$CHECK_ROOT/queue-rs"
  cargo fmt -p polis-api --check
)

step_clippy() (
  cd "$CHECK_ROOT/queue-rs"
  cargo clippy --locked -p polis-api --all-targets -- -D warnings
)

step_clippy_db() (
  cd "$CHECK_ROOT/queue-rs"
  cargo clippy --locked -p polis-api --all-targets --features db-tests -- -D warnings
)

step_db_current() (
  cd "$CHECK_ROOT/queue-rs"
  export POLIS_API_TEST_DATABASE_URL
  export POLIS_AUTH_TEST_DATABASE_URL
  # Keep aggregate test pools below PostgreSQL's default connection limit.
  # Pin this here so local and hosted checks use the same database budget.
  export RUST_TEST_THREADS=2
  # The first pass runs on test databases as PostgreSQL creates them. An
  # interrupted earlier run may have left the second pass's shape installed.
  cargo run --locked -p polis-api --example older_database_shape -- remove
  cargo test --locked -p polis-api --features db-tests
)

step_sustained_votes() (
  cd "$CHECK_ROOT/queue-rs"
  export RUST_TEST_THREADS=2
  # Compare timely replies with full selections from the same run. Execute
  # the optimized queue test in both local and hosted CI.
  cargo test --release --locked -p polis-api --features db-tests sustained_votes_keep_delivering -- --nocapture
)

step_db_older() (
  cd "$CHECK_ROOT/queue-rs"
  export POLIS_API_TEST_DATABASE_URL
  export POLIS_AUTH_TEST_DATABASE_URL
  export RUST_TEST_THREADS=2
  # The second pass: the same tests, unchanged, on test databases in the shape
  # of an installation whose database predates the migrations (json math
  # documents, another column order, a few other columns). While
  # polis-api/tests/older_database_shape.sql is installed in the test
  # database and in template1, the tables it lists take that shape as the
  # tests create them. It is removed again whatever the tests answer.
  trap 'cargo run --locked -p polis-api --example older_database_shape -- remove' EXIT
  cargo run --locked -p polis-api --example older_database_shape -- install
  POLIS_API_TEST_DATABASE_SHAPE=older cargo test --locked -p polis-api --features db-tests
)

step_release() (
  cd "$CHECK_ROOT/queue-rs"
  cargo build --locked --release -p polis-api
)

step_api_image() (
  cd "$CHECK_ROOT/queue-rs"
  docker build --build-arg GIT_HASH="$GITHUB_SHA" -t "$POLIS_API_TEST_IMAGE" -f polis-api/Dockerfile ..
)

step_version_images() (
  cd "$CHECK_ROOT/."
  docker build --build-arg GIT_HASH="$GITHUB_SHA" -t "$POLIS_VERSION_SERVER_IMAGE" -f server/Dockerfile .
  python3 queue-rs/polis-api/conformance/version-images.py --node-image "$POLIS_VERSION_SERVER_IMAGE" --rust-image "$POLIS_API_TEST_IMAGE"
)

step_startup_health() (
  cd "$CHECK_ROOT/."
  bash queue-rs/polis-api/conformance/image-start.sh
  python3 -m unittest discover -s scripts/tests -p test_api_health.py -v
)

step_nginx_routing() (
  cd "$CHECK_ROOT/."
  queue-rs/polis-api/conformance/nginx-routing.sh
)

step_shadow_failures() (
  cd "$CHECK_ROOT/."
  # The vote shadow's behaviour in every failure mode. Its load series
  # (--load) measures latency and runs on a quiet box.
  queue-rs/polis-api/conformance/nginx-shadow.sh
)

step_shadow_stack() (
  cd "$CHECK_ROOT/."
  # The shadow service as docker-compose.yml defines it, with the override
  # the web deploy writes, behind nginx and beside the Node image built above
  # and a database built from the migrations: started without and with the
  # comment observer's switch, paused and stopped, under real comments.
  SHADOW_STACK_SERVER_IMAGE="$POLIS_VERSION_SERVER_IMAGE" queue-rs/polis-api/conformance/shadow-stack.sh
)

step_statement_importance() (
  cd "$CHECK_ROOT/."
  export COMPOSE_PROJECT_NAME="$IMPORTANCE_PROJECT"
  export POLIS_RECOVERY_PG_PORT="$IMPORTANCE_PG_PORT"
  export IMPORTANCE_API_PORT="${IMPORTANCE_API_PORT:-${IMPORTANCE_API_PORT}}"
  export IMPORTANCE_OFF_PORT="${IMPORTANCE_OFF_PORT:-${IMPORTANCE_OFF_PORT}}"
  queue-rs/polis-api/conformance/statement-importance-run.sh
)

# Keep the inventory off stdin: Docker and other child commands may read it.
while IFS=$'\t' read -r step owner description <&3; do
  printf 'CHECK_POLIS_API_STEP\tstart\t%s\n' "$step"
  "step_${step//-/_}" 3<&-
  printf 'CHECK_POLIS_API_STEP\tpass\t%s\n' "$step"
done 3<<< "$plan"
