#!/usr/bin/env bash
# Manual joint worker test. --compile-only never starts PostgreSQL or traffic.
# Full runs require an exclusive quiet host; inspect the retained host logs.
set -euo pipefail
mode=${1:---run}
case "$mode" in --compile-only|--run) ;; *) echo 'use --compile-only or --run' >&2; exit 2;; esac
root=$(cd "$(dirname "$0")/.." && pwd)
work_root="${POLIS_LOAD_WORK_ROOT:-$HOME/polis-work}"
mkdir -p "$work_root"
out=$(mktemp -d "$work_root/joint-worker-load-XXXXXXXX")
owner=${out##*/}
export CARGO_TARGET_DIR="$out/target" CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
container_id=
volume=
volume_created=0
monitor_pids=()
cleanup() {
  result=$?
  trap - EXIT
  for pid in ${monitor_pids[@]+"${monitor_pids[@]}"}; do kill "$pid" 2>/dev/null || true; done
  for pid in ${monitor_pids[@]+"${monitor_pids[@]}"}; do wait "$pid" 2>/dev/null || true; done
  if [ -n "$container_id" ]; then docker rm -f "$container_id" >> "$out/cleanup.log" 2>&1 || result=1; fi
  if [ "$volume_created" = 1 ]; then
    if [ "$(docker volume inspect --format '{{index .Labels "joint-load-owner"}}' "$volume")" = "$owner" ]; then
      docker volume rm "$volume" >> "$out/cleanup.log" 2>&1 || result=1
    else
      echo 'volume ownership changed; refusing cleanup' >> "$out/cleanup.log"
      result=1
    fi
  fi
  rm -rf "$CARGO_TARGET_DIR"
  printf 'Evidence: %s; exit: %s\n' "$out" "$result"
  exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
ulimit -n 10240
cd "$root/queue-rs"
shasum -a 256 tests/math_participation_load.rs tests/support/joint_worker_load.rs \
  polis-math-routing/tests/participation_load.rs "$root/ci/math-joint-load.sh" > "$out/sources.sha256"
cargo build --locked --release -p polis-queue-adapter --bin polis-jobs > "$out/math-build.log" 2>&1
cargo test --locked --release -p polis-math-routing --features jobs-integration \
  --test participation_load --no-run > "$out/test-build.log" 2>&1
if [ "$mode" = --compile-only ]; then exit 0; fi

: "${COMPOSE_PROJECT_NAME:?choose a unique project name}"
: "${POLIS_RECOVERY_PG_PORT:?choose an unused loopback port below 49152}"
: "${POLIS_MATH_LOAD_EXPORT:?directory containing the pinned votes.csv and comments.csv}"
[[ "$COMPOSE_PROJECT_NAME" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || exit 2
[[ "$POLIS_RECOVERY_PG_PORT" =~ ^[1-9][0-9]{3,4}$ ]] || exit 2
(( POLIS_RECOVERY_PG_PORT < 49152 )) || exit 2
export RECOVERY_PG_PORT="$POLIS_RECOVERY_PG_PORT"
export POLIS_JOBS_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:$POLIS_RECOVERY_PG_PORT/queue_acceptance"
export POLIS_JOINT_MATH_BIN="$CARGO_TARGET_DIR/release/polis-jobs"
export POLIS_MATH_LOAD_SECONDS=120
test -f "$POLIS_MATH_LOAD_EXPORT/votes.csv"
test -f "$POLIS_MATH_LOAD_EXPORT/comments.csv"
container="$COMPOSE_PROJECT_NAME-$owner-pg"
volume="$container"
if docker inspect "$container" >/dev/null 2>&1; then echo "container exists: $container" >&2; exit 1; fi
if docker volume inspect "$volume" >/dev/null 2>&1; then echo "volume exists: $volume" >&2; exit 1; fi
docker volume create --label "joint-load-owner=$owner" "$volume" > "$out/volume.txt"
if [ "$(docker volume inspect --format '{{index .Labels "joint-load-owner"}}' "$volume")" != "$owner" ]; then
  echo 'volume ownership not established' >&2; exit 1
fi
volume_created=1
docker create --name "$container" --label "com.docker.compose.project=$COMPOSE_PROJECT_NAME" \
  --cpus 2 -p "127.0.0.1:$POLIS_RECOVERY_PG_PORT:5432" \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=queue_acceptance \
  -v "$volume:/var/lib/postgresql/data" postgres:17-alpine > "$out/container.txt"
container_id=$(cat "$out/container.txt")
docker start "$container_id" > "$out/start.log"
for attempt in $(seq 1 40); do
  if docker exec "$container_id" pg_isready -U postgres -d queue_acceptance >/dev/null; then break; fi
  sleep 1
done
docker exec "$container_id" pg_isready -U postgres -d queue_acceptance
docker inspect "$container_id" > "$out/container.json"
# The PostgreSQL data directory is a disk volume, never tmpfs. The cgroup
# readings in the test report average and peak CPU for this container only.
iostat -d -w 1 > "$out/iostat.log" & monitor_pids+=("$!")
if [ "$(uname -s)" = Darwin ]; then
  top -l 0 -s 5 -n 12 -o cpu > "$out/top.log" & monitor_pids+=("$!")
else
  top -b -d 5 > "$out/top.log" & monitor_pids+=("$!")
fi
sleep 1
check_monitors() {
  for pid in "${monitor_pids[@]}"; do kill -0 "$pid"; done
  test -s "$out/top.log"
  test -s "$out/iostat.log"
}
check_monitors
for run in 1 2 3; do
  cargo test --locked --release -p polis-math-routing --features jobs-integration \
    --test participation_load participation_is_answered_with_released_workers_separately_and_together \
    -- --ignored --nocapture --exact --test-threads 1 > "$out/run-$run.log" 2>&1
  check_monitors
  tail -8 "$out/run-$run.log"
done
