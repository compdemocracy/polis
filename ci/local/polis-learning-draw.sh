#!/usr/bin/env bash
. "$(dirname "$0")/runtime.sh"

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-learning-draw --check
  cargo clippy --locked -p polis-learning-draw --all-targets -- -D warnings
  cargo test --locked -p polis-learning-draw

  # Only sha2 for snapshot verification. Check every dependency kind and
  # the resolved source so a local patch cannot stand in for crates.io.
  cargo metadata --format-version 1 --locked --all-features | python3 -I -c '
import json, sys

meta = json.load(sys.stdin)
packages = {p["id"]: p for p in meta["packages"]}
draws = [p for p in packages.values() if p["name"] == "polis-learning-draw"]
if len(draws) != 1:
    sys.exit(f"expected one polis-learning-draw package, found {len(draws)}")
draw = draws[0]
declared = [(d["name"], d["kind"]) for d in draw["dependencies"]]
if declared != [("sha2", None)]:
    sys.exit(f"expected only a normal dependency on sha2, found {declared}")
nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
deps = [packages[edge["pkg"]] for edge in nodes[draw["id"]]["deps"]]
resolved = [(p["name"], p["source"]) for p in deps]
if resolved != [("sha2", "registry+https://github.com/rust-lang/crates.io-index")]:
    sys.exit(f"expected the locked crates.io sha2, found {resolved}")
print("dependency rule: polis-learning-draw depends directly on sha2 from crates.io only")
'
)
