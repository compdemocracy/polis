#!/bin/bash
set -euo pipefail
shutdown -P +180 || { poweroff -f; exit 1; }
export AWS_DEFAULT_REGION=us-east-1 AWS_PAGER="" LC_ALL=C TZ=UTC
bucket='@BUCKET@'
cd /var/tmp
mkdir timing && cd timing
mkdir logs
exec > >(tee -a logs/bootstrap.log /dev/console) 2>&1
token=$(curl -fsS -X PUT -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' http://169.254.169.254/latest/api/token)
id=$(curl -fsS -H "X-aws-ec2-metadata-token: $token" http://169.254.169.254/latest/meta-data/instance-id)
pids=()
finish() {
  local rc=$?
  trap - EXIT
  set +e
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null; done
  for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null; done
  docker stop -t 1 timing-runner >/dev/null 2>&1
  docker logs --timestamps timing-postgres > logs/postgres.log 2>&1
  printf '%s\n' "$rc" > logs/exit-code
  if ! tar -czf logs.tar.gz logs || [[ $(stat -c %s logs.tar.gz) -gt 1073741824 ]]; then
    echo 'Full log archive exceeded the evidence limit or could not be written.' > logs/evidence-error
    echo 1 > logs/exit-code
    tail -c 65536 logs/bootstrap.log > logs/bootstrap-tail
    tar -czf logs.tar.gz logs/{evidence-error,exit-code,bootstrap-tail} || { poweroff; return; }
  fi
  # Publish status last. A launcher must never accept a partial result.
  aws s3api put-object --bucket "$bucket" --key "results/$id/logs.tar.gz" --body logs.tar.gz &&
    aws s3api put-object --bucket "$bucket" --key "results/$id/status" --body logs/exit-code
  poweroff
}
trap finish EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
# No network outside the regional S3 gateway. The OS repository is read-only.
dnf install -y docker sysstat
systemctl start docker
for _ in {1..120}; do
  if aws s3api get-object --bucket "$bucket" --key "inputs/$id/request" request; then break; fi
  sleep 5
done
read -r commit series digest < request
[[ $commit =~ ^[0-9a-f]{40}$ && $series =~ ^(vote-safety|math-load)$ && $digest =~ ^[0-9a-f]{64}$ ]]
cp request logs/
aws s3api get-object --bucket "$bucket" --key "inputs/$digest.tar.gz" bundle.tar.gz
echo "$digest  bundle.tar.gz" | sha256sum -c -
tar -xzf bundle.tar.gz revision tests.tar postgres.tar
[[ $(cat revision) == "$commit $series" ]]
docker load -i tests.tar && docker load -i postgres.tar
image="polis-timing:$series-$commit"
[[ $(docker inspect -f '{{.Architecture}} {{index .Config.Labels "org.opencontainers.image.revision"}} {{index .Config.Labels "org.pol.is.timing-series"}}' "$image") == "arm64 $commit $series" ]]
[[ $(docker inspect -f '{{.Architecture}}' polis-timing:postgres) == arm64 ]]
docker image inspect "$image" polis-timing:postgres > logs/images.json
# Use an internal bridge. The test process sees only its disposable database.
docker network create --internal timing
pg_args=()
database=polis_api_test
if [[ $series == math-load ]]; then
  pg_args+=(--cpus 2)
  database=queue_acceptance
fi
docker run -d --name timing-postgres --network timing "${pg_args[@]}" \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB="$database" \
  -v timing-data:/var/lib/postgresql/data polis-timing:postgres -c log_checkpoints=on
for _ in {1..60}; do
  if docker exec timing-postgres pg_isready -h 127.0.0.1 -U postgres; then break; fi
  sleep 1
done
docker exec timing-postgres pg_isready -h 127.0.0.1 -U postgres
url="postgresql://postgres@timing-postgres:5432/$database"
working_dir=/src/queue-rs
if [[ $series == vote-safety ]]; then working_dir+=/polis-api; fi
# Each invocation gets a new PID in the same namespace, as repeated cargo tests do.
docker run -d --name timing-runner --network timing --ulimit nofile=10240:10240 \
  --workdir "$working_dir" -e TZ=UTC -e AWS_EC2_METADATA_DISABLED=true \
  -e "POLIS_API_TEST_DATABASE_URL=$url" -e "POLIS_AUTH_TEST_DATABASE_URL=$url" \
  -e "POLIS_JOBS_TEST_DATABASE_URL=$url" -e POLIS_MATH_LOAD_EXPORT=/export \
  -e POLIS_MATH_LOAD_SECONDS=120 --entrypoint sleep "$image" infinity
docker exec timing-runner sh -c 'ulimit -n; test "$(ulimit -n)" = 10240' > logs/nofile
run=(docker exec timing-runner /usr/local/bin/timing-test)
uname -a > logs/host.txt
lscpu >> logs/host.txt
cat /proc/meminfo >> logs/host.txt
# vmstat reports interval CPU percentages, including 'st' (steal); the first row is since boot.
vmstat -w -t 1 > logs/cpu.log &
pids+=($!)
iostat -x -t 1 > logs/disk.log &
pids+=($!)
date -u '+%FT%TZ baseline' > logs/phases.log
sleep 15
kill -0 "${pids[0]}"
date -u '+%FT%TZ series' >> logs/phases.log
ulimit -n 10240
# Leave room inside the independent Fleet expiry to collect a hung test's logs.
# SECONDS includes bootstrap. An incomplete series always fails.
timed_test() {
  local remaining=$((9000 - SECONDS))
  (( remaining > 0 )) || return 124
  timeout -k 10 "$remaining" "${run[@]}" "$@"
}
if [[ $series == vote-safety ]]; then
  "${run[@]}" post_votes::tests --list > logs/test-list
  grep -q '^post_votes::tests::.*: test$' logs/test-list
  for _ in {1..4}; do nice -n 15 yes > /dev/null & pids+=($!); done
  failed=0
  for iteration in {1..30}; do
    timed_test post_votes::tests --nocapture --test-threads 4 > "logs/vote-$iteration.log" 2>&1 || failed=1
  done
else
  # The small-database test checks its two-CPU PostgreSQL quota itself.
  "${run[@]}" --ignored --list > logs/test-list
  grep -q '^participation_is_answered_while_the_worker_starts_on_a_small_database: test$' logs/test-list
  failed=0
  timed_test --ignored --nocapture --test-threads 1 > logs/math.log 2>&1 || failed=1
fi
date -u '+%FT%TZ end' >> logs/phases.log
kill -0 "${pids[0]}"
exit "$failed"
