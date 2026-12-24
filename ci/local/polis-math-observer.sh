#!/usr/bin/env bash
# The whole-document observer's checks (queue-rs/polis-math-observer):
# format, clippy, its unit tests, its database tests and the public replay
# (tests/database.rs and tests/replay.rs, both against a throwaway
# PostgreSQL 17 named by POLIS_JOBS_TEST_DATABASE_URL, a superuser DSN on a
# loopback port), and its dependents rule (no package depends on it, so no
# production package compiles it; any edge fails). The observer's own
# dependencies on the math outputs and parity crates are held by those
# crates' checks (check-polis-math-outputs, check-polis-math-parity).
. "$(dirname "$0")/runtime.sh"

fail() { printf 'check-polis-math-observer: %s\n' "$*" >&2; exit 1; }
: "${POLIS_JOBS_TEST_DATABASE_URL:?provide an isolated PostgreSQL 17 database}"

# No `|| fail` after the subshell: a list tested by `||` runs with errexit
# off, and a failing step inside it would not stop the check.
(
  set -e
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-math-observer --check
  cargo clippy --locked -p polis-math-observer --all-targets -- -D warnings
  cargo test --locked -p polis-math-observer --lib --bins
  cargo test --locked -p polis-math-observer --test database -- --test-threads 2
  cargo test --locked -p polis-math-observer --test replay -- --test-threads 4
)

METADATA="$(mktemp)"
trap 'rm -f "$METADATA"' EXIT
(cd "$CHECK_ROOT/queue-rs" && cargo metadata --format-version 1 --locked --all-features) > "$METADATA" \
  || fail 'cargo metadata failed'
python3 -I - "$METADATA" "$CHECK_ROOT/queue-rs" <<'PY' || fail 'the dependents rule failed'
import json, os, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
crate_dir = os.path.realpath(os.path.join(sys.argv[2], "polis-math-observer"))
bad = []
for pkg in meta["packages"]:
    if pkg["name"] == "polis-math-observer":
        continue
    for d in pkg["dependencies"]:
        path = d.get("path")
        if d["name"] == "polis-math-observer" or (path and os.path.realpath(path) == crate_dir):
            bad.append(f"{pkg['name']} depends on polis-math-observer ({d['kind'] or 'normal'})")
if bad:
    print("\n".join(bad)); sys.exit(1)
PY
echo 'dependents rule: no package depends on polis-math-observer'
