#!/usr/bin/env bash
# The vote matrix, PCA and k-means crate's checks (queue-rs/polis-pca-kmeans):
# format, clippy, its tests, the source scan (nothing under src/ reaches
# files, network, clock, environment, threads, processes, output, global
# state, an unordered hash map or a fused multiply-add), and the fixture
# checksums. The crate's own test crate_dependencies_are_the_allowed_list
# holds its dependency list. These are review aids, not a proof: someone
# editing this script defeats them.
. "$(dirname "$0")/runtime.sh"

CRATE=queue-rs/polis-pca-kmeans
fail() { printf 'check-polis-pca-kmeans: %s\n' "$*" >&2; exit 1; }

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-pca-kmeans --check
  cargo clippy --locked -p polis-pca-kmeans --all-targets -- -D warnings
  cargo test --locked -p polis-pca-kmeans
)

# The source scan. A line that is only a comment is not code.
python3 -I - "$CHECK_ROOT/$CRATE/src" <<'PY' || fail 'the source scan found a forbidden item under src/'
import pathlib, re, sys
forbidden = [r"std::fs", r"std::net", r"std::time", r"std::env", r"std::thread", r"std::process",
             r"std::io::stdout", r"std::io::stderr", r"\b(?:e?print(?:ln)?|dbg)!",
             r"\bstatic\s+mut\b", r"\bthread_local!", r"\bunsafe\b", r"\brand\b", r"\btokio\b",
             r"\bpostgres\b", r"\brayon\b", r"\bHashMap\b", r"\bHashSet\b", r"\bmul_add\b",
             # A grouped import, use std::{fs, ...}, names no std::fs.
             r"std::\{.*\b(?:fs|net|time|env|thread|process)\b"]
# The one allowed use: order.rs's test showing what a fused step would give.
allowed = {("order.rs", "assert_eq!(a.mul_add(a, -rounded), 2.0_f64.powi(-54));"),
           ("order.rs", '"mul_add", ".sum(", ".sum::", ".fold(", ".reduce(", "rayon", "thread",')}
# The scan checks itself first: each line on the left must be refused, each on
# the right must pass.
refused = ["use std::{fs::File, io};", "use std::{env};", "use std::{collections::BTreeMap, net::TcpStream};"]
passed = ["use std::collections::{BTreeMap, BTreeSet};", "use std::{collections::BTreeMap};"]
for code in refused:
    assert any(re.search(p, code) for p in forbidden), f"the scan would let through: {code}"
for code in passed:
    assert not any(re.search(p, code) for p in forbidden), f"the scan would refuse: {code}"
found = 0
for path in sorted(pathlib.Path(sys.argv[1]).rglob("*.rs")):
    for number, line in enumerate(path.read_text().splitlines(), 1):
        code = line.strip()
        if code.startswith("//") or (path.name, code) in allowed:
            continue
        for pattern in forbidden:
            if re.search(pattern, code):
                print(f"{path}:{number}: {pattern}: {code}")
                found += 1
sys.exit(1 if found else 0)
PY
echo 'source scan: nothing forbidden under src/'

# The fixture checksums: in every fixture folder, every fixture is listed,
# and every listed file has its SHA-256.
for fixtures in "$CHECK_ROOT/$CRATE"/tests/fixtures/*/; do
python3 -I - "$fixtures" <<'PY2' || fail 'the fixture checksums do not hold'
import hashlib, os, sys
root = sys.argv[1]
listed = {}
with open(os.path.join(root, "SHA256SUMS")) as f:
    for line in f:
        digest, name = line.rstrip("\n").split("  ", 1)
        listed[name] = digest
on_disk = {n for n in os.listdir(root) if n != "SHA256SUMS"}
assert on_disk == set(listed), f"files and SHA256SUMS differ: {sorted(on_disk ^ set(listed))}"
for name, digest in listed.items():
    with open(os.path.join(root, name), "rb") as f:
        assert hashlib.sha256(f.read()).hexdigest() == digest, f"{name}: SHA-256 differs"
print(f"fixture checksums: {len(listed)} files match in {os.path.basename(root.rstrip('/'))}")
PY2
done

# The chain witness folds the public biodiversity export where the repository
# keeps it (delphi/real_data); its SHA-256 must be the one the Python
# recording it is compared with names.
python3 -I - "$CHECK_ROOT" <<'PY3' || fail 'the biodiversity export is not the one the recording was made from'
import hashlib, json, os, sys
root = sys.argv[1]
csv = os.path.join(root, "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv")
with open(os.path.join(root, "queue-rs/polis-pca-kmeans/tests/fixtures/kmeans/biodiversity.json")) as f:
    recorded = json.load(f)["votes_csv_sha256"]
with open(csv, "rb") as f:
    assert hashlib.sha256(f.read()).hexdigest() == recorded, "SHA-256 differs"
print("biodiversity export: the SHA-256 the recording names")
PY3
