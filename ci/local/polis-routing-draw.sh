#!/usr/bin/env bash
# The routing draw crate's checks (queue-rs/polis-routing-draw: the draw over
# given weights, its receipt and the parameter types, with nothing that
# computes a weight): format, clippy, its tests, and three rules a reviewer can
# hold it to: the source scan (as the routing plan crate's: nothing under src/
# reaches files, network, clock, environment, threads, processes, output or
# global state), the name scan (no rule evaluation entry point under src/), and
# the dependency rule (it depends on serde, serde_json and sha2, and on no
# polis-routing-* crate). They are review aids, not a proof: someone editing
# this script defeats them.
. "$(dirname "$0")/runtime.sh"

CRATE=queue-rs/polis-routing-draw
fail() { printf 'check-polis-routing-draw: %s\n' "$*" >&2; exit 1; }

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-routing-draw --check
  cargo clippy --locked -p polis-routing-draw --all-targets -- -D warnings
  cargo test --locked -p polis-routing-draw
)

# The source scan.
python3 -I - "$CHECK_ROOT/$CRATE/src" <<'PY' || fail 'the source scan found a forbidden item under src/'
import pathlib, re, sys
forbidden = [r"std::fs", r"std::net", r"std::time", r"std::env", r"std::thread", r"std::process",
             r"std::io::stdout", r"std::io::stderr", r"std::\{", r"\b(?:e?print(?:ln)?|dbg)!",
             r"\bstatic\s+mut\b", r"\bthread_local!", r"\bunsafe\b", r"\brand\b", r"\btokio\b",
             r"\bpostgres\b", r"\bstd::io\b"]
# Whitespace and aliases must not hide a forbidden standard-library path.
# These remain review aids; they do not replace review of dependencies/macros.
forbidden += [r"\bstd\s*::\s*(?:fs|net|time|env|thread|process|io|sync)\b",
              r"\b(?:std|core)\s*::\s*\{", r"\bcore\s*::\s*sync\b",
              r"\bstd\s*::\s*\*", r"\bstd\s+as\b",
              r"\buse\s+(?:::)?\s*std\s*;", r"\bextern\s+crate\b",
              r"\b(?:include|include_str|include_bytes|env|option_env)\s*!",
              r"(?<!')\bstatic\s+(?:mut\s+)?[A-Za-z_]" ]
def hits(source):
    return [pattern for pattern in forbidden if re.search(pattern, source)]
witnesses = [
    ("use std::collections::BTreeMap;", False),
    ("use std::fmt;", False),
    ("use std as system; system::fs::read_dir(\".\");", True),
    ("use std\nas system;", True),
    ("std :: fs :: read_dir(\".\");", True),
    ("std\n::\nfs::read_dir(\".\");", True),
    ("use std::*;", True),
    ("extern crate std as system;", True),
    ("include!(\"outside.rs\");", True),
    ("static STATE: std::sync::OnceLock<()> = todo!();", True),
]
for source, forbidden_expected in witnesses:
    if bool(hits(source)) != forbidden_expected:
        sys.exit(f"source-scan witness failed: {source!r}")
print(f"source scan witnesses: {len(witnesses)} judged as expected")
found = 0
for path in sorted(pathlib.Path(sys.argv[1]).rglob("*.rs")):
    for pattern in hits(path.read_text()):
        print(f"{path}: {pattern}")
        found += 1
sys.exit(1 if found else 0)
PY
echo 'source scan: nothing forbidden under src/'

# The name scan: no function that evaluates a rule, and none of the routing
# plan crate's frame adapter, is named under src/.
python3 -I - "$CHECK_ROOT/$CRATE/src" <<'PY2' || fail 'the name scan found a rule evaluation entry point under src/'
import pathlib, re, sys
names = ["historical_1", "symmetric_1", "symmetric_2", "symmetric_gic_1", "symmetric_gic_2",
         "consensus", "importance_multipliers", "with_importance", "issue217_voter_weight",
         "Projection", "frames", r"Plan::build"]
found = 0
for path in sorted(pathlib.Path(sys.argv[1]).rglob("*.rs")):
    for number, line in enumerate(path.read_text().splitlines(), 1):
        # Text inside string literals (a rule's description) is not code.
        code = re.sub(r'"(?:\\.|[^"\\])*"', '""', line.split("//", 1)[0])
        for name in names:
            if re.search(r"(?<![A-Za-z0-9_])" + name + r"(?![A-Za-z0-9_])", code):
                print(f"{path}:{number}: {name}")
                found += 1
sys.exit(1 if found else 0)
PY2
echo 'name scan: no rule evaluation entry point under src/'

# The dependency rule, read from cargo metadata: the crate's direct
# dependencies of every kind are exactly serde, serde_json and sha2 (the
# stored form's rule digest), resolved to
# crates.io, and nothing it resolves is a polis-routing-* crate.
METADATA="$(mktemp)"
trap 'rm -f "$METADATA"' EXIT
(cd "$CHECK_ROOT/queue-rs" && cargo metadata --format-version 1 --locked --all-features) > "$METADATA" \
  || fail 'cargo metadata failed'
python3 -I - "$METADATA" <<'PY3' || fail 'the dependency rule failed'
import json, sys
ALLOWED = {"serde", "serde_json", "sha2"}
meta = json.load(open(sys.argv[1]))
pkgs = [p for p in meta["packages"] if p["name"] == "polis-routing-draw"]
if len(pkgs) != 1:
    sys.exit(f"expected one polis-routing-draw package, found {len(pkgs)}")
deps = {d["name"] for d in pkgs[0]["dependencies"]}
if deps != ALLOWED:
    sys.exit(f"dependencies {sorted(deps)} are not exactly {sorted(ALLOWED)}")
packages = {p["id"]: p for p in meta["packages"]}
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
stack, seen = [pkgs[0]["id"]], set()
while stack:
    node = stack.pop()
    if node in seen:
        continue
    seen.add(node)
    name = packages[node]["name"]
    if node != pkgs[0]["id"] and name.startswith("polis-routing-"):
        sys.exit(f"the draw crate reaches {name}")
    stack.extend(edge["pkg"] for edge in nodes[node]["deps"])
for edge in nodes[pkgs[0]["id"]]["deps"]:
    target = packages[edge["pkg"]]
    if target.get("source") != "registry+https://github.com/rust-lang/crates.io-index":
        sys.exit(f"{target['name']} is not the locked crates.io dependency")
print("dependency rule: polis-routing-draw depends on " + ", ".join(sorted(deps)) + " and reaches no polis-routing-* crate")
PY3
