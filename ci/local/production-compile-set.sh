#!/usr/bin/env bash
# What this check establishes, and no more: three host builds complete. They
# are the three default cargo commands of the Delphi image's stage polis-jobs
# (two) and of the API image's stage build (one), run on this host, one at a
# time, each from a copy that holds only what that stage copies, laid out as
# the stage lays it out, in a fresh directory with nothing of the repository
# above it; with cargo's environment reduced to the variables listed below
# ("The environment cargo runs in"); and with each of those that is a path
# (HOME, RUSTUP_HOME, CARGO_HOME and every PATH entry) resolved, links
# followed, outside the checkout, with no VERSION, VERSION_STABLE_COMMIT,
# queue-rs or cargo configuration in it or above it and no checkout one level
# down in it (the test "unclean" below, as a home).
#
# What such a build can still read on this host that an image would not have:
#   the files under the allowed homes and on PATH: the toolchain's install
#     under RUSTUP_HOME (its release is checked, its files are not), the
#     registry cache and any credential file under CARGO_HOME, whatever else is
#     under HOME, and every program on PATH (the C compiler, linker, libssl and
#     pkg-config are the host's, not the images' Debian);
#   the values of the allowed variables and the locale, as the caller has them;
#   anything at an absolute path that a build script or a source file names,
#     a checkout beside a home or beside a directory above one included (the
#     boxes keep their cargo and rustup homes beside their clones), and a
#     checkout two levels or more below a directory above the scratch
#     directory (the ancestor test looks one level down);
#   with a target directory given (below), the units an earlier run of this
#     check compiled there for the same checkout and layout.
# The image builds it does not cover: the migration image's build
# (polis-migrate), the FEATURES variant of the API image, the polis-jobs-test
# stage, the API stage's build identity file (POLIS_BUILD_INFO, not made
# here), Docker's own reading of the ignore files (pinned here, not
# evaluated; see below), and whether the binaries run.
# A build that passes here and fails in an image only through something on
# these two lists is outside what this check establishes, not a block of it.
#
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
# (lines 12 and 23 to 26); this check copies neither and does not set
# POLIS_BUILD_INFO, which polis-api's build script reads only when it is set.
# It builds with the host's toolchain (queue-rs/rust-toolchain.toml) rather
# than in the images' Debian, and it does not run the binaries.
#
# The environment cargo runs in. Every cargo command (and the rustc and cargo
# version reads before them) runs under env -i with only:
#   PATH, from the caller: the toolchain's proxies, the C compiler and the
#     linker are found on it, as the images find theirs on the image's PATH;
#     an empty or relative entry fails the check;
#   HOME, from the caller: rustup and git look there;
#   RUSTUP_HOME and CARGO_HOME, the caller's or their defaults under HOME:
#     the installed toolchain, its proxies and the registry cache (the images
#     set both, in their base image rust:1.98.1);
#   LANG, LANGUAGE and every LC_ variable the caller has, as they are;
#   the stages' own values: the Delphi stage polis-jobs has no ARG or ENV;
#     the API stage build has ARG FEATURES="", GIT_HASH=unknown,
#     POLIS_VERSION=unknown, POLIS_BUILD_DISTANCE=unknown,
#     POLIS_BUILD_SOURCE=unverified-archive and POLIS_BUILD_TAG (no default,
#     so not set), which Docker passes to RUN as environment variables, and
#     ENV GIT_HASH, POLIS_VERSION and POLIS_BUILD_INFO: passed as those
#     defaults, all but POLIS_BUILD_INFO (above); the lines are pinned below;
#   CARGO_TARGET_DIR and CARGO_BUILD_BUILD_DIR, both set by this check to the
#     layout's target directory, as the images build with both at their
#     default (the build directory defaults to the target directory).
# One rule for every allowed variable that is a path (HOME, RUSTUP_HOME,
# CARGO_HOME and each PATH entry; the locale is not one): resolved, links
# followed (a link to nothing fails), it must be outside the checkout, neither
# it nor any directory above it may hold VERSION, VERSION_STABLE_COMMIT,
# queue-rs or a cargo configuration (CARGO_HOME's own, which is read below,
# excepted), and it may not hold a checkout one level down. That is the
# ancestor test of the scratch directory, except that a checkout one level
# down is looked for in the directory itself only, not above it, since a box
# keeps its homes beside its clones. A variable that fails the rule fails the
# check, named with the path it resolved to. So a build script that reads
# $HOME/VERSION, or a file above any home, finds nothing here, as in the image.
# Nothing else of the caller's reaches cargo: no other CARGO_ variable,
# RUSTFLAGS, CARGO_ENCODED_RUSTFLAGS, RUSTC, RUSTC_WRAPPER, RUSTUP_TOOLCHAIN,
# OUT_DIR, CC, CFLAGS, PKG_CONFIG_PATH or anything else. The check prints
# what it passed and which build settings of the caller's it left out.
# The release of rustc and cargo in each copy must be the one
# rust-toolchain.toml names, so a rustup directory override does not choose
# another.
#
# Cargo also reads configuration files, which no environment can clear:
# config.toml (and the older config) in CARGO_HOME, and .cargo/config.toml
# (and .cargo/config) in the build's directory and every directory above it.
# The copy brings queue-rs's own, as the image does (it has none today). Above
# the copy, a .cargo configuration fails the ancestor test below. CARGO_HOME
# is the caller's, so the check reads its configuration at every run and
# fails unless every table in it is one that cannot change what is compiled
# (net, http, term, cargo-new, install, future-incompat-report, cache) and it
# sets no key outside a table: so a build, target or env table, a patch, a
# source replacement, profile settings, rustflags, a rustc wrapper or a path
# override fails, as does anything it cannot read. A refused file is named
# with the line numbers and the names of the tables and keys it refuses, and
# nothing else of it: no value is printed (a configuration can hold a
# registry token). A fresh, empty CARGO_HOME
# with the caller's registry linked into it would be as strict about
# configuration, but cargo's lock on the registry lives in CARGO_HOME, so a
# run would write the registry shared with the box's other builds without
# holding the lock they hold; reading the caller's configuration is as strict
# and keeps the lock, and it builds offline from the box's registry cache as
# before, and on a hosted runner, which has no configuration there, it
# fetches as before.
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
# Where it builds. Every run makes a scratch directory of its own, fresh
# (mktemp), and removes it at the end. It stands in for the image's root
# directory: nothing of the repository is above it or beside the directories
# above it. So it is made in the first temporary directory whose every
# ancestor, up to /, holds no VERSION, no VERSION_STABLE_COMMIT, no
# queue-rs and no cargo configuration (.cargo/config.toml or .cargo/config),
# and holds no directory with a queue-rs/Cargo.toml in it (a checkout one
# level down): tried in order $TMPDIR (when set), /tmp, then
# /var/tmp. A box that keeps its clones and its TMPDIR in one work directory
# fails that test for $TMPDIR, and the check goes on to /tmp. The check prints
# the directory it chose and why each one before it was refused, and fails
# when none passes. It does not look deeper than one level down: another run's
# copy in the same temporary directory is under a name chosen at random.
#
# The target directories, by default, are inside the copies, where the images
# have theirs: the Delphi stage's is /src/target (delphi/Dockerfile line 23),
# so here src/target; the API stage's is /src/queue-rs/target, so here
# src/queue-rs/target. A build script that walks up from its OUT_DIR so finds
# what it would find in the image and nothing more: in the Delphi layout no
# VERSION at all, in the API layout src/VERSION, as the image has /src/VERSION.
# A target directory in the checkout (the old default) let such a build script
# find the checkout's VERSION, so the check passed what the Delphi image fails.
# Nothing is kept between runs: every run compiles everything, cold.
#
# A target directory can be given, to keep compiled units between runs:
# PRODUCTION_COMPILE_SET_TARGET_DIR, else CARGO_TARGET_DIR from the
# environment. The check builds in a directory of its own under it, one per
# checkout and per layout (production-compile-set-<key>/delphi and /api, the
# key a digest of the checkout's physical path, each marked with the checkout
# it builds for), never in the directory itself: cargo names a workspace's
# units by paths inside the workspace, so a unit built in a checkout would be
# reused in the copy and stay fresh while a file it read outside the workspace
# still exists in the checkout, passing a reach this check is here to fail;
# the same holds between the two layouts, since only the API layout has the
# VERSION files. The given directory must pass the same ancestor test as the
# scratch directory and must not be inside the checkout. A
# PRODUCTION_COMPILE_SET_TARGET_DIR that fails it fails the check, saying why;
# so does a CARGO_TARGET_DIR inside the checkout. A CARGO_TARGET_DIR elsewhere
# that fails it is one the environment sets for every build (a box's shared
# cargo target directory, kept beside the box's clones), so the check says
# that it does not use it and why, and builds in the scratch directory. A
# given target directory is outside the copies, so in the API layout a build
# script walking up from OUT_DIR does not find src/VERSION there, which the
# image's would: stricter than the image. Units that read a file outside their
# package (polis-pca-kmeans compiles polis-contracts/src/votes.rs in by
# #[path]) record its absolute path, which is new at every run, so they and
# everything built on them compile again each time; the rest is reused, as
# cargo judges a unit fresh by the times of the files it read: so the copies
# keep their files' times to the nanosecond (tar's pax format; its default
# formats keep whole seconds, and a file changed within the second in which a
# previous run began compiling it would then read as already built).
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

# The two build stages' ARG and ENV lines, pinned: what they set is what the
# check passes to cargo besides its own list (see the header). Docker passes a
# stage's ARG values to its RUN commands as environment variables. When these
# change, pass what the stage now sets in API_STAGE_ENV below (or say in the
# header why not), then change the lines here.
stage_settings() {
  awk -v stage="$2" '
    /^[[:space:]]*FROM[[:space:]]/ { s = ($NF == stage) }
    s && /^[[:space:]]*(ARG|ENV)[[:space:]]/ { print }' "$1"
}
API_STAGE_SETTINGS='ARG FEATURES=""
ARG GIT_HASH=unknown
ARG POLIS_VERSION=unknown
ARG POLIS_BUILD_DISTANCE=unknown
ARG POLIS_BUILD_TAG
ARG POLIS_BUILD_SOURCE=unverified-archive
ENV GIT_HASH=${GIT_HASH} POLIS_VERSION=${POLIS_VERSION}
ENV POLIS_BUILD_INFO=/src/build-info.json'
found="$(stage_settings "$DELPHI_DOCKERFILE" polis-jobs)"
[ -z "$found" ] || fail "delphi/Dockerfile's stage polis-jobs now sets: $found; pass it to the Delphi commands below, then pin it here"
found="$(stage_settings "$API_DOCKERFILE" build)"
[ "$found" = "$API_STAGE_SETTINGS" ] || fail "queue-rs/polis-api/Dockerfile's stage build now sets: $found; pass what it sets in API_STAGE_ENV below, then pin it here"
API_STAGE_ENV=(FEATURES= GIT_HASH=unknown POLIS_VERSION=unknown POLIS_BUILD_DISTANCE=unknown POLIS_BUILD_SOURCE=unverified-archive)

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

MARK=.production-compile-set-only
ROOT_PHYSICAL="$(cd "$CHECK_ROOT" && pwd -P)"
KEY="$(printf '%s' "$ROOT_PHYSICAL" | "${SHA256[@]}" | cut -c 1-16)"

# physical <path>: the path with its existing part resolved (links, ..), for
# a directory that may not exist yet.
physical() {
  local path="$1" rest=''
  case "$path" in /*) ;; *) path="$PWD/$path" ;; esac
  while [ "${path%/}" != "$path" ] && [ "$path" != / ]; do path="${path%/}"; done
  while [ ! -d "$path" ]; do
    [ ! -L "$path" ] || return 1
    rest="/${path##*/}$rest"
    path="$(dirname "$path")"
  done
  path="$(cd "$path" && pwd -P)" || return 1
  [ "$path" != / ] || path=''
  printf '%s%s\n' "$path" "$rest"
}
# unclean <directory> [home]: prints why the directory is not a place the
# image's build could be (it is in the checkout, or one of its ancestors holds
# a repository file or a checkout one level down), or nothing. With home, for
# an allowed variable that is a path (see the header): a checkout one level
# down is looked for in the directory itself only. The configuration in
# CARGO_HOME, once it is resolved, is not counted: check_cargo_config reads it.
CARGO_HOME_PHYSICAL=''
unclean() {
  local above="$1" mode="${2:-}" name first=yes
  case "$above/" in
    "$ROOT_PHYSICAL"/*) printf 'it is inside the checkout %s' "$ROOT_PHYSICAL"; return 0 ;;
  esac
  while :; do
    for name in VERSION VERSION_STABLE_COMMIT queue-rs .cargo/config.toml .cargo/config; do
      case "$name" in
        .cargo/*) [ -z "$CARGO_HOME_PHYSICAL" ] || [ "$above/.cargo" != "$CARGO_HOME_PHYSICAL" ] || continue ;;
      esac
      if [ -e "$above/$name" ] || [ -L "$above/$name" ]; then
        printf '%s, above it, holds %s' "$above" "$name"; return 0
      fi
    done
    if [ "$mode" != home ] || [ -n "$first" ]; then
      for name in "$above"/*/queue-rs/Cargo.toml; do
        if [ -e "$name" ]; then
          printf '%s, above it, holds the checkout %s' "$above" "${name%/queue-rs/Cargo.toml}"; return 0
        fi
      done
    fi
    first=''
    if [ "$above" = / ] || [ -z "$above" ]; then return 0; fi
    above="$(dirname "$above")"
  done
}
# The mark names the checkout the directory builds for.
own_target() {
  local dir="$1"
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

# The target directory, when one is given (see the header).
GIVEN_TARGET=''
TARGET_NOTE='target directories inside the copies, where the images have theirs'
if [ -n "${PRODUCTION_COMPILE_SET_TARGET_DIR:-}" ]; then
  GIVEN_TARGET="$(physical "$PRODUCTION_COMPILE_SET_TARGET_DIR")" || fail "cannot resolve PRODUCTION_COMPILE_SET_TARGET_DIR=$PRODUCTION_COMPILE_SET_TARGET_DIR"
  why="$(unclean "$GIVEN_TARGET")"
  [ -z "$why" ] || fail "PRODUCTION_COMPILE_SET_TARGET_DIR=$PRODUCTION_COMPILE_SET_TARGET_DIR cannot be used: $why, where a build script walking up from its OUT_DIR, or a relative path, reaches what the image does not have; give a directory with no checkout above or beside it, or leave it unset"
  TARGET_NOTE="target directories under PRODUCTION_COMPILE_SET_TARGET_DIR, in $GIVEN_TARGET/production-compile-set-$KEY"
elif [ -n "${CARGO_TARGET_DIR:-}" ]; then
  GIVEN_TARGET="$(physical "$CARGO_TARGET_DIR")" || fail "cannot resolve CARGO_TARGET_DIR=$CARGO_TARGET_DIR"
  why="$(unclean "$GIVEN_TARGET")"
  case "$GIVEN_TARGET/" in
    "$ROOT_PHYSICAL"/*) fail "CARGO_TARGET_DIR=$CARGO_TARGET_DIR cannot be used: $why, where a build script walking up from its OUT_DIR reaches the checkout's files, which the image does not have; unset it, or give a directory outside the checkout with no checkout above or beside it" ;;
  esac
  if [ -n "$why" ]; then
    TARGET_NOTE="CARGO_TARGET_DIR=$CARGO_TARGET_DIR is not used ($why); target directories inside the copies, where the images have theirs"
    GIVEN_TARGET=''
  else
    TARGET_NOTE="target directories under CARGO_TARGET_DIR, in $GIVEN_TARGET/production-compile-set-$KEY"
  fi
fi

# The environment cargo runs in (see the header): empty, then this list.
[ -n "${HOME:-}" ] || fail 'HOME is not set'
CARGO_HOME_USED="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_USED="${RUSTUP_HOME:-$HOME/.rustup}"
for name in HOME CARGO_HOME_USED RUSTUP_HOME_USED; do
  case "${!name}" in /*) ;; *) fail "${name%_USED}=${!name} is not an absolute path" ;; esac
done
case ":${PATH:-}:" in
  ::|*::*) fail "PATH=${PATH:-} has an empty entry, which is the current directory: the copy; give PATH without it" ;;
esac
IFS=: read -r -a path_entries <<< "$PATH"
for entry in "${path_entries[@]}"; do
  case "$entry" in /*) ;; *) fail "PATH has the relative entry $entry, which names a directory in the copy; give PATH without it" ;; esac
done
# allowed_path <variable> <path>: the one rule for every allowed variable that
# is a path (see the header).
allowed_path() {
  local resolved why
  resolved="$(physical "$2")" || fail "$1 cannot be resolved: $2 is, or passes through, a link to nothing; give $1 as a directory outside the checkout"
  why="$(unclean "$resolved" home)"
  [ -z "$why" ] || fail "$1 cannot be used: resolved, links followed, it is $resolved, and $why; a build could read through it what the image does not have; give $1 outside the checkout, with no repository file in it or above it"
}
CARGO_HOME_PHYSICAL="$(physical "$CARGO_HOME_USED")" || CARGO_HOME_PHYSICAL=''
allowed_path HOME "$HOME"
allowed_path RUSTUP_HOME "$RUSTUP_HOME_USED"
allowed_path CARGO_HOME "$CARGO_HOME_USED"
n=0
for entry in "${path_entries[@]}"; do
  n=$((n + 1))
  allowed_path "PATH entry $n ($entry)" "$entry"
done
CARGO_BIN="$(command -v cargo)" || fail 'cargo is not on PATH'
# check_cargo_config <file>: fails unless every table in the file is one that
# cannot change what is compiled, and no key is set outside a table.
CARGO_CONFIG_TABLES=' net http term cargo-new install future-incompat-report cache '
# A refused file is named with the line numbers and names of what it refuses,
# never with a value or any other text of the line (a configuration can hold a
# registry token).
check_cargo_config() {
  local config="$1" line table='' n=0 refused=''
  [ -e "$config" ] || [ -L "$config" ] || return 0
  [ -f "$config" ] && [ -r "$config" ] || fail "$config is not a file this check can read; cargo reads it for every build"
  while IFS= read -r line || [ -n "$line" ]; do
    n=$((n + 1))
    line="${line#"${line%%[![:space:]]*}"}"
    case "$line" in
      ''|'#'*) ;;
      '['*']'*)
        table="$(printf '%s' "$line" | tr -d ' \t"[' | cut -d']' -f1 | cut -d. -f1 | tr -d "'")"
        case "$CARGO_CONFIG_TABLES" in
          *" $table "*) ;;
          *) refused="$refused; line $n opens the table $(config_name "$table")" ;;
        esac ;;
      '['*)
        table='(unread)'
        refused="$refused; line $n opens a table this check cannot read" ;;
      *=*)
        [ -n "$table" ] || refused="$refused; line $n sets the key $(config_name "${line%%=*}") outside any table" ;;
      *)
        [ -n "$table" ] || refused="$refused; line $n is not a table or a key" ;;
    esac
  done < "$config"
  [ -z "$refused" ] || fail "$config can change what cargo compiles: ${refused#; } (only the tables${CARGO_CONFIG_TABLES}are accepted, and no key outside a table; no value of the file is printed); the images have no cargo configuration: build with a CARGO_HOME without it"
}
# config_name <name>: a table's or a key's name as written, without quotes
# and spaces, or a placeholder when it is not a plain dotted name.
config_name() {
  local name
  name="$(printf '%s' "$1" | tr -d " \t\"'")"
  case "$name" in
    ''|*[!A-Za-z0-9_.-]*) printf '(a name this check does not print)' ;;
    *) printf '%s' "$name" ;;
  esac
}
check_cargo_config "$CARGO_HOME_USED/config.toml"
check_cargo_config "$CARGO_HOME_USED/config"
LOCALE_ENV=()
for name in LANG LANGUAGE $(compgen -e | grep '^LC_' || true); do
  [ -z "${!name+x}" ] || LOCALE_ENV+=("$name=${!name}")
done
BASE_ENV=("PATH=$PATH" "HOME=$HOME" "RUSTUP_HOME=$RUSTUP_HOME_USED" "CARGO_HOME=$CARGO_HOME_USED" ${LOCALE_ENV[@]+"${LOCALE_ENV[@]}"})
LEFT_OUT="$(compgen -e | grep -E '^(CARGO|RUST|POLIS_|PKG_CONFIG|OPENSSL|MACOSX_|SDKROOT|TARGET_|HOST_)|FLAGS$|^(OUT_DIR|CC|CXX|AR|LD|CPP|FEATURES|GIT_HASH|TMPDIR)$' | grep -vxE 'CARGO_HOME|RUSTUP_HOME' | tr '\n' ' ' || true)"
echo "production compile set: cargo runs under env -i with only ${BASE_ENV[*]}; the API stage adds ${API_STAGE_ENV[*]}; each layout sets CARGO_TARGET_DIR and CARGO_BUILD_BUILD_DIR to its target directory; left out of the caller's environment: ${LEFT_OUT:-none of its build settings}"
# check_toolchain: in the copy, rustc and cargo are the release its
# rust-toolchain.toml names.
check_toolchain() {
  local want found
  want="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
  [ -n "$want" ] || fail "$PWD/rust-toolchain.toml names no channel"
  found="$(env -i "${BASE_ENV[@]}" rustc -vV | sed -n 's/^release: //p')" || fail 'rustc -vV failed in the copy'
  [ "$found" = "$want" ] || fail "rustc in the copy is release $found; rust-toolchain.toml names $want (a rustup override?)"
  found="$(env -i "${BASE_ENV[@]}" "$CARGO_BIN" -V)" || fail 'cargo -V failed in the copy'
  case "$found" in "cargo $want "*) ;; *) fail "cargo in the copy is $found; rust-toolchain.toml names $want" ;; esac
  echo "production compile set: rustc and cargo $want in $PWD, as its rust-toolchain.toml names ($CARGO_BIN)"
}
# cargo_build <target directory> <cargo build arguments>: the Delphi stage's
# environment. api_cargo_build: the API stage's.
cargo_build() {
  local target="$1"
  shift
  env -i "${BASE_ENV[@]}" CARGO_TARGET_DIR="$target" CARGO_BUILD_BUILD_DIR="$target" "$CARGO_BIN" build "$@"
}
api_cargo_build() {
  local target="$1"
  shift
  env -i "${BASE_ENV[@]}" "${API_STAGE_ENV[@]}" CARGO_TARGET_DIR="$target" CARGO_BUILD_BUILD_DIR="$target" "$CARGO_BIN" build "$@"
}

# The scratch directory (see the header): the first temporary directory that
# passes, tried in order.
SCRATCH_BASE=''
TRIED=''
for candidate in ${TMPDIR:+"TMPDIR=$TMPDIR"} /tmp /var/tmp; do
  dir="${candidate#TMPDIR=}"
  if ! base="$(cd "$dir" 2>/dev/null && pwd -P)"; then
    TRIED="$TRIED$candidate refused: cannot enter it; "
    continue
  fi
  why="$(unclean "$base")"
  if [ -n "$why" ]; then
    TRIED="$TRIED$candidate refused: $why; "
    continue
  fi
  SCRATCH_BASE="$base"
  TRIED="$TRIED$candidate chosen"
  break
done
[ -n "$SCRATCH_BASE" ] || fail "no temporary directory is clean, so a copy could reach what the image does not have: ${TRIED%; }; set TMPDIR to a directory with no checkout above or beside it"
# A signal ends the script through exit, so the cleanup below runs.
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
SCRATCH="$(mktemp -d "$SCRATCH_BASE/production-compile-set.XXXXXXXX")" || fail "cannot make a directory in $SCRATCH_BASE"
trap 'rm -rf "$SCRATCH"' EXIT
chmod 700 "$SCRATCH"
SCRATCH="$(cd "$SCRATCH" && pwd -P)"
echo "production compile set: scratch directory $SCRATCH (temporary directories tried in order: $TRIED)"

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
  tar -C "$CHECK_ROOT/queue-rs" "${args[@]}" --format=pax -cf - . | tar -C "$dest" -xf -
  local names=(-name target) found
  for pattern in "$@"; do names+=(-o -name "$pattern"); done
  found="$(find "$dest" \( "${names[@]}" \) -print -quit)"
  [ -z "$found" ] || fail "the copy kept a path the image leaves out: ${found#"$SCRATCH"/}"
}
# entries_are <dir> <names, each followed by a space> <what the dir is>
entries_are() {
  [ "$(LC_ALL=C ls -A "$1" | tr '\n' ' ')" = "$2" ] || fail "$3 holds $(LC_ALL=C ls -A "$1" | tr '\n' ' ')and should hold only $2"
}
if [ -n "$GIVEN_TARGET" ]; then
  DELPHI_TARGET="$(own_target "$GIVEN_TARGET/production-compile-set-$KEY/delphi")"
  API_TARGET="$(own_target "$GIVEN_TARGET/production-compile-set-$KEY/api")"
else
  DELPHI_TARGET="$SCRATCH/src/target"
  API_TARGET="$SCRATCH/src/queue-rs/target"
fi
echo "production compile set: one copy at a time in $SCRATCH (removed at the end); $TARGET_NOTE"

# The Delphi stage: WORKDIR /src, COPY --from=queue-rs . . (nothing else).
copy_queue_rs "$SCRATCH/src"
entries_are "$SCRATCH" 'src ' 'the copy directory, for the Delphi layout,'

# Each command is checked on its own: a failure stops the check at once.
cd "$SCRATCH/src"
check_toolchain
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, first command'
cargo_build "$DELPHI_TARGET" --release --locked -p polis-queue-adapter -p polis-topic-map -p polis-topic-names \
  --bin polis-jobs --bin polis-delphi-shadow --bin polis-topic-map --bin polis-topic-names \
  || fail 'the first command of the Delphi image stage polis-jobs does not build from queue-rs alone'
echo 'production compile set: delphi/Dockerfile, stage polis-jobs, second command'
cargo_build "$DELPHI_TARGET" --release --locked -p polis-math-routing --bin polis-routing-jobs \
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
check_toolchain
echo 'production compile set: queue-rs/polis-api/Dockerfile, stage build'
api_cargo_build "$API_TARGET" --release --locked -p polis-api \
  || fail 'the API image stage build does not build from queue-rs and the VERSION files alone'

echo 'production compile set: the three default cargo commands of the Delphi stage polis-jobs and the API stage build complete on this host, from copies of only what those stages copy, with the environment above; what this does not establish is listed at the top of ci/local/production-compile-set.sh'
