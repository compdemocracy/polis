#!/usr/bin/env bash
# The topic comparison probe, both programs: the reader
# (queue-rs/polis-topic-probe-reader) and the runner
# (queue-rs/polis-topic-probe-runner).
#
# 1. The reader's checks, whole (ci/local/topic-probe-reader.sh): formatting,
#    Clippy with and without db-tests, its unit tests and its database tests
#    on the throwaway PostgreSQL 17 given by POLIS_JOBS_TEST_DATABASE_URL,
#    and that it stays out of production.
# 2. The runner's formatting, Clippy and tests, and that it stays out of
#    production: no package of the workspace depends on it and no Dockerfile
#    names it.
# 3. The runner's container tests and the end-to-end tests (the reader
#    builds a request directory from a stored run, the runner starts a
#    stand-in program on it in a container; and the two started as one by
#    the probe's caller, polis-topic-probe-caller), with the container runtime
#    given by POLIS_TOPIC_PROBE_RUNTIME. The stand-ins' image is made from a
#    base image already on the host (POLIS_TOPIC_PROBE_BASE_IMAGE, default
#    python:3.11-slim) by tests/standins/image-from-local.sh: nothing is
#    pulled or built. The image, its scratch and every container are named
#    for this run and removed at the end.
. "$(dirname "$0")/runtime.sh"
python3 "$CHECK_ROOT/ci/host_ports.py" env POLIS_JOBS_TEST_DATABASE_URL
: "${POLIS_JOBS_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"
: "${POLIS_TOPIC_PROBE_RUNTIME:?name the command of the container runtime, an absolute path}"
runtime="$POLIS_TOPIC_PROBE_RUNTIME"
case "$runtime" in /*) ;; *) echo 'POLIS_TOPIC_PROBE_RUNTIME must be an absolute path' >&2; exit 2;; esac
base="${POLIS_TOPIC_PROBE_BASE_IMAGE:-python:3.11-slim}"
runner_dir="$CHECK_ROOT/queue-rs/polis-topic-probe-runner"

bash "$CHECK_ROOT/ci/local/topic-probe-reader.sh"

(
  cd "$CHECK_ROOT/queue-rs"
  cargo fmt -p polis-topic-probe-runner --check
  cargo clippy --locked -p polis-topic-probe-runner --all-targets -- -D warnings
  cargo test --locked -p polis-topic-probe-runner

  cargo metadata --format-version 1 --locked --all-features | python3 -I -c '
import json, sys

meta = json.load(sys.stdin)
names = {p["id"]: p["name"] for p in meta["packages"]}
users = sorted(
    names[node["id"]]
    for node in meta["resolve"]["nodes"]
    if any(names[d["pkg"]] == "polis-topic-probe-runner" for d in node["deps"])
)
if users:
    sys.exit(f"packages depend on polis-topic-probe-runner: {users}")
print("production rule: no package of the workspace depends on polis-topic-probe-runner")
'
)
found="$(git -C "$CHECK_ROOT" grep -l 'polis-topic-probe-runner' -- '*Dockerfile*' || true)"
if [ -n "$found" ]; then
  echo "check-topic-comparison: a Dockerfile names the runner: $found" >&2
  exit 1
fi
echo 'production rule: no Dockerfile names polis-topic-probe-runner'

# The container tests and the end-to-end tests.
"$runtime" image inspect "$base" >/dev/null 2>&1 || {
  echo "check-topic-comparison: the base image $base is not on this host (nothing is pulled)" >&2
  exit 2
}
run_name="topic-comparison-$$"
tag="$run_name-standins:local"
scratch="$(check_out_dir "$run_name" fresh)"
cleanup() {
  "$runtime" ps --all --quiet --filter "name=^/$run_name-" | while read -r id; do
    "$runtime" rm --force "$id" >/dev/null 2>&1 || true
  done
  "$runtime" image rm "$tag" >/dev/null 2>&1 || true
  rm -rf "$scratch"
}
trap cleanup EXIT
mkdir "$scratch/standins" "$scratch/mounts"
cp -R "$runner_dir/tests/standins/bin/." "$scratch/standins/"
cp "$runner_dir/tests/fixtures/contract/line.json" "$scratch/standins/contract-line.json"
sh "$runner_dir/tests/standins/image-from-local.sh" "$runtime" "$base" "$tag" "$scratch/standins" /standin

(
  cd "$CHECK_ROOT/queue-rs"
  export POLIS_TOPIC_PROBE_RUNTIME="$runtime"
  export POLIS_TOPIC_PROBE_STANDIN_IMAGE="$tag"
  export POLIS_TOPIC_PROBE_SCRATCH="$scratch/mounts"
  export POLIS_TOPIC_PROBE_NAME_PREFIX="$run_name"
  cargo test --locked -p polis-topic-probe-runner --test container -- --ignored --test-threads 4

  cargo build --locked -p polis-topic-probe-runner --bin polis-topic-probe-runner --bin polis-topic-probe-caller
  target="$(cargo metadata --format-version 1 --locked --no-deps | python3 -I -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
  export POLIS_TOPIC_PROBE_RUNNER_BIN="$target/debug/polis-topic-probe-runner"
  export POLIS_TOPIC_PROBE_CALLER_BIN="$target/debug/polis-topic-probe-caller"
  export POLIS_JOBS_TEST_DATABASE_URL
  export POLIS_JOBS_TEST_PYTHON="${POLIS_JOBS_TEST_PYTHON:-python3}"
  cargo test --locked -p polis-topic-probe-reader --features db-tests --test end_to_end -- --ignored --test-threads 2
)
echo 'check-topic-comparison: the reader, the runner and the two together passed'
