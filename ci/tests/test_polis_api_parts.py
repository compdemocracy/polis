#!/usr/bin/env python3
"""Offline contract tests for the polis-api split parts, with no Docker.

Runs ci/local/polis-api.sh in a throwaway checkout with stubbed external tools
to prove command-inventory parity between the serial path, the combined native
part, and the six hosted parts (native-ordinary, native-older, native-release,
images, routing, shadow), argument validation, database-env scoping, template
cleanup on failure, Compose project checks, Makefile targets, workflow test
wiring, and the final GitHub Actions summary job in
.github/workflows/queue-rs-ci.yml.

  python3 -m unittest ci/tests/test_polis_api_parts.py -v
"""

from __future__ import annotations

import contextlib
import io
import itertools
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
PY = sys.executable

NATIVE_PARTS = ("native-ordinary", "native-older", "native-release")
NON_NATIVE_PARTS = ("images", "routing", "shadow")
HOSTED_PARTS = (*NATIVE_PARTS, *NON_NATIVE_PARTS)
ALL_MAKE_PARTS = ("native", *HOSTED_PARTS)

DOCKER_STUB = f"""#!{PY}
import json, os, sys
argv = sys.argv[1:]
occupied = set(filter(None, os.environ.get("STUB_OCCUPIED_PROJECTS", "").split(",")))
def project(args):
    for a in args:
        if a.startswith("label=com.docker.compose.project="):
            return a.split("=", 2)[2]
    return None
if argv[:1] == ["ps"] and project(argv) in occupied:
    print("c0ffee")
    sys.exit(0)
if argv[:2] in (["network", "ls"], ["volume", "ls"]) and project(argv) in occupied:
    print("res0")
    sys.exit(0)
if argv[:1] in (["ps"],) or argv[:2] in (["network", "ls"], ["volume", "ls"]):
    sys.exit(0)
with open(os.environ["STUB_LOG"], "a") as fh:
    fh.write(json.dumps(["docker", *argv]) + "\\n")
"""

CARGO_STUB = f"""#!{PY}
import json, os, sys
argv = sys.argv[1:]
shape = os.environ.get("POLIS_API_TEST_DATABASE_SHAPE", "")
threads = os.environ.get("RUST_TEST_THREADS", "")
with open(os.environ["STUB_LOG"], "a") as fh:
    fh.write(json.dumps(["cargo", *argv, f"SHAPE={{shape}}", f"THREADS={{threads}}"]) + "\\n")
if argv[:1] == ["tree"]:
    print("polis-api v0.1.0")
if os.environ.get("STUB_FAIL_OLDER_TESTS") == "1" and shape == "older" and argv[:1] == ["test"]:
    sys.exit(17)
"""

SIMPLE_STUB = f"""#!{PY}
import json, os, sys
name = os.path.basename(sys.argv[0])
argv = sys.argv[1:]
with open(os.environ["STUB_LOG"], "a") as fh:
    fh.write(json.dumps([name, *argv]) + "\\n")
"""

SCRIPT_STUB = f"""#!/usr/bin/env bash
set -euo pipefail
{PY} - "$0" "$@" <<'PY'
import json, os, sys
entry = [os.path.basename(sys.argv[1]), *sys.argv[2:]]
for key in ("COMPOSE_PROJECT_NAME", "POLIS_RECOVERY_PG_PORT", "IMPORTANCE_API_PORT", "IMPORTANCE_OFF_PORT", "SHADOW_STACK_SERVER_IMAGE"):
    if key in os.environ:
        entry.append(f"{{key}}={{os.environ[key]}}")
with open(os.environ["STUB_LOG"], "a") as fh:
    fh.write(json.dumps(entry) + "\\n")
PY
"""

PY_WRAPPER = f"""#!{PY}
import json, os, stat, sys
argv = sys.argv[1:]
if argv and argv[0].endswith("host_ports.py"):
    os.execv({PY!r}, [{PY!r}, *argv])
if argv[:1] == ["-c"] and stat.S_ISFIFO(os.fstat(0).st_mode):
    sys.stdin.read()
with open(os.environ["STUB_LOG"], "a") as fh:
    fh.write(json.dumps(["python3", *argv]) + "\\n")
"""


def write_file(path: Path, text: str, mode: int = 0o755) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(mode)


class Checkout:
    def __init__(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="polis-api-parts-")).resolve()
        self.root = self.tmp / "checkout"
        self.bin = self.tmp / "bin"
        self.log = self.tmp / "calls.jsonl"
        for rel in ("ci/local/runtime.sh", "ci/local/polis-api.sh", "ci/host_ports.py"):
            write_file(self.root / rel, (REPO / rel).read_text(), 0o644)
        (self.root / "queue-rs/polis-api").mkdir(parents=True)
        write_file(self.root / "queue-rs/polis-api/Cargo.toml", '[package]\nname = "polis-api"\n', 0o644)
        for rel in (
            "queue-rs/polis-api/conformance/image-start.sh",
            "queue-rs/polis-api/conformance/nginx-routing.sh",
            "queue-rs/polis-api/conformance/nginx-shadow.sh",
            "queue-rs/polis-api/conformance/shadow-stack.sh",
            "queue-rs/polis-api/conformance/statement-importance-run.sh",
        ):
            write_file(self.root / rel, SCRIPT_STUB, 0o755)
        write_file(self.bin / "docker", DOCKER_STUB)
        write_file(self.bin / "cargo", CARGO_STUB)
        write_file(self.bin / "python3", PY_WRAPPER)
        for name in ("rustup", "node"):
            write_file(self.bin / name, SIMPLE_STUB)
        write_file(
            self.bin / "git",
            "#!/usr/bin/env bash\necho a005920e194b71a1919edb026f26422fe0b687b2\n",
        )

    def run(self, *args: str, clear_db: bool = False, **extra_env: str) -> tuple[subprocess.CompletedProcess, list[list[str]]]:
        self.log.unlink(missing_ok=True)
        env = {
            k: v
            for k, v in os.environ.items()
            if k not in (
                "POLIS_API_TEST_DATABASE_URL",
                "POLIS_AUTH_TEST_DATABASE_URL",
                "POLIS_API_TEST_IMAGE",
                "IMPORTANCE_API_IMAGE",
                "POLIS_VERSION_SERVER_IMAGE",
                "IMPORTANCE_PROJECT",
                "SHADOW_STACK_PROJECT",
                "IMPORTANCE_PG_PORT",
                "IMPORTANCE_API_PORT",
                "IMPORTANCE_OFF_PORT",
                "X54_NGINX_PORT",
                "X54_FILES_PORT",
                "SHADOW_STACK_PORT",
                "SHADOW_STACK_TLS_PORT",
                "GITHUB_SHA",
                "CHECK_SOURCE_ROOT",
                "POLIS_ROUTING_JOBS_BIN",
                "POLIS_TEST_SOURCE_AGREE",
            )
        }
        env["PATH"] = f"{self.bin}{os.pathsep}{os.environ['PATH']}"
        env["STUB_LOG"] = str(self.log)
        if not clear_db:
            env["POLIS_API_TEST_DATABASE_URL"] = "postgresql://postgres@127.0.0.1:25462/polis_api_test"
            env["POLIS_AUTH_TEST_DATABASE_URL"] = "postgresql://postgres@127.0.0.1:25462/polis_api_test"
        env.update(extra_env)
        proc = subprocess.run(
            ["bash", str(self.root / "ci/local/polis-api.sh"), *args],
            cwd=self.root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        return proc, calls

    def close(self) -> None:
        for path in self.tmp.rglob("*"):
            if path.is_dir() and not path.is_symlink():
                path.chmod(stat.S_IRWXU)
        shutil.rmtree(self.tmp)


class PolisApiPartsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.c = Checkout()

    def tearDown(self) -> None:
        self.c.close()

    def test_serial_native_and_six_hosted_parts_execute_exact_same_commands(self) -> None:
        serial_proc, serial_calls = self.c.run()
        self.assertEqual(serial_proc.returncode, 0, serial_proc.stdout)
        self.assertEqual(len(serial_calls), 30, serial_calls)

        native_proc, native_calls = self.c.run("--part", "native")
        self.assertEqual(native_proc.returncode, 0, native_proc.stdout)
        self.assertEqual(len(native_calls), 21, native_calls)
        self.assertEqual(native_calls, serial_calls[:21])

        part_calls: dict[str, list[list[str]]] = {}
        for part in HOSTED_PARTS:
            proc, calls = self.c.run("--part", part, clear_db=(part in NON_NATIVE_PARTS))
            self.assertEqual(proc.returncode, 0, f"{part}: {proc.stdout}")
            part_calls[part] = calls

        self.assertEqual(
            {p: len(c) for p, c in part_calls.items()},
            {
                "native-ordinary": 6,
                "native-older": 6,
                "native-release": 9,
                "images": 7,
                "routing": 1,
                "shadow": 1,
            },
        )

        # Every command in serial appears once in the union of the six hosted
        # parts, and each part preserves its exact relative order from serial.
        combined = [cmd for part in HOSTED_PARTS for cmd in part_calls[part]]
        self.assertEqual(len(combined), len(serial_calls))
        self.assertEqual(sorted(map(json.dumps, combined)), sorted(map(json.dumps, serial_calls)))

        # The three native parts partition the 21 native commands cleanly.
        native_combined = [cmd for part in NATIVE_PARTS for cmd in part_calls[part]]
        self.assertEqual(sorted(map(json.dumps, native_combined)), sorted(map(json.dumps, native_calls)))

        serial_json = [json.dumps(c) for c in serial_calls]
        for part in HOSTED_PARTS:
            pos = -1
            for cmd in part_calls[part]:
                needle = json.dumps(cmd)
                pos = serial_json.index(needle, pos + 1)
                self.assertGreaterEqual(pos, 0)

        ordinary_cmds = [json.dumps(c) for c in part_calls["native-ordinary"]]
        older_cmds = [json.dumps(c) for c in part_calls["native-older"]]
        release_cmds = [json.dumps(c) for c in part_calls["native-release"]]

        self.assertTrue(any("unlisted-vote-exit.mjs" in c for c in ordinary_cmds))
        self.assertTrue(any('"build", "--locked", "-p", "polis-math-routing", "--bin", "polis-routing-jobs"' in c for c in ordinary_cmds))
        self.assertTrue(any('"metadata", "--locked", "--format-version", "1", "--no-deps"' in c for c in ordinary_cmds))
        self.assertTrue(any("THREADS=2" in c and "SHAPE=" in c and "SHAPE=older" not in c for c in ordinary_cmds))
        self.assertTrue(any('"build", "--locked", "-p", "polis-math-routing", "--bin", "polis-routing-jobs"' in c for c in older_cmds))
        self.assertTrue(any('"metadata", "--locked", "--format-version", "1", "--no-deps"' in c for c in older_cmds))
        self.assertTrue(any("SHAPE=older" in c and "THREADS=2" in c for c in older_cmds))
        self.assertTrue(any("sustained_votes_keep_delivering" in c and "THREADS=2" in c for c in release_cmds))
        self.assertTrue(any("clippy" in c for c in release_cmds))
        self.assertTrue(any('"build", "--locked", "--release"' in c for c in release_cmds))
        self.assertEqual(part_calls["routing"][0][0], "nginx-routing.sh")
        self.assertEqual(part_calls["shadow"][0][0], "nginx-shadow.sh")
        images_names = [c[0] for c in part_calls["images"]]
        self.assertIn("shadow-stack.sh", images_names)
        self.assertIn("statement-importance-run.sh", images_names)
        self.assertIn("image-start.sh", images_names)

    def test_invalid_arguments_exit_two_without_running_commands(self) -> None:
        for argv in (
            ("--part", "unknown"),
            ("--part",),
            ("--shard", "native"),
            ("--part", "native-ordinary", "extra"),
            ("native-ordinary",),
        ):
            with self.subTest(argv=argv):
                proc, calls = self.c.run(*argv)
                self.assertEqual(proc.returncode, 2, proc.stdout)
                self.assertEqual(calls, [])

    def test_database_url_required_only_for_serial_and_native_parts(self) -> None:
        for argv in ((), ("--part", "native"), *(("--part", p) for p in NATIVE_PARTS)):
            with self.subTest(argv=argv):
                proc, _ = self.c.run(*argv, clear_db=True)
                self.assertNotEqual(proc.returncode, 0, proc.stdout)
                self.assertIn("POLIS_API_TEST_DATABASE_URL", proc.stdout)
        for part in NON_NATIVE_PARTS:
            with self.subTest(part=part):
                proc, _ = self.c.run("--part", part, clear_db=True)
                self.assertEqual(proc.returncode, 0, proc.stdout)

    def test_older_database_shape_is_removed_when_older_tests_fail(self) -> None:
        for argv, expected in (
            ((), ["remove", "install", "remove"]),
            (("--part", "native"), ["remove", "install", "remove"]),
            (("--part", "native-older"), ["install", "remove"]),
        ):
            with self.subTest(argv=argv):
                proc, calls = self.c.run(*argv, STUB_FAIL_OLDER_TESTS="1")
                self.assertEqual(proc.returncode, 17, proc.stdout)
                older_calls = [c for c in calls if "older_database_shape" in c]
                self.assertEqual([c[-3] for c in older_calls], expected, older_calls)

    def test_occupied_compose_project_blocks_only_serial_and_images(self) -> None:
        for project in ("statement-importance-ci", "shadow-stack-ci"):
            for argv in ((), ("--part", "images")):
                with self.subTest(project=project, argv=argv):
                    proc, _ = self.c.run(*argv, STUB_OCCUPIED_PROJECTS=project)
                    self.assertEqual(proc.returncode, 2, proc.stdout)
                    self.assertIn(project, proc.stdout)
            for part in ("native", *NATIVE_PARTS, "routing", "shadow"):
                with self.subTest(project=project, part=part):
                    proc, _ = self.c.run(
                        "--part",
                        part,
                        clear_db=(part in NON_NATIVE_PARTS),
                        STUB_OCCUPIED_PROJECTS=project,
                    )
                    self.assertEqual(proc.returncode, 0, proc.stdout)

    def test_makefile_exposes_serial_and_all_part_targets(self) -> None:
        makefile = (REPO / "Makefile").read_text()
        self.assertIn("check-polis-api: ## Run polis-api checks\n\t@bash ci/local/polis-api.sh\n", makefile)
        for part in ALL_MAKE_PARTS:
            self.assertIn(f"check-polis-api-{part}:\n\t@bash ci/local/polis-api.sh --part {part}\n", makefile)

    def test_workflow_runs_parts_tests_and_triggers_on_this_file(self) -> None:
        workflow = (REPO / ".github/workflows/queue-rs-ci.yml").read_text()
        self.assertEqual(workflow.count("- 'ci/tests/test_polis_api_parts.py'"), 2)
        self.assertIn("- run: python3 -m unittest ci/tests/test_polis_api_parts.py -v", workflow)

    def test_workflow_final_job_requires_all_six_parts_to_succeed(self) -> None:
        workflow = (REPO / ".github/workflows/queue-rs-ci.yml").read_text()
        match = re.search(
            r"(?ms)^  polis-api:\n"
            r"    name: polis-api build, clippy, tests, image and nginx routing\n"
            r"    runs-on: ubuntu-24\.04\n"
            r"    needs: \[api-native-ordinary, api-native-older, api-native-release, api-images, api-routing, api-shadow\]\n"
            r"    if: \$\{\{ always\(\) \}\}\n"
            r".*?python3 - <<'PYTHON'\n(.*?)\n          PYTHON\n",
            workflow,
        )
        self.assertIsNotNone(match, "polis-api final job structure not found")
        script = textwrap.dedent(match.group(1))
        code = compile(script, "queue-rs-ci.yml::polis-api", "exec")

        def evaluate(payload: dict) -> int:
            env_prev = os.environ.get("RESULTS")
            os.environ["RESULTS"] = json.dumps(payload)
            try:
                with contextlib.redirect_stdout(io.StringIO()):
                    exec(code, {"__name__": "__main__"})
                return 0
            except SystemExit as exc:
                return int(exc.code) if isinstance(exc.code, int) else 1
            finally:
                if env_prev is None:
                    os.environ.pop("RESULTS", None)
                else:
                    os.environ["RESULTS"] = env_prev

        job_ids = (
            "api-native-ordinary",
            "api-native-older",
            "api-native-release",
            "api-images",
            "api-routing",
            "api-shadow",
        )
        statuses = ("success", "failure", "cancelled", "skipped", "")
        passed = 0
        for combo in itertools.product(statuses, repeat=len(job_ids)):
            payload = {job: {"result": status} for job, status in zip(job_ids, combo)}
            rc = evaluate(payload)
            if all(status == "success" for status in combo):
                self.assertEqual(rc, 0, combo)
                passed += 1
            else:
                self.assertNotEqual(rc, 0, combo)
        self.assertEqual(passed, 1)

        missing = {job: {"result": "success"} for job in job_ids[:-1]}
        self.assertNotEqual(evaluate(missing), 0)
        extra = {job: {"result": "success"} for job in (*job_ids, "api-extra")}
        self.assertNotEqual(evaluate(extra), 0)


if __name__ == "__main__":
    unittest.main()
