#!/usr/bin/env python3
"""Check the API runner's partition, original commands, failure and cleanup."""
from collections import Counter
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("coverage", ROOT / "ci/polis_api_coverage.py")
coverage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(coverage)

# The commands in the complete check before sharding. Keep selection, features,
# profiles, order and per-suite concurrency explicit in this regression test.
EXPECTED = {
    "dependency-rule": ["cargo tree --locked -p polis-api -e normal,build,dev --prefix none"],
    "vendor-postgres": ["python3 ci/vendor_postgres.py"],
    "vendor-tests": ["python3 -m unittest discover -s ci -p test_vendor_postgres.py -v"],
    "toolchain": ["rustup show active-toolchain"],
    "format": ["cargo fmt -p polis-api --check"],
    "clippy": ["cargo clippy --locked -p polis-api --all-targets -- -D warnings"],
    "clippy-db": ["cargo clippy --locked -p polis-api --all-targets --features db-tests -- -D warnings"],
    "db-current": ["cargo run --locked -p polis-api --example older_database_shape -- remove threads=2 shape=current",
                   "cargo test --locked -p polis-api --features db-tests threads=2 shape=current"],
    "sustained-votes": ["cargo test --release --locked -p polis-api --features db-tests sustained_votes_keep_delivering -- --nocapture threads=2 shape=current"],
    "db-older": ["cargo run --locked -p polis-api --example older_database_shape -- install threads=2 shape=current",
                 "cargo test --locked -p polis-api --features db-tests threads=2 shape=older",
                 "cargo run --locked -p polis-api --example older_database_shape -- remove threads=2 shape=current"],
    "release": ["cargo build --locked --release -p polis-api"],
    "api-image": ["docker build --build-arg GIT_HASH=source -t polis-api:test -f polis-api/Dockerfile .."],
    "version-images": ["docker build --build-arg GIT_HASH=source -t polis-version-server:test -f server/Dockerfile .",
                       "python3 queue-rs/polis-api/conformance/version-images.py --node-image polis-version-server:test --rust-image polis-api:test"],
    "startup-health": ["image-start.sh", "python3 -m unittest discover -s scripts/tests -p test_api_health.py -v"],
    "nginx-routing": ["nginx-routing.sh"],
    "shadow-failures": ["nginx-shadow.sh"],
    "shadow-stack": ["shadow-stack.sh"],
    "statement-importance": ["statement-importance-run.sh"],
}

STUB = r'''#!/usr/bin/env bash
name="${0##*/}"
args="$*"
args="${args//$CHECK_SOURCE_ROOT\//}"
if [ "$name" = docker ]; then
  printf '%s\n' "$*" >> "$DOCKER_LOG"
  case "$1" in
    run) echo owned-container-id; exit ;;
    build) ;;
    *) exit ;;
  esac
fi
if [ "$name" = python3 ] && [[ "$args" = *ci/host_ports.py* ]]; then exit; fi
if [ "$name" = cargo ] && { [ "$1" = test ] || [ "$1" = run ]; }; then
  args="$args threads=${RUST_TEST_THREADS:-unset} shape=${POLIS_API_TEST_DATABASE_SHAPE:-current}"
fi
printf 'COMMAND\t%s %s\n' "$name" "$args" >&2
if [ "$name" = cargo ] && [ "$1" = test ] && [ "${FAIL_TEST:-}" = "${POLIS_API_TEST_DATABASE_SHAPE:-current}" ]; then exit 23; fi
'''


def commands(text):
    result, active = {}, None
    for line in text.splitlines():
        if line.startswith("CHECK_POLIS_API_STEP\tstart\t"):
            active = line.split("\t")[2]
            result[active] = []
        elif line.startswith("CHECK_POLIS_API_STEP\tpass\t"):
            active = None
        elif line.startswith("COMMAND\t") and active:
            result[active].append(line.split("\t", 1)[1].rstrip())
    return result


class RunnerTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "ci/local").mkdir(parents=True)
        (self.root / "queue-rs/polis-api/conformance").mkdir(parents=True)
        for name in ("runtime.sh", "polis-api.sh", "polis-api-steps.tsv"):
            shutil.copy(ROOT / "ci/local" / name, self.root / "ci/local" / name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for name in ("cargo", "docker", "rustup", "python3"):
            self.write(self.bin / name, STUB)
        for name in ("image-start.sh", "nginx-routing.sh", "nginx-shadow.sh", "shadow-stack.sh", "statement-importance-run.sh"):
            self.write(self.root / "queue-rs/polis-api/conformance" / name,
                       '#!/usr/bin/env bash\nprintf "COMMAND\\t%s\\n" "${0##*/}"\n')
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(("POLIS_", "IMPORTANCE_", "SHADOW_STACK_", "X54_"))}
        self.env.update(PATH=f"{self.bin}:{os.environ['PATH']}", CHECK_SOURCE_ROOT=str(self.root),
                        GITHUB_SHA="source", DOCKER_LOG=str(self.root / "docker.log"),
                        POLIS_API_TEST_IMAGE="polis-api:test", POLIS_VERSION_SERVER_IMAGE="polis-version-server:test",
                        POLIS_API_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:25462/polis_api_test",
                        POLIS_AUTH_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:25462/polis_api_test",
                        COMPOSE_PROJECT_NAME="api-shards-test", RUST_TEST_THREADS="99")

    def tearDown(self):
        self.tmp.cleanup()

    def write(self, path, text):
        path.write_text(text)
        path.chmod(0o755)

    def run_check(self, *args, **env):
        return subprocess.run(["bash", str(self.root / "ci/local/polis-api.sh"), *args],
                              env={**self.env, **env}, input="", text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)

    def test_original_commands_and_order_preserved(self):
        run = self.run_check()
        self.assertEqual(run.returncode, 0, run.stdout)
        self.assertEqual(list(commands(run.stdout)), list(EXPECTED))
        self.assertEqual(commands(run.stdout), EXPECTED)

    def test_every_step_in_exactly_one_shard_with_identical_commands(self):
        seen = {}
        for shard in dict.fromkeys(row[1] for row in coverage.partition()):
            run = self.run_check("--shard", shard)
            self.assertEqual(run.returncode, 0, run.stdout)
            part = commands(run.stdout)
            self.assertEqual(list(part), [n for n, s, _ in coverage.partition() if s == shard])
            self.assertFalse(seen.keys() & part.keys())
            seen.update(part)
        self.assertEqual(seen, EXPECTED)

    def test_child_reading_stdin_cannot_consume_later_steps(self):
        self.write(self.root / "queue-rs/polis-api/conformance/shadow-stack.sh",
                   '#!/usr/bin/env bash\ncat >/dev/null\nprintf "COMMAND\\tshadow-stack.sh\\n"\n')
        run = self.run_check()
        self.assertEqual(run.returncode, 0, run.stdout)
        self.assertEqual(commands(run.stdout), EXPECTED)

    def test_database_shards_own_separate_instances_and_clean_up(self):
        for shard in ("db-current", "db-older", "sustained-votes"):
            run = self.run_check("--shard", shard)
            self.assertEqual(run.returncode, 0, run.stdout)
        log = (self.root / "docker.log").read_text().splitlines()
        starts = [s for s in log if s.startswith("run ")]
        self.assertEqual(len(starts), 3)
        for shard in ("db-current", "db-older", "sustained-votes"):
            self.assertTrue(any(f"--name api-shards-test-{shard}-pg " in s for s in starts))
        self.assertEqual(log.count("rm -fv owned-container-id"), 3)

    def test_older_failure_propagates_and_removes_fixture_and_instance(self):
        run = self.run_check("--shard", "db-older", FAIL_TEST="older")
        self.assertEqual(run.returncode, 23, run.stdout)
        self.assertEqual(commands(run.stdout)["db-older"], EXPECTED["db-older"])
        self.assertNotIn("CHECK_POLIS_API_STEP\tpass\tdb-older", run.stdout)
        self.assertIn("rm -fv owned-container-id", (self.root / "docker.log").read_text())

    def test_whole_failure_is_nonzero_and_stops_before_later_steps(self):
        run = self.run_check(FAIL_TEST="current")
        self.assertEqual(run.returncode, 23, run.stdout)
        self.assertNotIn("sustained-votes", commands(run.stdout))
        self.assertNotIn("CHECK_POLIS_API_STEP\tpass\tdb-current", run.stdout)

    def test_missing_or_empty_inventory_fails_before_any_command(self):
        path = self.root / "ci/local/polis-api-steps.tsv"
        path.unlink()
        self.assertNotEqual(self.run_check().returncode, 0)
        path.write_text("")
        self.assertNotEqual(self.run_check().returncode, 0)
        self.assertFalse((self.root / "docker.log").exists())

    def test_unknown_shard_refused_before_any_command(self):
        run = self.run_check("--shard", "missing")
        self.assertEqual(run.returncode, 2)
        self.assertFalse((self.root / "docker.log").exists())


class CoverageTests(unittest.TestCase):
    def test_names_and_counts_include_ignored_and_filtered(self):
        self.assertEqual(coverage.evidence("test abc::test ... ignored, manual"), ("test", "test abc::test [ignored]"))
        self.assertEqual(coverage.evidence("test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 3 filtered out; finished in 1.0s"),
                         ("rust-result", "ok. 2 passed; 0 failed; 1 ignored; 0 measured; 3 filtered out"))
        self.assertEqual(coverage.evidence("test_ok (suite.Class.test_ok) ... ok"), ("test", "test_ok (suite.Class.test_ok) [ok]"))

    def test_statement_importance_lists_each_named_assertion(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "importance.log"
            path.write_text('CHECK_POLIS_API_STEP\tstart\tstatement-importance\n'
                            '{\n  "checks": [\n    "head",\n    "zero-statements"\n  ]\n}\n'
                            'statement importance: 2 passed\n'
                            'CHECK_POLIS_API_STEP\tpass\tstatement-importance\n')
            got = coverage.read_log(path)["statement-importance"]
            self.assertEqual(got[("importance-test", "head")], 1)
            self.assertEqual(got[("importance-test", "zero-statements")], 1)
            self.assertEqual(got[("importance-count", "2")], 1)

    def test_complete_logs_required_and_missing_or_repeated_tests_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            rows = coverage.partition()
            def block(name, count=1):
                return f"CHECK_POLIS_API_STEP\tstart\t{name}\n" + "test example ... ok\n" * count + f"CHECK_POLIS_API_STEP\tpass\t{name}\n"
            whole = root / "all.log"
            whole.write_text("".join(block(n) for n, _, _ in rows))
            paths = []
            for shard in dict.fromkeys(s for _, s, _ in rows):
                path = root / shard
                path.write_text("".join(block(n) for n, s, _ in rows if s == shard))
                paths.append(path)
            coverage.compare(whole, paths)
            for wrong in (paths[:-1], paths + [paths[0]]):
                with self.assertRaises(ValueError): coverage.compare(whole, wrong)
            saved = paths[0].read_text()
            for bad in (saved.replace("test example ... ok\n", "", 1),
                        saved.replace("test example ... ok\n", "test example ... ignored\n", 1),
                        saved.replace("test example ... ok\n", "test example ... ok\n" * 2, 1),
                        saved.rsplit("CHECK_POLIS_API_STEP\tpass", 1)[0]):
                paths[0].write_text(bad)
                with self.assertRaises(ValueError): coverage.compare(whole, paths)


if __name__ == "__main__":
    unittest.main()
