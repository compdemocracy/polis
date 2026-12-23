#!/usr/bin/env bash
# The Delphi and API images' Rust builds, from only what those images copy
# (the migration image's build is not covered; see below). The two image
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
# first. The scratch directory stands in for the image's root directory, and
# it holds one layout at a time, exactly as the image's /src holds it: first
# src, the copy of queue-rs (the Delphi stage's /src), built and removed; then
# src/queue-rs with src/VERSION and src/VERSION_STABLE_COMMIT beside it (the
# API stage's /src), built. So neither copy can reach the other by a relative
# path, as in the images, where the other stage's files are not there at all:
# a crate of the Delphi copy that reads ../VERSION, or ../../api/VERSION,
# finds nothing, as the Delphi image finds nothing.
#
# What it covers: those three default cargo commands, nothing else. It does
# not cover the migration image's build of polis-migrate
# (queue-rs/polis-migrate/Dockerfile lines 9 and 10, server/Dockerfile-db
# lines 5 to 7), nor the FEATURES variant of the API image, nor the
# polis-jobs-test stage.
#
# Where it differs from the images: the API stage also copies
# scripts/build_identity.py and points POLIS_BUILD_INFO at its output
# (lines 12 and 23 to 26); this check copies neither and unsets
# POLIS_BUILD_INFO, which polis-api's build script reads only when it is set.
# It builds with the host's toolchain (queue-rs/rust-toolchain.toml) rather
# than in the images' Debian, and it does not run the binaries.
#
# Docker's ignore files: this check does not evaluate them. It pins them.
# Docker's rule (https://docs.docker.com/build/concepts/context/, section
# ".dockerignore files", "Filename and location"): the build reads the
# .dockerignore at the root of the build context, and a Dockerfile-specific
# ignore file, named after the Dockerfile and placed beside it, "takes
# precedence over the .dockerignore file at the root of the build context".
# In BuildKit's Dockerfile frontend the Dockerfile-specific file, when it
# exists, is read instead of the root one, not as well
# (frontend/dockerui/config.go), and a named local context is filtered by the
# .dockerignore at its own root only (frontend/dockerui/namedcontext.go). So:
#   the Delphi stage copies from the named context queue-rs, filtered by
#     queue-rs/.dockerignore;
#   the API stage copies from the repository root, filtered by
#     queue-rs/polis-api/Dockerfile.dockerignore if it exists, else by the
#     root .dockerignore; queue-rs/.dockerignore does not apply to it.
# The exclusions below were written by hand from those files. Docker matches
# patterns with Go's filepath.Match, "**" and "!" exceptions where the last
# matching line wins; tar and find here cannot reproduce that exactly, so
# instead the ignore files are pinned: the check fails when either
# .dockerignore differs from its digest below, or when the API Dockerfile
# gains an ignore file of its own, and says what to verify again. It cannot
# tell whether the exclusions below were right when the digests were pinned,
# and it does not see a build that is given another Dockerfile, context or
# ignore file than the ones named here.
#
# The copies are made in a directory outside the checkout, so nothing above
# them is the checkout: $TMPDIR (else /tmp)/production-compile-set-<key>, where
# the key is a digest of the checkout's physical path. What a relative path
# can still reach from a copy that the image cannot: the directories above the
# scratch directory ($TMPDIR and its parents, and whatever else is in them),
# where the image has its base system and nothing of the repository. The
# check refuses to run when one of those directories holds VERSION,
# VERSION_STABLE_COMMIT or queue-rs, or holds a directory with a
# queue-rs/Cargo.toml in it (a checkout beside $TMPDIR, say); it does not look
# deeper, so another run's copy in the same $TMPDIR, under its own key, is
# still there to be named. Every run of one
# checkout uses that same path, because cargo records the absolute path of a
# source file a crate reads from outside its own package (polis-pca-kmeans
# compiles polis-contracts/src/votes.rs in by #[path]), and at a new path that
# unit and everything built on it compile again. The directory is made with
# mkdir, which fails when the path exists, so a second run of the same
# checkout while one is in progress is refused; it is removed when the check
# ends, and each run copies the files afresh. The target directories live in
# .ci-out/production-compile-set/target in the checkout
# (PRODUCTION_COMPILE_SET_TARGET_DIR moves them; a build script that walks up
# from its OUT_DIR reaches the checkout unless they are moved outside it). The
# copies keep their files' times, so a second run at the same path rebuilds
# only what changed, and polis-math-routing: its build script names as
# rerun-if-changed a build.rs that crates it hashes do not have, and cargo
# runs a build script again whenever such a file is missing. A run with
# another TMPDIR is at a new path and compiles those units again.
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

# The ignore files the two stages are filtered by (see the header), pinned.
# When one fails: read how Docker resolves the image's ignore files again,
# make copy_queue_rs's exclusions below leave out of queue-rs what the image
# now leaves out, then put the new digest here.
if command -v sha256sum >/dev/null 2>&1; then
  SHA256=(sha256sum)
elif command -v shasum >/dev/null 2>&1; then
  SHA256=(shasum -a 256)
else
  fail 'neither sha256sum nor shasum is installed'
fi
sha256_of() { "${SHA256[@]}" "$1" | cut -d' ' -f1; }
expect_ignore_file() {
  local path="$CHECK_ROOT/$1" found
  [ -f "$path" ] || fail "$1 is missing; $2"
  found="$(sha256_of "$path")"
  [ "$found" = "$3" ] || fail "$1 changed (sha256 $found, pinned $3); $2"
}
expect_ignore_file queue-rs/.dockerignore \
  'it filters what the Delphi stage polis-jobs copies: check that the Delphi copy below leaves out what the image now leaves out, then pin the new digest' \
  a10f0ccbefa8fe218c63bfcfcf26dad0ef1aba542b1b90e6ee6d811e141770e6
expect_ignore_file .dockerignore \
  'it filters what the API stage build copies of queue-rs: check that the API copy below leaves out what the image now leaves out, then pin the new digest' \
  bfb5190400a7db78a35ecd389d74454296bda0f86293a93e48f3f1423753fc8a
[ ! -e "$API_DOCKERFILE.dockerignore" ] \
  || fail 'queue-rs/polis-api/Dockerfile.dockerignore exists: Docker reads it instead of the root .dockerignore for the API image; make the API copy below leave out what it leaves out, and pin it in place of the root .dockerignore'

OUT="$(check_out_dir production-compile-set)"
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

SCRATCH_BASE="$(cd "${TMPDIR:-/tmp}" && pwd -P)" || fail "cannot enter the temporary directory ${TMPDIR:-/tmp}"
SCRATCH_KEY="$(printf '%s' "$ROOT_PHYSICAL" | "${SHA256[@]}" | cut -c 1-16)"
SCRATCH="$SCRATCH_BASE/production-compile-set-$SCRATCH_KEY"
case "$SCRATCH/" in
  "$ROOT_PHYSICAL"/*) fail "the copy directory $SCRATCH is inside the checkout; set TMPDIR outside it" ;;
esac
# Above the copies the image has nothing of the repository (see the header).
above="$SCRATCH_BASE"
while :; do
  for name in VERSION VERSION_STABLE_COMMIT queue-rs; do
    if [ -e "$above/$name" ] || [ -L "$above/$name" ]; then
      fail "$above/$name is above the copy directory, where a copy can reach it by a relative path and the image has nothing; set TMPDIR to a directory with no checkout above or beside it"
    fi
  done
  for name in "$above"/*/queue-rs/Cargo.toml; do
    [ ! -e "$name" ] || fail "$name is beside a directory above the copy directory, where a copy can reach it by a relative path and the image has nothing; set TMPDIR to a directory with no checkout above or beside it"
  done
  [ "$above" != / ] || break
  above="$(dirname "$above")"
done
# A signal ends the script through exit, so the cleanup below runs.
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
# mkdir fails when the path exists (a directory, a file or a link), so the
# cleanup is set only for a directory this run made.
if ! mkdir -m 700 "$SCRATCH" 2>/dev/null; then
  if [ -e "$SCRATCH" ] || [ -L "$SCRATCH" ]; then
    fail "$SCRATCH exists: another run of this check for $ROOT_PHYSICAL is in progress, or one ended without removing it; if none is running, remove it and run again"
  fi
  fail "cannot make $SCRATCH"
fi
trap 'rm -rf "$SCRATCH"' EXIT

# queue-rs/.dockerignore leaves out target and **/target: the Delphi copy.
# The API image's context is the repository, whose .dockerignore leaves out,
# anywhere under queue-rs, these names (its patterns written with **/); its
# other patterns are anchored at the root and do not reach inside queue-rs.
# The API copy also leaves out target, which that image would copy if one
# were there: stricter than the image.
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
  [ -z "$found" ] || fail "the copy kept a path the image leaves out: ${found#"$SCRATCH"/}"
}
# entries_are <dir> <names, each followed by a space> <what the dir is>
entries_are() {
  [ "$(LC_ALL=C ls -A "$1" | tr '\n' ' ')" = "$2" ] || fail "$3 holds $(LC_ALL=C ls -A "$1" | tr '\n' ' ')and should hold only $2"
}
DELPHI_TARGET="$(own_target delphi)"
API_TARGET="$(own_target api)"
echo "production compile set: one copy at a time in $SCRATCH (removed at the end), target directories in $TARGET"

# The Delphi stage: WORKDIR /src, COPY --from=queue-rs . . (nothing else).
copy_queue_rs "$SCRATCH/src"
entries_are "$SCRATCH" 'src ' 'the copy directory, for the Delphi layout,'

# Each command is checked on its own: a failure stops the check at once.
cd "$SCRATCH/src"
rustup show active-toolchain
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, first command'
CARGO_TARGET_DIR="$DELPHI_TARGET" cargo build --release --locked -p polis-queue-adapter -p polis-topic-map -p polis-topic-names \
  --bin polis-jobs --bin polis-delphi-shadow --bin polis-topic-map --bin polis-topic-names \
  || fail 'the first command of the Delphi image stage polis-jobs does not build from queue-rs alone'
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, second command'
CARGO_TARGET_DIR="$DELPHI_TARGET" cargo build --release --locked -p polis-math-routing --bin polis-routing-jobs \
  || fail 'the second command of the Delphi image stage polis-jobs does not build from queue-rs alone'

# The Delphi copy is removed before the API copy is made, so neither exists
# beside the other. The API stage: WORKDIR /src/queue-rs, COPY queue-rs/ .,
# COPY VERSION VERSION_STABLE_COMMIT /src/ (and scripts/build_identity.py,
# which this check leaves out; see the header).
cd "$SCRATCH"
rm -rf "$SCRATCH/src"
entries_are "$SCRATCH" '' 'the copy directory, after the Delphi layout was removed,'
copy_queue_rs "$SCRATCH/src/queue-rs" "${API_IGNORED[@]}"
cp -p "$CHECK_ROOT/VERSION" "$CHECK_ROOT/VERSION_STABLE_COMMIT" "$SCRATCH/src/"
entries_are "$SCRATCH" 'src ' 'the copy directory, for the API layout,'
entries_are "$SCRATCH/src" 'VERSION VERSION_STABLE_COMMIT queue-rs ' 'the API layout'

cd "$SCRATCH/src/queue-rs"
echo 'production compile set: queue-rs/polis-api/Dockerfile, stage build'
CARGO_TARGET_DIR="$API_TARGET" cargo build --release --locked -p polis-api \
  || fail 'the API image stage build does not build from queue-rs and the VERSION files alone'

echo 'production compile set: the three default cargo commands of the Delphi stage polis-jobs and the API stage build compile from what those images copy (the migration image is not covered)'
