#!/usr/bin/env bash
# The math parity crate's checks (queue-rs/polis-math-parity): format, clippy,
# its tests, the source scan (nothing in src/ outside src/bin/ reaches files,
# network, clock, environment, threads, processes, output, global state or an
# unordered hash map; the binaries in src/bin/ read their arguments and write
# standard output and standard error, and reach nothing else), the fixture
# checksums (this crate's tests/fixtures/*/SHA256SUMS, and its copies of
# the two polis-pca-kmeans recordings its chain test reads), the
# dependents rule (the one package that depends on this crate is
# polis-queue-adapter, the root package of the workspace, by a normal
# dependency: the worker's comparison and this crate's tests are to judge
# "the same" by one rule table; any other edge fails), and the crate's own
# dependency rule (its normal dependencies are polis-pca-kmeans, by path
# inside queue-rs (its vote types), serde, serde_json and sha2; its
# dev-dependencies are queue-rs crates by path). These are review aids, not
# a proof: someone editing this script defeats them.
. "$(dirname "$0")/runtime.sh"

CRATE=queue-rs/polis-math-parity
fail() { printf 'check-polis-math-parity: %s\n' "$*" >&2; exit 1; }

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-math-parity --check
  cargo clippy --locked -p polis-math-parity --all-targets -- -D warnings
  cargo test --locked -p polis-math-parity
)

# The source scan. A line that is only a comment is not code.
python3 -I - "$CHECK_ROOT/$CRATE/src" <<'PY' || fail 'the source scan found a forbidden item under src/'
import pathlib, re, sys
forbidden = [r"std::fs", r"std::net", r"std::time", r"std::env", r"std::thread", r"std::process",
             r"std::io::stdout", r"std::io::stderr", r"std::io::stdin", r"\bio::std(?:in|out|err)\b",
             r"\b(?:e?print(?:ln)?|dbg)!", r"\bstatic\s+mut\b", r"\bthread_local!", r"\bunsafe\b",
             r"\brand\b", r"\btokio\b", r"\bpostgres\b", r"\brayon\b", r"\bHashMap\b", r"\bHashSet\b",
             r"std::\{.*\b(?:fs|net|time|env|thread|process|io)\b"]
# The scan checks itself first.
refused = ["use std::{fs::File, io};", "let m = HashMap::new();", "std::time::Instant::now()",
           "println!(\"x\");", "std::env::var(\"X\")", "unsafe { f() }"]
passed = ["use std::collections::{BTreeMap, BTreeSet};", "use std::fmt;", "write!(f, \"x\")"]
for code in refused:
    assert any(re.search(p, code) for p in forbidden), f"the scan would let through: {code}"
for code in passed:
    assert not any(re.search(p, code) for p in forbidden), f"the scan would refuse: {code}"
# The binaries (src/bin/) are scanned below with their own list.
found = 0
src = pathlib.Path(sys.argv[1])
for path in sorted(src.rglob("*.rs")):
    if path.relative_to(src).parts[0] == "bin":
        continue
    for number, line in enumerate(path.read_text().splitlines(), 1):
        code = line.strip()
        if code.startswith("//"):
            continue
        for pattern in forbidden:
            if re.search(pattern, code):
                print(f"{path}:{number}: {pattern}: {code}")
                found += 1
sys.exit(1 if found else 0)
PY
echo 'source scan: nothing forbidden under src/ outside src/bin/'

# The binaries' scan: arguments in, standard output and standard error out,
# nothing else (no files, network, clock, threads, child processes, global
# state or unordered hash map).
python3 -I - "$CHECK_ROOT/$CRATE/src/bin" <<'PYBIN' || fail 'the binaries scan found a forbidden item under src/bin/'
import pathlib, re, sys
forbidden = [r"std::fs", r"std::net", r"std::time", r"std::env::var", r"std::thread", r"\bCommand\b",
             r"std::io::stdin", r"\bstatic\s+mut\b", r"\bthread_local!", r"\bunsafe\b", r"\brand\b",
             r"\btokio\b", r"\bpostgres\b", r"\brayon\b", r"\bHashMap\b", r"\bHashSet\b",
             r"std::\{.*\b(?:fs|net|time|thread)\b"]
refused = ["std::fs::write(p, b)", "std::process::Command::new(\"x\")", "std::env::var(\"X\")",
           "let m = HashMap::new();", "std::time::Instant::now()"]
passed = ["std::env::args()", "std::io::stdout().lock()", "eprintln!(\"x\")", "use std::process::ExitCode;"]
for code in refused:
    assert any(re.search(p, code) for p in forbidden), f"the scan would let through: {code}"
for code in passed:
    assert not any(re.search(p, code) for p in forbidden), f"the scan would refuse: {code}"
found = 0
for path in sorted(pathlib.Path(sys.argv[1]).rglob("*.rs")):
    for number, line in enumerate(path.read_text().splitlines(), 1):
        code = line.strip()
        if code.startswith("//"):
            continue
        for pattern in forbidden:
            if re.search(pattern, code):
                print(f"{path}:{number}: {pattern}: {code}")
                found += 1
sys.exit(1 if found else 0)
PYBIN
echo 'binaries scan: nothing forbidden under src/bin/'

# The fixture checksums: in every fixture folder of this crate, every
# fixture is listed and every listed file has its SHA-256; and the copies of
# the two polis-pca-kmeans recordings the chain test reads (chain/) have the
# SHA-256 that crate's SHA256SUMS lists.
python3 -I - "$CHECK_ROOT" <<'PY2' || fail 'the fixture checksums do not hold'
import hashlib, os, sys
root = sys.argv[1]
def listed(folder):
    out = {}
    with open(os.path.join(folder, "SHA256SUMS")) as f:
        for line in f:
            digest, name = line.rstrip("\n").split("  ", 1)
            out[name] = digest
    return out
def sha(path):
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()
fixtures = os.path.join(root, "queue-rs/polis-math-parity/tests/fixtures")
folders = sorted(d for d in os.listdir(fixtures)) if os.path.isdir(fixtures) else []
for d in folders:
    folder = os.path.join(fixtures, d)
    want = listed(folder)
    on_disk = {n for n in os.listdir(folder) if n != "SHA256SUMS"}
    assert on_disk == set(want), f"{d}: files and SHA256SUMS differ: {sorted(on_disk ^ set(want))}"
    for name, digest in want.items():
        assert sha(os.path.join(folder, name)) == digest, f"{d}/{name}: SHA-256 differs"
print(f"fixture checksums: {len(folders)} folder(s) of this crate match")
kmeans = os.path.join(root, "queue-rs/polis-pca-kmeans/tests/fixtures/kmeans")
want = listed(kmeans)
chain = os.path.join(fixtures, "chain")
for name in ("vw.json", "biodiversity.json"):
    assert sha(os.path.join(chain, name)) == want[name], f"chain/{name}: not the SHA-256 polis-pca-kmeans lists"
print("the chain test's recordings (copies in chain/): the SHA-256 polis-pca-kmeans lists")
PY2

# The dependents rule, read from cargo metadata: the one package that depends
# on this crate is polis-queue-adapter, by a normal dependency; any other
# edge, of any kind (normal, dev, build, renamed, by path, target-specific),
# fails, and so does that edge missing. All features are enabled so an
# optional dependency cannot hide one.
METADATA="$(mktemp)"
trap 'rm -f "$METADATA"' EXIT
(cd "$CHECK_ROOT/queue-rs" && cargo metadata --format-version 1 --locked --all-features) > "$METADATA" \
  || fail 'cargo metadata failed'
python3 -I - "$METADATA" "$CHECK_ROOT/queue-rs" <<'PY3' || fail 'the dependents rule failed'
import json, os, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
crate_dir = os.path.realpath(os.path.join(sys.argv[2], "polis-math-parity"))
found = set()
for pkg in meta["packages"]:
    if pkg["name"] == "polis-math-parity":
        continue
    for d in pkg["dependencies"]:
        path = d.get("path")
        if d["name"] == "polis-math-parity" or (path and os.path.realpath(path) == crate_dir):
            found.add((pkg["name"], d["kind"] or "normal", d.get("target"), bool(d.get("optional")),
                       d.get("rename")))
want = {("polis-queue-adapter", "normal", None, False, None)}
bad = [f"{e[0]} depends on it ({e[1]}): not an allowed edge" for e in sorted(found - want, key=repr)]
bad += [f"{e[0]} does not depend on it ({e[1]}): the rule names an edge that is not there"
        for e in sorted(want - found, key=repr)]
if bad:
    print("\n".join(bad)); sys.exit(1)
PY3
echo 'dependents rule: polis-math-parity is depended on by polis-queue-adapter (normal) only'

# The crate's own dependency rule, from the same metadata: the library's
# normal dependencies are exactly polis-pca-kmeans (by path inside queue-rs:
# the vote types), serde, serde_json and sha2, with no build or
# target-specific dependency; every dev-dependency is a queue-rs crate by
# path (the routing weights test's), none from a registry.
python3 -I - "$METADATA" "$CHECK_ROOT" <<'PY4' || fail 'the crate dependency rule failed'
import json, os, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
roots = [os.path.realpath(os.path.join(sys.argv[2], d)) + os.sep for d in ("queue-rs",)]
def by_path(d):
    path = d.get("path")
    return bool(path) and any(os.path.realpath(path).startswith(r) for r in roots)
pkg = next(p for p in meta["packages"] if p["name"] == "polis-math-parity")
bad = []
normal = sorted(d["name"] for d in pkg["dependencies"] if d["kind"] is None)
if normal != ["polis-pca-kmeans", "serde", "serde_json", "sha2"]:
    bad.append(f"normal dependencies {normal}, expected polis-pca-kmeans, serde, serde_json, sha2")
for d in pkg["dependencies"]:
    if d["kind"] == "build" or d.get("target"):
        bad.append(f"{d['name']}: a {d['kind'] or 'normal'} dependency for target {d.get('target')}")
    if d["name"] == "polis-pca-kmeans" and not by_path(d):
        bad.append("polis-pca-kmeans: not by path inside queue-rs")
    if d["kind"] == "dev" and not by_path(d):
        bad.append(f"{d['name']}: a dev-dependency that is not a queue-rs crate by path")
if bad:
    print("\n".join(bad)); sys.exit(1)
print("crate dependency rule: " + ", ".join(sorted(d["name"] for d in pkg["dependencies"] if d["kind"] == "dev")) + " (dev, queue-rs crates by path)")
PY4
