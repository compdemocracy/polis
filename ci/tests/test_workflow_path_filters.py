#!/usr/bin/env python3
"""Deterministic tests for workflow path filtering and required-check reporting.

Standard library only:
    python3 -m unittest ci/tests/test_workflow_path_filters.py

Covers:
  1. Workflow YAML contract: zero workflow-level `paths:` on filtered required
     workflows, exact required check names preserved, always-running
     aggregators (`if: always()`), and exhaustive truth-table verification.
  2. Exhaustive repository path coverage across 100% of tracked files from
     `git ls-files`.
  3. Replay of real commits through the exact matcher code.
"""

from __future__ import annotations

import itertools
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ci"))
import workflow_path_filter as wpf  # noqa: E402


def _vote_conventions_workflow() -> Path:
    matches = sorted((ROOT / ".github/workflows").glob("vote-convention-*.yml"))
    if len(matches) != 1:
        raise AssertionError(f"expected one vote-convention workflow, got {matches}")
    return matches[0]


# Map logical workflow key -> (workflow Path, required job ID, optional display name,
#                              heavy job IDs, uses_always_aggregator)
MANAGED_WORKFLOWS = {
    "coordinator": (
        ROOT / ".github/workflows/coordinator-ci.yml",
        "coordinator-required",
        "Coordinator S1/S2 required",
        (),
        False,  # single always-running job (preserves coordinator campaign contract)
    ),
    "cypress-tests": (
        ROOT / ".github/workflows/cypress-tests.yml",
        "cypress-run",
        None,
        ("images", "cypress"),
        True,
    ),
    "server-integration": (
        ROOT / ".github/workflows/jest-server-test.yml",
        "server-integration-tests",
        None,
        ("server-integration-run",),
        True,
    ),
    "collective-statement-recordings": (
        ROOT / ".github/workflows/collective-statement-recordings.yml",
        "replay",
        None,
        ("replay-run",),
        True,
    ),
    "vote-conventions": (
        _vote_conventions_workflow(),
        "two-convention",
        "two storage conventions",
        ("two-convention-run",),
        True,
    ),
    "lint": (
        ROOT / ".github/workflows/lint.yml",
        "eslint",
        None,
        ("eslint-run",),
        True,
    ),
    "delphi-characterization": (
        ROOT / ".github/workflows/delphi-characterization.yml",
        "replay",
        None,
        ("replay-run",),
        True,
    ),
    "python-ci": (
        ROOT / ".github/workflows/python-ci.yml",
        "test",
        None,
        ("deploy-hooks", "images", "shard"),
        True,
    ),
    "mixed-identity": (
        ROOT / ".github/workflows/mixed-identity.yml",
        "small",
        None,
        ("small-run",),
        True,
    ),
}


def parse_workflow_structure(text: str) -> dict:
    """Minimal stdlib parser for GitHub Actions `on:` and `jobs:` blocks."""
    lines = text.splitlines()
    on_start = next((i for i, l in enumerate(lines) if re.match(r"^on:\s*$", l)), None)
    jobs_start = next((i for i, l in enumerate(lines) if re.match(r"^jobs:\s*$", l)), None)
    if on_start is None or jobs_start is None:
        raise AssertionError("workflow missing top-level on: or jobs:")

    on_lines = []
    for l in lines[on_start + 1 :]:
        if l and not l[0].isspace() and not l.startswith("#"):
            break
        on_lines.append(l)

    jobs: dict[str, dict] = {}
    cur_id: str | None = None
    cur_lines: list[str] = []
    for l in lines[jobs_start + 1 :]:
        if l and not l[0].isspace() and not l.startswith("#"):
            break
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", l)
        if m:
            if cur_id is not None:
                jobs[cur_id] = _parse_job_block(cur_lines)
            cur_id = m.group(1)
            cur_lines = []
        elif cur_id is not None:
            cur_lines.append(l)
    if cur_id is not None:
        jobs[cur_id] = _parse_job_block(cur_lines)

    return {"on_lines": on_lines, "jobs": jobs}


def _parse_job_block(lines: list[str]) -> dict:
    info: dict[str, object] = {
        "name": None,
        "if": None,
        "needs": [],
        "continue_on_error": False,
        "raw": "\n".join(lines),
    }
    in_steps = False
    for idx, l in enumerate(lines):
        if re.match(r"^    steps:\s*$", l):
            in_steps = True
            continue
        if in_steps:
            if re.match(r"^\s+continue-on-error:", l):
                info["continue_on_error"] = True
            continue
        m_name = re.match(r"^    name:\s*(.+)$", l)
        if m_name:
            info["name"] = m_name.group(1).strip().strip("'\"")
        m_if = re.match(r"^    if:\s*(.+)$", l)
        if m_if:
            info["if"] = m_if.group(1).strip()
        m_needs = re.match(r"^    needs:\s*(.*)$", l)
        if m_needs:
            val = m_needs.group(1).strip()
            if val.startswith("[") and val.endswith("]"):
                info["needs"] = [x.strip().strip("'\"") for x in val[1:-1].split(",") if x.strip()]
            elif val:
                info["needs"] = [val.strip("'\"")]
            else:
                items = []
                for l2 in lines[idx + 1 :]:
                    m_item = re.match(r"^      -\s+(.+)$", l2)
                    if m_item:
                        items.append(m_item.group(1).strip().strip("'\""))
                    elif l2.strip() and not l2.strip().startswith("#"):
                        break
                info["needs"] = items
        if re.match(r"^    continue-on-error:", l):
            info["continue_on_error"] = True
    return info


class RequiredReportingAndTruthTableTests(unittest.TestCase):
    """Test 1: Required check names, always-reporting jobs, and full truth table."""

    def test_every_managed_workflow_has_no_workflow_level_paths_and_preserves_required_job(self):
        self.assertEqual(set(MANAGED_WORKFLOWS), set(wpf.WORKFLOW_RULES))
        for wf_key, (wf_path, req_job_id, req_display, heavy_jobs, uses_agg) in MANAGED_WORKFLOWS.items():
            with self.subTest(workflow=wf_key, file=wf_path.name):
                self.assertTrue(wf_path.is_file(), f"missing workflow {wf_path}")
                text = wf_path.read_text(encoding="utf-8")
                parsed = parse_workflow_structure(text)

                # Never filter at workflow on: level (would leave required checks pending).
                for line in parsed["on_lines"]:
                    stripped = line.strip()
                    if stripped.startswith("#"):
                        continue
                    self.assertFalse(
                        re.match(r"^paths(-ignore)?:", stripped),
                        f"{wf_path.name} must not define workflow-level {stripped!r}",
                    )

                jobs = parsed["jobs"]
                self.assertIn(req_job_id, jobs, f"{wf_path.name} missing required job {req_job_id}")
                req_job = jobs[req_job_id]
                self.assertFalse(req_job["continue_on_error"], f"{wf_path.name}:{req_job_id} must not continue-on-error")
                if req_display is not None:
                    self.assertEqual(req_job["name"], req_display)
                else:
                    self.assertIsNone(req_job["name"])

                if uses_agg:
                    self.assertIn("changes", jobs, f"{wf_path.name} missing changes job")
                    self.assertIn(f"--workflow {wf_key}", jobs["changes"]["raw"])
                    self.assertEqual(req_job["if"], "always()", f"{wf_path.name}:{req_job_id} must run if: always()")
                    self.assertIn("changes", req_job["needs"])
                    self.assertIn("workflow_path_filter.py check-result", req_job["raw"])
                    self.assertIn("--changes-result", req_job["raw"])
                    for hjob in heavy_jobs:
                        self.assertIn(hjob, jobs, f"{wf_path.name} missing heavy job {hjob}")
                        self.assertIn("changes", jobs[hjob]["needs"])
                        self.assertIn("needs.changes.outputs.", jobs[hjob]["if"] or "")
                        self.assertIn(hjob, req_job["needs"])
                        self.assertIn(f"needs.{hjob}.result", req_job["raw"])
                else:
                    # coordinator-ci.yml single always-running job contract:
                    self.assertIsNone(req_job["if"])
                    self.assertIn(f"--workflow {wf_key}", req_job["raw"])
                    self.assertIn("fetch-depth: 0", req_job["raw"])
                    self.assertIn("npm ci --prefix server", req_job["raw"])
                    self.assertIn("python coordinator-rs/ci/run.py", req_job["raw"])

                # Cross-check with PyYAML if available in this environment.
                try:
                    import yaml  # type: ignore

                    loaded = yaml.safe_load(text)
                    self.assertIn(req_job_id, loaded["jobs"])
                except ModuleNotFoundError:
                    pass

    def test_required_result_truth_table_exhaustive(self):
        changes_states = ("success", "failure", "cancelled", "skipped", "")
        changed_values = ("true", "false", "", "yes", "0")
        job_results = ("success", "failure", "cancelled", "skipped", "timed_out", "")

        for ch_res, changed, j_res in itertools.product(changes_states, changed_values, job_results):
            expected_pass = (
                ch_res == "success"
                and (
                    (changed in ("true", "false") and j_res == "success")
                    or (changed == "false" and j_res == "skipped")
                )
            )
            with self.subTest(changes_result=ch_res, changed=changed, job_result=j_res):
                ok, _ = wpf.evaluate_required_result(changed=changed, job_result=j_res, changes_result=ch_res)
                self.assertEqual(ok, expected_pass)

    def test_cli_check_result_matches_truth_table(self):
        cases = [
            ("success", "true", "success", 0),
            ("success", "false", "skipped", 0),
            ("success", "false", "success", 0),
            ("success", "true", "skipped", 1),
            ("success", "true", "failure", 1),
            ("success", "false", "failure", 1),
            ("success", "true", "cancelled", 1),
            ("success", "false", "cancelled", 1),
            ("success", "true", "timed_out", 1),
            ("success", "", "skipped", 1),
            ("failure", "false", "skipped", 1),
            ("cancelled", "false", "skipped", 1),
        ]
        script = str(ROOT / "ci/workflow_path_filter.py")
        for ch_res, changed, j_res, want_rc in cases:
            with self.subTest(ch_res=ch_res, changed=changed, j_res=j_res):
                proc = subprocess.run(
                    [
                        sys.executable,
                        script,
                        "check-result",
                        "--name",
                        "unit",
                        "--changes-result",
                        ch_res,
                        "--changed",
                        changed,
                        "--result",
                        j_res,
                    ],
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(proc.returncode, want_rc, proc.stdout + proc.stderr)

    def test_fail_open_on_non_pr_events_and_missing_base(self):
        for event in ("push", "workflow_dispatch", "merge_group", "schedule", ""):
            for wf in wpf.WORKFLOW_RULES:
                decisions, _, _ = wpf.evaluate_workflow(wf, ["README.md"], event=event)
                self.assertTrue(all(decisions.values()), f"{wf} must fail open on event={event!r}")

        for wf in wpf.WORKFLOW_RULES:
            decisions, _, _ = wpf.evaluate_workflow(wf, None, event="pull_request")
            self.assertTrue(all(decisions.values()), f"{wf} must fail open when changed_files is None")

        # Verify resolve_changed_files returns None in a single-commit repo with unknown base.
        with tempfile.TemporaryDirectory() as tmp:
            troot = Path(tmp)
            subprocess.run(["git", "init", "-q"], cwd=troot, check=True)
            subprocess.run(["git", "config", "user.email", "test@example.com"], cwd=troot, check=True)
            subprocess.run(["git", "config", "user.name", "Test"], cwd=troot, check=True)
            (troot / "README.md").write_text("hello\n", encoding="utf-8")
            subprocess.run(["git", "add", "README.md"], cwd=troot, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=troot, check=True)
            self.assertIsNone(wpf.resolve_changed_files(troot, base_sha="0" * 40))
            self.assertIsNone(wpf.resolve_changed_files(troot, base_sha="deadbeef" * 5))

            # Second commit: verify normal diff and rename detection (--no-renames lists old + new).
            (troot / "server/src").mkdir(parents=True)
            (troot / "server/src/a.ts").write_text("export const a = 1;\n", encoding="utf-8")
            subprocess.run(["git", "add", "server/src/a.ts"], cwd=troot, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "add"], cwd=troot, check=True)
            base = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=troot, text=True).strip()
            subprocess.run(["git", "mv", "server/src/a.ts", "docs_moved.txt"], cwd=troot, check=True)
            subprocess.run(["git", "commit", "-q", "-m", "rename"], cwd=troot, check=True)
            changed = wpf.resolve_changed_files(troot, base_sha=base)
            self.assertEqual(sorted(changed or []), ["docs_moved.txt", "server/src/a.ts"])
            decisions, _, _ = wpf.evaluate_workflow("server-integration", changed, event="pull_request")
            self.assertTrue(decisions["run"], "moving a file out of server/src must still trigger")


    def test_dotfile_and_relative_prefix_matching(self):
        self.assertTrue(wpf.match_rule([".github/workflows/lint.yml"], [".github/workflows/lint.yml"]))
        self.assertTrue(wpf.match_rule(["./.github/workflows/lint.yml"], [".github/workflows/lint.yml"]))
        self.assertTrue(wpf.match_rule(["delphi/.dockerignore"], ["delphi/.dockerignore"]))
        self.assertFalse(wpf.match_rule(["github/workflows/lint.yml"], [".github/workflows/lint.yml"]))

    def test_deploy_hooks_host_script_covers_all_extracted_hook_tests(self):
        script = ROOT / "scripts/test-deploy-hooks-host.sh"
        self.assertTrue(script.is_file())
        text = script.read_text(encoding="utf-8")
        self.assertIn("command -v jq", text)
        self.assertIn("scripts/tests/test_topic_report_compose.py", text)
        self.assertIn("scripts/tests/test_vote_writer_compose.py", text)
        for rel in wpf.DEPLOY_HOOK_TEST_FILES:
            self.assertIn(rel, text, f"host script missing {rel}")
            self.assertTrue((ROOT / rel).is_file(), f"missing test file {rel}")


class RepoWidePathCoverageTests(unittest.TestCase):
    """Test 2: Exhaustive coverage across 100% of tracked files in git ls-files."""

    @classmethod
    def setUpClass(cls):
        cls.all_files = subprocess.check_output(
            ["git", "ls-files"], cwd=ROOT, text=True
        ).splitlines()
        assert len(cls.all_files) > 4000, f"unexpectedly small repo listing: {len(cls.all_files)}"

    def _triggers(self, path: str) -> set[str]:
        out: set[str] = set()
        for wf_key in wpf.WORKFLOW_RULES:
            decisions, _, _ = wpf.evaluate_workflow(wf_key, [path], event="pull_request")
            for k, val in decisions.items():
                if val:
                    out.add(f"{wf_key}:{k}")
        return out

    def test_every_workflow_self_triggers_and_filter_script_triggers_all(self):
        for wf_key, (wf_path, *_rest) in MANAGED_WORKFLOWS.items():
            rel = str(wf_path.relative_to(ROOT))
            decisions, _, _ = wpf.evaluate_workflow(wf_key, [rel], event="pull_request")
            self.assertTrue(all(decisions.values()), f"{rel} failed to self-trigger {wf_key}")

        for wf_key in wpf.WORKFLOW_RULES:
            decisions, _, _ = wpf.evaluate_workflow(
                wf_key, ["ci/workflow_path_filter.py"], event="pull_request"
            )
            self.assertTrue(
                all(decisions.values()),
                f"ci/workflow_path_filter.py failed to trigger {wf_key}",
            )

    def test_critical_code_subtrees_map_to_required_checks(self):
        for path in self.all_files:
            trigs = self._triggers(path)

            # Rust polis-api source MUST trigger mixed-identity (fixes narrow trigger).
            if path.startswith("queue-rs/polis-api/src/"):
                self.assertIn("mixed-identity:run", trigs, f"{path} missed mixed-identity")
            if path.startswith(("queue-rs/polis-auth/", "queue-rs/polis-migrate/", "queue-rs/vendor/postgres/")):
                self.assertIn("mixed-identity:run", trigs, f"{path} missed mixed-identity")

            # Server runtime code MUST trigger server-integration, E2E, lint, recordings, conventions, delphi, coordinator.
            if path.startswith("server/src/") or path in ("server/app.ts", "server/index.ts"):
                for need in (
                    "server-integration:run",
                    "cypress-tests:run",
                    "lint:run",
                    "collective-statement-recordings:run",
                    "vote-conventions:run",
                    "delphi-characterization:run",
                ):
                    self.assertIn(need, trigs, f"{path} missed {need}")
                if path.startswith("server/src/"):
                    self.assertIn("coordinator:run", trigs, f"{path} missed coordinator")
                    self.assertIn("python-ci:delphi", trigs, f"{path} missed python-ci:delphi")

            # Migrations MUST trigger DB, server, API, Delphi, coordinator, and E2E checks.
            if path.startswith("server/postgres/migrations/"):
                for need in (
                    "server-integration:run",
                    "cypress-tests:run",
                    "collective-statement-recordings:run",
                    "vote-conventions:run",
                    "delphi-characterization:run",
                    "python-ci:delphi",
                    "coordinator:run",
                    "mixed-identity:run",
                ):
                    self.assertIn(need, trigs, f"{path} missed {need}")

            # Client and E2E code MUST trigger cypress-tests.
            if path.startswith(
                (
                    "e2e/",
                    "client-admin/",
                    "client-participation/",
                    "client-participation-alpha/",
                    "client-report/",
                    "client-topic-map/",
                    "client-topic-map-embed/",
                    "client-topic-report/",
                    "oidc-simulator/",
                )
            ):
                self.assertIn("cypress-tests:run", trigs, f"{path} missed cypress-tests")
            if path.startswith(("client-admin/", "client-report/", "e2e/")):
                self.assertIn("lint:run", trigs, f"{path} missed lint")

            # Delphi Python files split cleanly between deploy-hooks and full Delphi suite.
            if path in wpf.DEPLOY_HOOK_TEST_FILES:
                self.assertIn("python-ci:deploy_hooks", trigs, f"{path} missed deploy_hooks")
                self.assertNotIn("python-ci:delphi", trigs, f"{path} should not trigger full delphi")
            elif path.startswith("delphi/") and path.endswith(".py"):
                self.assertIn("python-ci:delphi", trigs, f"{path} missed python-ci:delphi")
            if path.startswith("delphi/polismath/"):
                for need in ("coordinator:run", "vote-conventions:run", "cypress-tests:run"):
                    self.assertIn(need, trigs, f"{path} missed {need}")

            # Compose / deploy hooks / rust-api nginx templates MUST trigger deploy_hooks and NOT full delphi.
            if path in (
                "docker-compose.yml",
                "scripts/after_install.sh",
                "scripts/validate_service.sh",
                "scripts/vote-writer-probe.py",
                "file-server/nginx/render-rust-api.sh",
                "deploy/build-images.sh",
                "deploy/build-on-box.sh",
            ) or path.startswith("file-server/nginx/rust-api/"):
                self.assertIn("python-ci:deploy_hooks", trigs, f"{path} missed deploy_hooks")
                self.assertNotIn("python-ci:delphi", trigs, f"{path} should not trigger full delphi")

            # Coordinator and vote-convention sources.
            if path.startswith("coordinator-rs/"):
                self.assertIn("coordinator:run", trigs, f"{path} missed coordinator")
            if path.startswith("ci/vote_convention/"):
                self.assertIn("vote-conventions:run", trigs, f"{path} missed vote-conventions")

    def test_every_tracked_file_is_either_matched_or_in_explicit_external_subsystem(self):
        # Files intentionally outside the 9 workflows managed here (covered either by
        # their own dedicated workflows such as queue-rs-ci/polis-cli-ci/nginx-upstreams/
        # tls-trust, or documentation/editor/infra files).
        external_prefixes = (
            "docs/",
            "cdk/",
            "polis-cli/",
            "delphi/docs/",
            "delphi/tests/",  # non-.py fixtures/scripts under delphi/tests
            "delphi/umap_narrative/",  # non-.py data/README files
            "delphi/scripts/",  # non-.py helper files
            "queue-rs/",  # covered by queue-rs-ci / polis-cli-ci / dynamo-* / embeddings-table
            "file-server/nginx/",  # covered by nginx-upstreams / polis-api / tls-nginx
            "scripts/",  # covered by polis-cli / dynamo-* / embeddings-table / production-import / selfhost
            "deploy/",  # release deploy docs/helpers outside build-images/build-on-box
            "ci/",  # covered by tls-trust / local-entry-points / other ci workflows
            ".github/",  # other workflow files & issue templates
            ".vscode/",
            ".cursor/",
            "bin/",
        )
        external_exact = {
            ".dockerignore",
            ".gitattributes",
            ".gitconfig",
            ".gitignore",
            ".spr.yml",
            "CHANGELOG.md",
            "CLAUDE.md",
            "CODE_OF_CONDUCT.md",
            "CONTRIBUTING.md",
            "LICENSE",
            "README.md",
            "appspec.yml",
            "docker-compose.recovery.yml",
            "docker-compose.self-hosted.yml",
            "example.env",
            "heroku.yml",
            "delphi/.gitignore",
            "delphi/.python-version",
            "delphi/CLAUDE.md",
            "delphi/Dockerfile.importer",
            "delphi/Makefile",
            "delphi/README.md",
            "delphi/delphi",
            "delphi/example.env",
            "delphi/mise.toml",
            "delphi/reset_conversation.sh",
            "file-server/.editorconfig",
            "file-server/.gitignore",
        }

        unaccounted = []
        matched_count = 0
        for path in self.all_files:
            trigs = self._triggers(path)
            if trigs:
                matched_count += 1
                continue
            if path in external_exact or path.startswith(external_prefixes):
                continue
            unaccounted.append(path)

        self.assertGreater(matched_count, 2500)
        self.assertEqual(unaccounted, [], f"unclassified tracked files: {unaccounted}")


class RealCommitReplayTests(unittest.TestCase):
    """Test 3: Replay real recent commits through the exact matcher code."""

    def _eval_all(self, files: list[str]) -> dict[str, bool]:
        out: dict[str, bool] = {}
        for wf_key in wpf.WORKFLOW_RULES:
            decisions, _, _ = wpf.evaluate_workflow(wf_key, files, event="pull_request")
            for k, v in decisions.items():
                out[f"{wf_key}:{k}"] = v
        return out

    def _commit_files(self, sha: str) -> list[str] | None:
        proc = subprocess.run(
            ["git", "diff-tree", "--no-commit-id", "--name-only", "-r", sha],
            cwd=ROOT,
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            return None
        return [l for l in proc.stdout.splitlines() if l.strip()]

    def test_replay_friday_nine_file_compose_nginx_change(self):
        nine_files = [
            "docker-compose.yml",
            "file-server/nginx/production_upstreams.py",
            "file-server/nginx/render-rust-api.sh",
            "file-server/nginx/rust-api/postComments-target.conf.template",
            "file-server/nginx/test-rust-reload.sh",
            "scripts/after_install.sh",
            "scripts/rust-api-switch.sh",
            "scripts/validate_service.sh",
            "scripts/vote-writer-probe.py",
        ]
        res = self._eval_all(nine_files)
        self.assertTrue(res["python-ci:deploy_hooks"])
        for skipped in (
            "python-ci:delphi",
            "cypress-tests:run",
            "coordinator:run",
            "server-integration:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "mixed-identity:run",
        ):
            self.assertFalse(res[skipped], f"9-file compose/nginx change should skip {skipped}")

    def test_replay_merged_writers_own_service_commit(self):
        files = self._commit_files("0eb7cc592")
        if files is None:
            self.skipTest("commit 0eb7cc592 absent in shallow clone")
        res = self._eval_all(files)
        self.assertTrue(res["python-ci:deploy_hooks"])
        self.assertFalse(res["python-ci:delphi"])
        self.assertFalse(res["cypress-tests:run"])
        self.assertFalse(res["coordinator:run"])
        self.assertFalse(res["server-integration:run"])
        self.assertFalse(res["lint:run"])

    def test_replay_rust_vote_writer_commit(self):
        files = self._commit_files("3964b718f")
        if files is None:
            self.skipTest("commit 3964b718f absent in shallow clone")
        res = self._eval_all(files)
        self.assertTrue(res["mixed-identity:run"])
        for skipped in (
            "coordinator:run",
            "cypress-tests:run",
            "server-integration:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "python-ci:delphi",
            "python-ci:deploy_hooks",
        ):
            self.assertFalse(res[skipped], f"3964b718f should skip {skipped}")

    def test_replay_rust_next_comment_commit(self):
        files = self._commit_files("7feb416d7")
        if files is None:
            self.skipTest("commit 7feb416d7 absent in shallow clone")
        res = self._eval_all(files)
        # Proves the narrow mixed-identity trigger bug is fixed for polis-api/src changes.
        self.assertTrue(res["mixed-identity:run"])
        for skipped in (
            "coordinator:run",
            "cypress-tests:run",
            "server-integration:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "python-ci:delphi",
            "python-ci:deploy_hooks",
        ):
            self.assertFalse(res[skipped], f"7feb416d7 should skip {skipped}")

    def test_replay_delphi_math_poller_commit(self):
        files = self._commit_files("176352b45")
        if files is None:
            self.skipTest("commit 176352b45 absent in shallow clone")
        res = self._eval_all(files)
        for must_run in ("python-ci:delphi", "coordinator:run", "vote-conventions:run", "cypress-tests:run"):
            self.assertTrue(res[must_run], f"176352b45 must run {must_run}")
        for skipped in (
            "server-integration:run",
            "collective-statement-recordings:run",
            "lint:run",
            "delphi-characterization:run",
            "mixed-identity:run",
            "python-ci:deploy_hooks",
        ):
            self.assertFalse(res[skipped], f"176352b45 should skip {skipped}")

    def test_replay_cdk_storage_commit(self):
        files = self._commit_files("f2f345954")
        if files is None:
            self.skipTest("commit f2f345954 absent in shallow clone")
        res = self._eval_all(files)
        for key, val in res.items():
            self.assertFalse(val, f"CDK-only commit f2f345954 should skip {key}")


if __name__ == "__main__":
    unittest.main()
