#!/usr/bin/env bash
. "$(dirname "$0")/runtime.sh"
python3 ci/check_graph_registry.py
python3 -m unittest discover -s ci -p test_graph_registry.py
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_JOBS_TEST_DATABASE_URL
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_JOBS_TEST_DATABASE_URL
: "${POLIS_JOBS_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
)

(
  cd "$CHECK_ROOT/queue-rs"
  cargo clippy --locked --all-targets -- -D warnings
  cargo clippy --locked --all-targets --features jobs-integration,graph-test-models -- -D warnings
)

(
  cd "$CHECK_ROOT/queue-rs"
  cargo test --locked
)

(
  cd "$CHECK_ROOT/queue-rs"
  export POLIS_JOBS_TEST_DATABASE_URL
  export POLIS_JOBS_TEST_PYTHON="${POLIS_JOBS_TEST_PYTHON:-python3}"
  cargo test --locked --features jobs-integration,graph-test-models --test jobs_integration -- --test-threads 4
  # The Delphi shadow's scheduler: what it admits, and that its sessions never
  # make a vote, a comment or the next comment wait.
  cargo test --locked --features jobs-integration,graph-test-models --test delphi_shadow -- --test-threads 2
  # The topic map a run stores: the backfill command reads a run stored
  # through the release's writer functions and writes the step's bytes.
  # Also covers report/blocs capture, immutable atoms and derived publication.
  cargo test --locked -p polis-topic-map --features db-tests --test from_run_database
  # The math worker: the stored math state, the due query and admission, the
  # worker mode, the three math steps and the line that compares each update
  # with the Python engine's document. The steps' tests compare each
  # stored result with the crate's math-chain binary, run as a process; a
  # test can only find its own package's binaries, so it is built here and
  # named from cargo's own target directory (CARGO_TARGET_DIR, when set,
  # included). The participation load test's fast check holds its statements
  # to the Rust routes' sources; its loaded test is ignored here and run by
  # hand (its header says how).
  cargo build --locked -p polis-pca-kmeans --bin math-chain
  TARGET_DIR="$(cargo metadata --locked --format-version 1 --no-deps | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
  export POLIS_MATH_CHAIN_BIN="$TARGET_DIR/debug/math-chain"
  cargo test --locked --features jobs-integration,graph-test-models \
    --test math_capture --test math_chains --test math_worker --test math_steps \
    --test math_observation --test math_participation_load -- --test-threads 4
  cargo test --locked --features jobs-integration --test math_finish_prune_deadlock -- --test-threads=1
  cargo test --locked --features jobs-integration --test math_retention_runtime -- --test-threads=2
  # Vote factors share the queue test cluster. Run the worker and marks
  # tests serially because the migrations create cluster-wide roles.
  cargo fmt -p polis-vote-factors --check
  cargo clippy --locked -p polis-vote-factors --all-targets -- -D warnings
  cargo clippy --locked -p polis-vote-factors --all-targets --features jobs-integration -- -D warnings
  cargo test --locked -p polis-vote-factors
  # Compile the inventory first so it can capture connections straight after
  # fixture teardown. Run it even if a fixture failed and keep the first error.
  cargo test --locked -p polis-vote-factors --features jobs-integration --test cluster --no-run
  factors_status=0
  cargo test --locked -p polis-vote-factors --features jobs-integration --test worker --test marks -- --test-threads=1 || factors_status=$?
  cluster_status=0
  cargo test --locked -p polis-vote-factors --features jobs-integration --test cluster -- --nocapture || cluster_status=$?
  if (( factors_status )); then exit "$factors_status"; fi
  if (( cluster_status )); then exit "$cluster_status"; fi
  # The comment scores' due query and admission (their own crate), on the same
  # database: their tests are built and run only with this feature.
  cargo clippy --locked -p polis-math-routing --all-targets --features jobs-integration -- -D warnings
  cargo test --locked -p polis-math-routing --features jobs-integration -- --test-threads 4
  # Keep the worker's database alive while the API test reads its publication.
  cargo test --locked -p polis-math-routing --features jobs-integration --test run -- --ignored --exact paired::published_pair_reaches_the_api_loader --nocapture
  cargo test --locked -p polis-math-routing --features jobs-integration --test run -- --ignored --exact published_stored_weights_reach_the_vote_reply --nocapture
)
