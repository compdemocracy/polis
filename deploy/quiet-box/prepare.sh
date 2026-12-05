#!/usr/bin/env bash
# Build off the timing host. Only committed source enters the Docker context.
set -euo pipefail
if [[ $# != 3 || ! $1 =~ ^[0-9a-f]{40}$ || ! $2 =~ ^(vote-safety|math-load)$ ]]; then
  echo "usage: $0 FULL_COMMIT {vote-safety|math-load} NEW_BUNDLE.tar.gz" >&2
  exit 2
fi
commit=$1 series=$2 dest=$3
[[ $(git rev-parse --verify "$commit^{commit}") == "$commit" && ! -e $dest ]]
root=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
partial=$(mktemp "${dest}.XXXXXX")
trap 'rm -rf "$tmp"; rm -f "$partial"' EXIT
mkdir "$tmp/context"
git archive --format=tar "$commit" > "$tmp/context/source.tar"
version=$(git show "$commit:queue-rs/rust-toolchain.toml" | sed -n 's/^channel = "\([0-9.]*\)"$/\1/p')
[[ -n $version ]]
tag="polis-timing:$series-$commit"
docker buildx build --platform linux/arm64 -f "$root/Dockerfile" \
  --build-arg "RUST_VERSION=$version" --build-arg "COMMIT=$commit" --build-arg "SERIES=$series" \
  --tag "$tag" --output "type=docker,dest=$tmp/tests.tar" "$tmp/context"
docker buildx build --platform linux/arm64 --tag polis-timing:postgres \
  --output "type=docker,dest=$tmp/postgres.tar" - <<< 'FROM postgres:17-alpine@sha256:f9cf3e1f0066f0eb0c48707d864f0ac5941e9ff454a072077d97a4d278d07d73'
printf '%s %s\n' "$commit" "$series" > "$tmp/revision"
COPYFILE_DISABLE=1 tar -C "$tmp" -czf "$partial" revision tests.tar postgres.tar
ln "$partial" "$dest"
