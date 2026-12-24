#!/usr/bin/env bash
# The topic comparison probe's reader (queue-rs/polis-topic-probe-reader):
# formatting, Clippy, its tests (the database tests on a throwaway
# PostgreSQL 17 given by POLIS_JOBS_TEST_DATABASE_URL), and that it stays out
# of production: no package of the workspace depends on it and no Dockerfile
# names it.
. "$(dirname "$0")/runtime.sh"
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_JOBS_TEST_DATABASE_URL
: "${POLIS_JOBS_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-topic-probe-reader --check
  cargo clippy --locked -p polis-topic-probe-reader --all-targets -- -D warnings
  cargo clippy --locked -p polis-topic-probe-reader --all-targets --features db-tests -- -D warnings
  cargo test --locked -p polis-topic-probe-reader
  export POLIS_JOBS_TEST_DATABASE_URL
  export POLIS_JOBS_TEST_PYTHON="${POLIS_JOBS_TEST_PYTHON:-python3}"
  cargo test --locked -p polis-topic-probe-reader --features db-tests --test from_rows --test scratch -- --test-threads 2

  cargo metadata --format-version 1 --locked --all-features | python3 -I -c '
import json, sys

meta = json.load(sys.stdin)
names = {p["id"]: p["name"] for p in meta["packages"]}
users = sorted(
    names[node["id"]]
    for node in meta["resolve"]["nodes"]
    if any(names[d["pkg"]] == "polis-topic-probe-reader" for d in node["deps"])
)
if users:
    sys.exit(f"packages depend on polis-topic-probe-reader: {users}")
print("production rule: no package of the workspace depends on polis-topic-probe-reader")
'
)

found="$(git -C "$CHECK_ROOT" grep -l 'polis-topic-probe-reader' -- '*Dockerfile*' || true)"
if [ -n "$found" ]; then
  echo "check-topic-probe-reader: a Dockerfile names the reader: $found" >&2
  exit 1
fi
echo 'production rule: no Dockerfile names polis-topic-probe-reader'
