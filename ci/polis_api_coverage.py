#!/usr/bin/env python3
"""List API steps, or compare a complete run with one log from each shard.

  python3 ci/polis_api_coverage.py
  python3 ci/polis_api_coverage.py whole.log shard-*.log > coverage.tsv

Logs must come from the same source tree and toolchain. This checks completion,
step ownership, Rust/Python test names and result counts (including ignored and
filtered tests), and conformance case labels. It does not replace assertions in
the underlying suites or treat a partial run as passing evidence.
"""
from collections import Counter
from pathlib import Path
import json
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
RUNNER = ROOT / "ci/local/polis-api.sh"


def inventory(shard="all"):
    output = subprocess.check_output(["bash", str(RUNNER), "--list", shard], text=True)
    return [tuple(line.split("\t", 2)) for line in output.splitlines()]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def partition():
    rows = inventory()
    require(rows, "empty step inventory")
    names = [row[0] for row in rows]
    require(len(names) == len(set(names)), "duplicate step in whole check")
    shards = list(dict.fromkeys(row[1] for row in rows))
    pieces = [row for shard in shards for row in inventory(shard)]
    require(Counter(rows) == Counter(pieces), "shards are not an exact partition")
    return rows


def evidence(line):
    # Names, not durations or measured latency/connection counts. Repeated
    # labels remain repeated: two cases with one label must still run twice.
    if match := re.match(r"^(test .+?|test_\S+ \(.+?\)) \.\.\.(?: (ok|ignored|FAILED|skipped))?", line):
        return "test", f"{match[1]} [{match[2] or 'nocapture'}]"
    if match := re.match(r"^test result: (.+?); finished in ", line):
        return "rust-result", match[1]
    if match := re.match(r"^Ran (\d+) tests? in ", line):
        return "python-count", match[1]
    if line.startswith("ok "):
        return "case", line.split(":", 1)[0]
    if line.startswith("PASS:"):
        return "suite", line
    if match := re.match(r"^statement importance: (\d+) passed$", line):
        return "importance-count", match[1]
    return None


def read_log(path):
    steps = {}
    active = None
    importance_checks = False
    for line in Path(path).read_text().splitlines():
        if line.startswith("CHECK_POLIS_API_STEP\t"):
            _, status, name = line.split("\t")
            if status == "start":
                require(active is None, f"{path}: incomplete step {active}")
                require(name not in steps, f"{path}: duplicate step {name}")
                steps[name] = Counter()
                active = name
                importance_checks = False
            else:
                require(status == "pass" and active == name, f"{path}: invalid completion {line}")
                active = None
        elif active is not None:
            if item := evidence(line):
                steps[active][item] += 1
            if active == "statement-importance":
                value = line.strip()
                if value == '"checks": [':
                    importance_checks = True
                elif importance_checks and value.startswith("]"):
                    importance_checks = False
                elif importance_checks:
                    steps[active][("importance-test", json.loads(value.rstrip(",")))] += 1
    require(active is None, f"{path}: incomplete step {active}")
    require(steps, f"{path}: no steps")
    return steps


def compare(whole, shard_logs):
    rows = partition()
    expected = [row[0] for row in rows]
    owners = {name: owner for name, owner, _ in rows}
    full = read_log(whole)
    require(list(full) == expected, "whole run did not complete every step in order")
    pieces = {}
    for path in shard_logs:
        part = read_log(path)
        require(set(part) <= set(expected), f"{path}: unknown step")
        owner = owners[next(iter(part))]
        require(list(part) == [n for n in expected if owners[n] == owner],
                f"{path}: not one complete shard")
        require(not (pieces.keys() & part.keys()), f"{path}: repeated shard")
        pieces.update(part)
    require(pieces.keys() == full.keys(), "missing shard steps")
    for name in expected:
        require(full[name] == pieces[name],
                f"{name}: coverage differs; whole-only={full[name] - pieces[name]}, "
                f"shard-only={pieces[name] - full[name]}")
    return rows, full


def main():
    if len(sys.argv) == 1:
        for name, owner, description in partition():
            print(f"{name}\t{owner}\t{description}")
        return
    require(len(sys.argv) >= 3, "supply a whole log and each shard log")
    rows, full = compare(sys.argv[1], sys.argv[2:])
    print("step\tshard\tkind\tname/result\twhole count\tshard count")
    for name, owner, description in rows:
        print(f"{name}\t{owner}\tstep\t{description}\t1\t1")
        for (kind, label), count in sorted(full[name].items()):
            print(f"{name}\t{owner}\t{kind}\t{label}\t{count}\t{count}")
    print(f"PASS: {len(rows)} steps, {len(set(r[1] for r in rows))} shards, "
          f"{sum(sum(c.values()) for c in full.values())} matching evidence records")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
