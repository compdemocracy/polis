#!/usr/bin/env bash
. "$(dirname "$0")/runtime.sh"

# No arguments runs the complete serial check. A single part does not replace the full check.
part=all
if [ "$#" -ne 0 ]; then
  if [ "$#" -ne 2 ] || [ "$1" != --part ]; then
    echo "Usage: $0 [--part native|images|routing|shadow]" >&2
    exit 2
  fi
  case "$2" in
    native|images|routing|shadow) part="$2" ;;
    *) echo "Unknown polis-api part" >&2; exit 2 ;;
  esac
fi
selected() { [ "$part" = all ] || [ "$part" = "$1" ]; }

if selected native; then
# polis-api draws from stored weights and never computes them: no crate that
# evaluates a routing rule (polis-routing-equation, polis-routing-plan) may be
# in its dependency tree, normal, build or dev, and no .rs or Cargo.toml file
# under queue-rs/polis-api may name one (its README is left out: it names the
# crates in prose). tests/no_rule_evaluation_crate.rs makes the first check
# again from Cargo.lock. Nor may a polis-api .rs file call the draw crate's
# three hidden constructors, which only the equation crate may use: they
# make a map or a provenance that says a rule made the weights.
(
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
python3 "$CHECK_ROOT/ci/vendor_postgres.py"
python3 -m unittest discover -s "$CHECK_ROOT/ci" -p test_vendor_postgres.py -v
fi
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_API_TEST_DATABASE_URL POLIS_AUTH_TEST_DATABASE_URL POLIS_API_OLDER_TEST_DATABASE_URL IMPORTANCE_PG_PORT IMPORTANCE_API_PORT IMPORTANCE_OFF_PORT X54_NGINX_PORT X54_FILES_PORT SHADOW_STACK_PORT SHADOW_STACK_TLS_PORT
GITHUB_SHA="${GITHUB_SHA:-$(git rev-parse --verify HEAD)}"
export GITHUB_SHA
if selected native; then
 : "${POLIS_API_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"
: "${POLIS_AUTH_TEST_DATABASE_URL:?provide the authority test database}"
fi
export POLIS_API_TEST_IMAGE="${POLIS_API_TEST_IMAGE:-polis-api:ci}"
export IMPORTANCE_API_IMAGE="${IMPORTANCE_API_IMAGE:-$POLIS_API_TEST_IMAGE}"
export POLIS_VERSION_SERVER_IMAGE="${POLIS_VERSION_SERVER_IMAGE:-polis-version-server:ci}"
export IMPORTANCE_PROJECT="${IMPORTANCE_PROJECT:-statement-importance-ci}"
export IMPORTANCE_PG_PORT="${IMPORTANCE_PG_PORT:-25463}"
export IMPORTANCE_API_PORT="${IMPORTANCE_API_PORT:-25464}"
export IMPORTANCE_OFF_PORT="${IMPORTANCE_OFF_PORT:-25465}"
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_API_TEST_DATABASE_URL POLIS_AUTH_TEST_DATABASE_URL POLIS_API_OLDER_TEST_DATABASE_URL IMPORTANCE_PG_PORT IMPORTANCE_API_PORT IMPORTANCE_OFF_PORT X54_NGINX_PORT X54_FILES_PORT SHADOW_STACK_PORT SHADOW_STACK_TLS_PORT
if selected images; then
check_project "$IMPORTANCE_PROJECT"
export SHADOW_STACK_PROJECT="${SHADOW_STACK_PROJECT:-shadow-stack-ci}"
check_project "$SHADOW_STACK_PROJECT"
fi

if selected native; then
(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
)

(
  cd "$CHECK_ROOT/queue-rs"
  cargo fmt -p polis-api --check
)

(
  cd "$CHECK_ROOT/queue-rs"
  cargo clippy --locked -p polis-api --all-targets -- -D warnings
  cargo clippy --locked -p polis-api --all-targets --features db-tests,paused-clock-tests -- -D warnings
)

(
  cd "$CHECK_ROOT/queue-rs"
  export POLIS_API_TEST_DATABASE_URL
  export POLIS_AUTH_TEST_DATABASE_URL
  # Keep aggregate test pools below PostgreSQL's default connection limit.
  # Pin this here so local and hosted checks use the same database budget.
  export RUST_TEST_THREADS=2
  if [ -n "${POLIS_API_OLDER_TEST_DATABASE_URL:-}" ]; then
    # Two isolated PostgreSQL 17 servers allow both database shapes to run
    # concurrently with disjoint fault-injection port windows and unchanged
    # per-process test thread counts.
    cargo test --locked -p polis-api --features db-tests,paused-clock-tests --no-run
    cargo build --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape
    cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- remove
    older_log="$(mktemp)"
    (
      export POLIS_API_TEST_DATABASE_URL="$POLIS_API_OLDER_TEST_DATABASE_URL"
      export POLIS_AUTH_TEST_DATABASE_URL="$POLIS_API_OLDER_TEST_DATABASE_URL"
      export P027_PORT_MIN="${POLIS_API_OLDER_P027_PORT_MIN:-25940}"
      export P027_PORT_MAX="${POLIS_API_OLDER_P027_PORT_MAX:-25949}"
      trap 'cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- remove' EXIT
      cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- install
      POLIS_API_TEST_DATABASE_SHAPE=older cargo test --locked -p polis-api --features db-tests,paused-clock-tests
    ) >"$older_log" 2>&1 &
    older_pid=$!
    ordinary_status=0
    cargo test --locked -p polis-api --features db-tests,paused-clock-tests || ordinary_status=$?
    older_status=0
    wait "$older_pid" || older_status=$?
    cat "$older_log"
    rm -f "$older_log"
    if [ "$ordinary_status" -ne 0 ] || [ "$older_status" -ne 0 ]; then
      exit 1
    fi
  else
    # The first pass runs on test databases as PostgreSQL creates them. An
    # interrupted earlier run may have left the second pass's shape installed.
    cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- remove
    cargo test --locked -p polis-api --features db-tests,paused-clock-tests
  fi
  POLIS_API_TEST_FEATURES=db-tests,paused-clock-tests node polis-api/conformance/unlisted-vote-exit.mjs
  # Compare timely replies with full selections from the same run. Execute
  # the optimized queue test in both local and hosted CI.
  cargo test --release --locked -p polis-api --features db-tests --bin polis-api sustained_votes_keep_delivering -- --nocapture
)

if [ -z "${POLIS_API_OLDER_TEST_DATABASE_URL:-}" ]; then
  (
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
    trap 'cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- remove' EXIT
    cargo run --locked -p polis-api --features db-tests,paused-clock-tests --example older_database_shape -- install
    POLIS_API_TEST_DATABASE_SHAPE=older cargo test --locked -p polis-api --features db-tests,paused-clock-tests
  )
fi

(
  cd "$CHECK_ROOT/queue-rs"
  cargo build --locked --release -p polis-api
)
fi

if selected images; then
(
  cd "$CHECK_ROOT/queue-rs"
  docker build --build-arg GIT_HASH="$GITHUB_SHA" -t "$POLIS_API_TEST_IMAGE" -f polis-api/Dockerfile ..
)

(
  cd "$CHECK_ROOT/."
  docker build --build-arg GIT_HASH="$GITHUB_SHA" -t "$POLIS_VERSION_SERVER_IMAGE" -f server/Dockerfile .
  python3 queue-rs/polis-api/conformance/version-images.py --node-image "$POLIS_VERSION_SERVER_IMAGE" --rust-image "$POLIS_API_TEST_IMAGE"
)

(
  cd "$CHECK_ROOT/."
  bash queue-rs/polis-api/conformance/image-start.sh
  python3 -m unittest discover -s scripts/tests -p test_api_health.py -v
)
fi

if selected routing; then
(
  cd "$CHECK_ROOT/."
  queue-rs/polis-api/conformance/nginx-routing.sh
)
fi

if selected shadow; then
(
  cd "$CHECK_ROOT/."
  # The vote shadow's behaviour in every failure mode. Its load series
  # (--load) measures latency and runs on a quiet box.
  queue-rs/polis-api/conformance/nginx-shadow.sh
)
fi

if selected images; then
(
  cd "$CHECK_ROOT/."
  # The shadow service as docker-compose.yml defines it, with the override
  # the web deploy writes, behind nginx and beside the Node image built above
  # and a database built from the migrations: started without and with the
  # comment observer's switch, paused and stopped, under real comments.
  SHADOW_STACK_SERVER_IMAGE="$POLIS_VERSION_SERVER_IMAGE" queue-rs/polis-api/conformance/shadow-stack.sh
)

(
  cd "$CHECK_ROOT/."
  export COMPOSE_PROJECT_NAME="$IMPORTANCE_PROJECT"
  export POLIS_RECOVERY_PG_PORT="$IMPORTANCE_PG_PORT"
  export IMPORTANCE_API_PORT="${IMPORTANCE_API_PORT:-${IMPORTANCE_API_PORT}}"
  export IMPORTANCE_OFF_PORT="${IMPORTANCE_OFF_PORT:-${IMPORTANCE_OFF_PORT}}"
  queue-rs/polis-api/conformance/statement-importance-run.sh
)
fi
