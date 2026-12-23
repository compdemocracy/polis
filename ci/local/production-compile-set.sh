#!/usr/bin/env bash
# The production Rust builds, from only what the images copy. The two image
# stages that compile Rust see part of the repository, not all of it:
#   delphi/Dockerfile, stage polis-jobs: the queue-rs directory alone, as /src
#     (line 13, from the named context queue-rs), built by two commands
#     (lines 23 to 25, and line 35);
#   queue-rs/polis-api/Dockerfile, stage build: queue-rs as /src/queue-rs, with
#     VERSION and VERSION_STABLE_COMMIT beside it in /src (lines 9 to 11),
#     built by one command (line 27).
# A source file that reaches outside those copies at compile time (an
# include_str! or include_bytes! of a path out of queue-rs, a build script
# reading a file above it) builds in a checkout and fails only in the image.
# This check copies the same files into a scratch directory, in the same two
# layouts, and runs the same cargo commands there, so such a reach fails here
# first.
#
# Where it differs from the images: the API stage also copies
# scripts/build_identity.py and points POLIS_BUILD_INFO at its output
# (lines 12 and 23 to 26); this check copies neither and unsets
# POLIS_BUILD_INFO, which polis-api's build script reads only when it is set.
# It builds with the host's toolchain (queue-rs/rust-toolchain.toml) rather
# than in the images' Debian, and it does not run the binaries.
#
# The copies and the target directories live in .ci-out/production-compile-set
# (PRODUCTION_COMPILE_SET_TARGET_DIR moves the target directories). The copies
# are made again on every run with their files' times kept, so a second run
# rebuilds only what changed.
#
# CARGO_TARGET_DIR is not used, and each layout has a target directory of its
# own that only this check builds into. Cargo names a workspace's units by
# paths inside the workspace, so a unit built in a checkout is reused in the
# copy, and it stays fresh while the file it read outside the workspace still
# exists in the checkout: a target directory shared with a checkout build
# passes a reach this check is here to fail. The same holds between the two
# layouts, since only the API layout has the VERSION files. And as cargo
# judges a unit fresh by the times of the files it read, and the copies keep
# their checkout's times, a target directory is used for one checkout only:
# another checkout's older files would read as already built.
. "$(dirname "$0")/runtime.sh"

fail() { printf 'check-production-compile-set: %s\n' "$*" >&2; exit 1; }

# The commands and copies below are the Dockerfiles'. If a Dockerfile changes
# them, this check stops until it is changed to match.
DELPHI_DOCKERFILE="$CHECK_ROOT/delphi/Dockerfile"
API_DOCKERFILE="$CHECK_ROOT/queue-rs/polis-api/Dockerfile"
expect_line() {
  grep -qxF -- "$2" "$1" || fail "${1#"$CHECK_ROOT"/} no longer has the line: $2"
}
expect_count() {
  local found
  found="$(grep -c -- "$2" "$1" || true)"
  [ "$found" = "$3" ] || fail "${1#"$CHECK_ROOT"/} has $found lines with '$2', this check expects $3"
}
expect_line "$DELPHI_DOCKERFILE" 'WORKDIR /src'
expect_line "$DELPHI_DOCKERFILE" 'COPY --from=queue-rs . .'
expect_line "$DELPHI_DOCKERFILE" '    cargo build --release --locked -p polis-queue-adapter -p polis-topic-map -p polis-topic-names \'
expect_line "$DELPHI_DOCKERFILE" '      --bin polis-jobs --bin polis-delphi-shadow --bin polis-topic-map --bin polis-topic-names \'
expect_line "$DELPHI_DOCKERFILE" ' && cargo build --release --locked -p polis-math-routing --bin polis-routing-jobs \'
# The third is the polis-jobs-test stage's, a reference binary no final
# image copies (lines 39 to 44).
expect_count "$DELPHI_DOCKERFILE" 'cargo build' 3
expect_count "$DELPHI_DOCKERFILE" '^COPY --from=queue-rs ' 1
expect_line "$API_DOCKERFILE" 'WORKDIR /src/queue-rs'
expect_line "$API_DOCKERFILE" 'COPY queue-rs/ .'
expect_line "$API_DOCKERFILE" 'COPY VERSION VERSION_STABLE_COMMIT /src/'
expect_line "$API_DOCKERFILE" 'RUN cargo build --release --locked -p polis-api ${FEATURES:+--features "$FEATURES"} \'
expect_count "$API_DOCKERFILE" 'cargo build' 1

OUT="$(check_out_dir production-compile-set)"
DELPHI="$OUT/delphi"
API="$OUT/api"
TARGET="${PRODUCTION_COMPILE_SET_TARGET_DIR:-$OUT/target}"
MARK=.production-compile-set-only
ROOT_PHYSICAL="$(cd "$CHECK_ROOT" && pwd -P)"
# The mark names the checkout the directory builds for.
own_target() {
  local dir="$TARGET/$1"
  if [ -e "$dir" ]; then
    [ -f "$dir/$MARK" ] || fail "$dir was not made by this check; give it a target directory of its own"
    [ "$(cat "$dir/$MARK")" = "$ROOT_PHYSICAL" ] \
      || fail "$dir builds for the checkout $(cat "$dir/$MARK"); give this checkout a target directory of its own"
  else
    mkdir -p "$dir"
    printf '%s\n' "$ROOT_PHYSICAL" > "$dir/$MARK"
  fi
  printf '%s\n' "$dir"
}
unset CARGO_TARGET_DIR POLIS_BUILD_INFO

# queue-rs/.dockerignore leaves out target and **/target. The API image's
# context is the repository, whose .dockerignore also leaves out, anywhere
# under queue-rs, these names (its patterns written with **/).
API_IGNORED=(.env '*.env' '.env.*' .google_creds_temp .venv node_modules dist)
copy_queue_rs() {
  local dest="$1" pattern
  local args=(--exclude=target)
  shift
  for pattern in "$@"; do args+=("--exclude=$pattern"); done
  rm -rf "$dest"
  mkdir -p "$dest"
  tar -C "$CHECK_ROOT/queue-rs" "${args[@]}" -cf - . | tar -C "$dest" -xf -
  local names=(-name target) found
  for pattern in "$@"; do names+=(-o -name "$pattern"); done
  found="$(find "$dest" \( "${names[@]}" \) -print -quit)"
  [ -z "$found" ] || fail "the copy kept a path the image leaves out: ${found#"$OUT"/}"
}
rm -rf "$DELPHI" "$API"
copy_queue_rs "$DELPHI/src"
copy_queue_rs "$API/queue-rs" "${API_IGNORED[@]}"
cp -p "$CHECK_ROOT/VERSION" "$CHECK_ROOT/VERSION_STABLE_COMMIT" "$API/"
[ "$(LC_ALL=C ls -A "$DELPHI")" = src ] || fail "the Delphi layout holds more than src"
[ "$(LC_ALL=C ls -A "$API" | tr '\n' ' ')" = 'VERSION VERSION_STABLE_COMMIT queue-rs ' ] || fail "the API layout holds more than queue-rs and the VERSION files"
DELPHI_TARGET="$(own_target delphi)"
API_TARGET="$(own_target api)"
echo "production compile set: copies in ${OUT#"$CHECK_ROOT"/}, target directories in $TARGET"

# Each command is checked on its own: a failure stops the check at once.
cd "$DELPHI/src"
rustup show active-toolchain
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, first command'
CARGO_TARGET_DIR="$DELPHI_TARGET" cargo build --release --locked -p polis-queue-adapter -p polis-topic-map -p polis-topic-names \
  --bin polis-jobs --bin polis-delphi-shadow --bin polis-topic-map --bin polis-topic-names \
  || fail 'the first command of the Delphi image stage polis-jobs does not build from queue-rs alone'
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, second command'
CARGO_TARGET_DIR="$DELPHI_TARGET" cargo build --release --locked -p polis-math-routing --bin polis-routing-jobs \
  || fail 'the second command of the Delphi image stage polis-jobs does not build from queue-rs alone'

cd "$API/queue-rs"
echo 'production compile set: queue-rs/polis-api/Dockerfile, stage build'
CARGO_TARGET_DIR="$API_TARGET" cargo build --release --locked -p polis-api \
  || fail 'the API image stage build does not build from queue-rs and the VERSION files alone'

echo 'production compile set: every production Rust build compiles from what its image copies'
