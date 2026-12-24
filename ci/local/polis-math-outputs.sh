#!/usr/bin/env bash
# The math outputs crate's checks (queue-rs/polis-math-outputs): format,
# clippy, its tests, the source scan (as polis-pca-kmeans': nothing in the
# library, that is src/ outside src/bin/, reaches files, network, clock,
# environment, threads, processes, output, global state, an unordered hash map
# or a fused multiply-add, save the unit tests' one fixture reader,
# src/test_fixtures.rs; the binary under src/bin/ may in addition use standard
# input, standard output, standard error and the process exit code), the
# fixture checksums, the dependents rule, and the ported routines rule.
#
# The dependents rule: the packages that depend on this crate are exactly
# polis-queue-adapter, by a normal dependency (the root package of the
# workspace, which builds polis-jobs: the images build from queue-rs alone, so
# the crate is compiled where the math worker is), and the parity harness
# polis-math-parity, by a dev-dependency (its routing weights test); and the
# one package that depends on that harness is polis-queue-adapter, by a
# normal dependency. Any other edge, of any kind, fails. Every package that
# depends on polis-queue-adapter compiles this crate with it; that is cargo's
# doing and is not an edge of its own.
#
# The ported routines rule: no source file, manifest, lockfile or README
# under queue-rs names a crate or a module of routines ported from another
# library's machine code (a fixture's note of how it was recorded may). The one product
# such a routine once served here (the participants' correlations) is added
# in plain written order (src/participant_info.rs).
#
# The crate's own test crate_dependencies_are_the_allowed_list holds its
# dependency list, and its tests/copies.rs holds every copied fixture to its
# original. These are review aids, not a proof: someone editing this script
# defeats them.
. "$(dirname "$0")/runtime.sh"

CRATE=queue-rs/polis-math-outputs
fail() { printf 'check-polis-math-outputs: %s\n' "$*" >&2; exit 1; }

(
  cd "$CHECK_ROOT/queue-rs"
  rustup show active-toolchain
  cargo fmt -p polis-math-outputs --check
  cargo clippy --locked -p polis-math-outputs --all-targets -- -D warnings
  cargo test --locked -p polis-math-outputs
)

# The source scan. A line that is only a comment is not code. The library
# (every file under src/ except src/bin/) is held to the whole list. A binary
# under src/bin/ is a harness around the library, not the library: it may read
# standard input, write standard output and standard error, and end with a
# process exit code, and is held to everything else on the list (no files, no
# network, no clock, no environment or arguments, no threads, no other part
# of std::process, no dbg!).
python3 -I - "$CHECK_ROOT/$CRATE/src" <<'PY' || fail 'the source scan found a forbidden item under src/'
import pathlib, re, sys
forbidden = [r"std::fs", r"std::net", r"std::time", r"std::env", r"std::thread", r"std::process",
             r"std::io::stdout", r"std::io::stderr", r"\b(?:e?print(?:ln)?|dbg)!",
             # Standard input, and the standard streams reached through io:: or a
             # grouped import of std::io.
             r"std::io::stdin", r"\bio::std(?:in|out|err)\b", r"std::io::\{[^}]*\bstd(?:in|out|err)\b",
             r"\bstatic\s+mut\b", r"\bthread_local!", r"\bunsafe\b", r"\brand\b", r"\btokio\b",
             r"\bpostgres\b", r"\brayon\b", r"\bHashMap\b", r"\bHashSet\b", r"\bmul_add\b",
             # A grouped import, use std::{fs, ...}, names no std::fs.
             r"std::\{.*\b(?:fs|net|time|env|thread|process|io)\b"]
# The two allowed uses, each in a unit test only (compiled into tests, never
# into the library): the unit tests' fixture reader (src/test_fixtures.rs,
# `#[cfg(test)]` in src/lib.rs), and the capture's comparison printing its
# count of fields compared (src/atoms/tests.rs, seen with --nocapture).
allowed = {("test_fixtures.rs", 'std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))'),
           ("atoms/tests.rs", "println!(")}
# The scan checks itself first: each line on the left must be refused, each on
# the right must pass.
refused = ["use std::{fs::File, io};", "use std::{env};", "use std::{collections::BTreeMap, net::TcpStream};",
           "use std::{io};", "use std::io::{stdout, Write};", "let s = io::stdout();",
           "std::io::stdin().read_line(&mut s)", "use std::{io::Write};"]
passed = ["use std::collections::{BTreeMap, BTreeSet};", "use std::{collections::BTreeMap};"]
for code in refused:
    assert any(re.search(p, code) for p in forbidden), f"the scan would let through: {code}"
for code in passed:
    assert not any(re.search(p, code) for p in forbidden), f"the scan would refuse: {code}"
# The rule for src/bin/: the same list, less standard input, output, error
# and the print macros, and with std::process narrowed to std::process::exit.
# dbg! stays refused.
let_through = {r"std::process", r"std::io::stdout", r"std::io::stderr", r"\b(?:e?print(?:ln)?|dbg)!",
               r"std::io::stdin", r"\bio::std(?:in|out|err)\b", r"std::io::\{[^}]*\bstd(?:in|out|err)\b"}
assert let_through <= set(forbidden), "the src/bin/ rule names a pattern the library list does not have"
forbidden_bin = [p for p in forbidden if p not in let_through] + [
    r"std::process(?!::exit\()", r"\bdbg!"]
# The src/bin/ rule checks itself the same way. What a binary may do must still
# be refused in the library.
bin_refused = ["std::process::Command::new(\"sh\")", "use std::process::Command;", "use std::process;",
               "std::process::abort()", "let a = std::env::args();", "std::fs::read(\"x\")",
               "std::fs::write(\"x\", b)", "std::net::TcpStream::connect(a)", "std::thread::spawn(f)",
               "std::time::Instant::now()", "dbg!(x);", "use std::{fs, io};", "let m = HashMap::new();",
               "x.mul_add(y, z)", "unsafe { f() }"]
bin_passed = ["std::process::exit(2)", "std::io::stdin().read_to_string(&mut text)",
              "let mut stdout = std::io::stdout().lock();", "let e = std::io::stderr();",
              'eprintln!("math-chain: refused: {reason}");', 'println!("{out}");', "use std::io::{Read, Write};"]
for code in bin_refused:
    assert any(re.search(p, code) for p in forbidden_bin), f"the src/bin/ rule would let through: {code}"
    assert any(re.search(p, code) for p in forbidden), f"the library scan would let through: {code}"
for code in bin_passed:
    assert not any(re.search(p, code) for p in forbidden_bin), f"the src/bin/ rule would refuse: {code}"
for code in bin_passed[:-1]:
    assert any(re.search(p, code) for p in forbidden), f"the library scan would let through: {code}"
root = pathlib.Path(sys.argv[1])
found = 0
binaries = 0
for path in sorted(root.rglob("*.rs")):
    in_bin = path.relative_to(root).parts[0] == "bin"
    binaries += in_bin
    patterns = forbidden_bin if in_bin else forbidden
    for number, line in enumerate(path.read_text().splitlines(), 1):
        code = line.strip()
        if code.startswith("//") or (not in_bin and (path.relative_to(root).as_posix(), code) in allowed):
            continue
        for pattern in patterns:
            if re.search(pattern, code):
                print(f"{path}:{number}: {pattern}: {code}")
                found += 1
print(f"source scan: {binaries} file(s) under src/bin/ held to the binary rule")
sys.exit(1 if found else 0)
PY
echo 'source scan: nothing forbidden in the library; nothing beyond standard input, output, error and the exit code under src/bin/'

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

# The dependents rule, read from cargo metadata: every edge onto this crate
# and onto the parity harness, of any kind (normal, dev, build, renamed, by
# path, target-specific), must be one of the three the header names, and each
# of the three must be there. All features are enabled so an optional
# dependency cannot hide one.
METADATA="$(mktemp)"
trap 'rm -f "$METADATA"' EXIT
(cd "$CHECK_ROOT/queue-rs" && cargo metadata --format-version 1 --locked --all-features) > "$METADATA" \
  || fail 'cargo metadata failed'
python3 -I - "$METADATA" "$CHECK_ROOT/queue-rs" <<'PY3' || fail 'the dependents rule failed'
import json, os, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
def dependents(name):
    crate_dir = os.path.realpath(os.path.join(sys.argv[2], name))
    found = set()
    for pkg in meta["packages"]:
        if pkg["name"] == name:
            continue
        for d in pkg["dependencies"]:
            path = d.get("path")
            if d["name"] == name or (path and os.path.realpath(path) == crate_dir):
                found.add((pkg["name"], d["kind"] or "normal", d.get("target"), bool(d.get("optional")),
                           d.get("rename")))
    return found
allowed = {
    "polis-math-outputs": {("polis-queue-adapter", "normal", None, False, None),
                           ("polis-math-parity", "dev", None, False, None)},
    "polis-math-parity": {("polis-queue-adapter", "normal", None, False, None)},
}
bad = []
for name, want in allowed.items():
    found = dependents(name)
    for edge in sorted(found - want, key=repr):
        bad.append(f"{edge[0]} depends on {name} ({edge[1]}): not an allowed edge")
    for edge in sorted(want - found, key=repr):
        bad.append(f"{edge[0]} does not depend on {name} ({edge[1]}): the rule names an edge that is not there")
if bad:
    print("\n".join(bad)); sys.exit(1)
PY3
echo 'dependents rule: polis-math-outputs is depended on by polis-queue-adapter (normal) and polis-math-parity (dev) only; polis-math-parity by polis-queue-adapter (normal) only'

# The ported routines rule. The names are of the crate and the module such
# routines live in where they exist; neither is in this workspace.
if (cd "$CHECK_ROOT" && git grep -nIE 'polis[-_]ported[-_]numerics|numpy_blas' -- 'queue-rs/*.rs' 'queue-rs/*.toml' 'queue-rs/*.lock' 'queue-rs/*.md'); then
  fail 'queue-rs names a ported routine'
fi
if (cd "$CHECK_ROOT" && git grep -n math-rs -- 'queue-rs/**/Cargo.toml' 'queue-rs/Cargo.toml' 'queue-rs/Cargo.lock'); then
  fail 'a queue-rs manifest or its lockfile names math-rs'
fi
echo 'ported routines rule: queue-rs names no ported routine, and no manifest of it names a path outside it'
