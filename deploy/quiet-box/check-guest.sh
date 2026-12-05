#!/bin/bash
set -euo pipefail
shutdown -P +175 || { poweroff -f; exit 1; }
export AWS_DEFAULT_REGION=us-east-1 AWS_PAGER="" TZ=UTC HOME=/root
export FAN_DIR="$HOME/polis-work/fan/table"
mkdir -p "$FAN_DIR/logs"
cd "$FAN_DIR"
exec > >(tee -a logs/bootstrap.log /dev/console) 2>&1
bucket='@BUCKET@'
token=$(curl -fsS -X PUT -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' http://169.254.169.254/latest/api/token)
id=$(curl -fsS -H "X-aws-ec2-metadata-token: $token" http://169.254.169.254/latest/meta-data/instance-id)
finish() {
  local rc=$?
  trap - EXIT
  set +e
  cd "$FAN_DIR"
  local files=(logs)
  for f in results.tsv box.done progress.log; do [[ ! -f "$f" ]] || files+=("$f"); done
  [[ ! -d out ]] || files+=(out)
  if ! tar --exclude='*.key' --exclude='*-key.pem' --exclude='*.env' --exclude='.env' -czf evidence.tar.gz "${files[@]}" || [[ $(stat -c %s evidence.tar.gz) -gt 1073741824 ]]; then
    rc=1
    tail -c 65536 logs/bootstrap.log > bootstrap-tail
    tar -czf evidence.tar.gz bootstrap-tail || { poweroff; return; }
  fi
  echo "$rc" > status
  aws s3api put-object --bucket "$bucket" --key "results/$id/logs.tar.gz" --body evidence.tar.gz &&
    aws s3api put-object --bucket "$bucket" --key "results/$id/status" --body status
  poweroff
}
trap finish EXIT
# Bound traffic on the external interface, including traffic forwarded for Docker.
# Install no task inputs until this succeeds. iproute-tc comes from the OS repository.
command -v tc >/dev/null || dnf install -y iproute-tc
dev=$(ip -4 route show default | awk 'NR==1{print $5}')
tc qdisc replace dev "$dev" root tbf rate 8mbit burst 128kb latency 400ms
ulimit -n 10240
for _ in {1..120}; do
  if aws s3api get-object --bucket "$bucket" --key "inputs/$id/request" request; then break; fi
  sleep 5
done
read -r commit digest < request
[[ $commit =~ ^[0-9a-f]{40}$ && $digest =~ ^[0-9a-f]{64}$ ]]
aws s3api get-object --bucket "$bucket" --key "inputs/$digest.tar.gz" bundle.tar.gz
echo "$digest  bundle.tar.gz" | sha256sum -c -
tar -xzf bundle.tar.gz
dnf install -y git make gcc gcc-c++ openssl-devel pkgconf-pkg-config docker python3.12 python3.12-pip perl util-linux gettext jq
systemctl start docker
if [[ ! -f "$HOME/polis-work/env.sh" ]]; then
  # Optional runner AMIs can preinstall project-specific toolchains and caches.
  verified() {
    local url=$1 sum=$2 file=$3
    curl --proto '=https' --proto-redir '=https' -fsSL --retry 2 "$url" -o "$file"
    echo "$sum  $file" | sha256sum -c -
    chmod 755 "$file"
  }
  machine=$(uname -m)
  case "$machine" in
    aarch64)
      arch=arm64; node_arch=arm64
      rust_sum=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c
      compose_sum=@COMPOSE_ARM@
      buildx_sum=50e85c4e290b698908421161c1aee069bcc5d4a65b7b7201bfac3a176b223a7e
      mkcert_sum=b98f2cc69fd9147fe4d405d859c57504571adec0d3611c3eefd04107c7ac00d0;;
    x86_64)
      arch=amd64; node_arch=x64
      rust_sum=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
      compose_sum=@COMPOSE_X86@
      buildx_sum=7d2d7d6d4680aa349614965aaa33ccec43f1a9a21e908a5ce4cb6adfa5ad5141
      mkcert_sum=6d31c65b03972c6dc4a14ab429f2928300518b26503f58723e532d1b0a3bbb52;;
    *) exit 1;;
  esac
  plugins=/usr/local/lib/docker/cli-plugins
  mkdir -p "$plugins"
  verified "https://github.com/docker/compose/releases/download/@COMPOSE_VERSION@/docker-compose-linux-$machine" "$compose_sum" "$plugins/docker-compose"
  verified "https://github.com/docker/buildx/releases/download/v0.29.1/buildx-v0.29.1.linux-$arch" "$buildx_sum" "$plugins/docker-buildx"
  verified "https://github.com/FiloSottile/mkcert/releases/download/v1.4.4/mkcert-v1.4.4-linux-$arch" "$mkcert_sum" /usr/local/bin/mkcert
  verified "https://static.rust-lang.org/rustup/archive/1.28.2/$machine-unknown-linux-gnu/rustup-init" "$rust_sum" rustup-init
  ./rustup-init -y --profile default --no-modify-path
  verified '@UV_URL@' '@UV_SUM@' uv-install.sh
  sh uv-install.sh
  install -m755 "$HOME/.local/bin/uv" /usr/local/bin/uv
  for version in 22.23.4 24.22.1; do
    archive="node-v$version-linux-$node_arch.tar.xz"
    curl -fsSLO "https://nodejs.org/dist/v$version/$archive"
    curl -fsSLo checksums "https://nodejs.org/dist/v$version/SHASUMS256.txt"
    grep "  $archive$" checksums | sha256sum -c -
    mkdir -p "$HOME/polis-work/opt/node-$version"
    tar -xJf "$archive" -C "$HOME/polis-work/opt/node-$version" --strip-components=1
  done
  printf '%s\n' 'export PATH="$HOME/polis-work/opt/node-${NODE_VER:-24.22.1}/bin:$HOME/.cargo/bin:$PATH"' > "$HOME/polis-work/env.sh"
fi
git clone --quiet --no-checkout source.bundle "$HOME/polis-work/polis"
git -C "$HOME/polis-work/polis" cat-file -e "$commit^{commit}"
. ./run.env
[[ "$FAN_SHA" = "$commit" ]]
if [[ $COLLECT_SAMPLES = 1 ]]; then
  vmstat -wt 1 > logs/host-samples.log &
  vmstat_pid=$!
  (while true; do date -u +%FT%TZ; docker stats --no-stream --format '{{json .}}'; sleep 10; done) > logs/container-samples.log &
  stats_pid=$!
fi
bash start.sh
while [[ ! -f box.done ]]; do sleep 3; done
if [[ $COLLECT_SAMPLES = 1 ]]; then
  kill "$vmstat_pid" "$stats_pid" || true
fi
# Fail incomplete publication even if the supervisor exited cleanly.
while read -r check; do
  awk -F '\t' -v check="$check" '$1==check{found=1} END{exit !found}' results.tsv
done < <(cut -f3 plan.tsv)
