#!/usr/bin/env python3
"""Path filter and required-check verdict helper for GitHub Actions workflows.

Standard library only so every workflow and local test executes the exact same
matching and result-checking logic without external actions or packages.

Usage:
  python3 ci/workflow_path_filter.py match --workflow <name> \
      [--event <event>] [--base-sha <sha>] [--head-sha <sha>] \
      [--github-output <path>]

  python3 ci/workflow_path_filter.py check-result \
      --name <label> --changes-result <result> \
      --changed <true|false> --result <result>
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Dict, Iterable, List, Mapping, Optional, Sequence, Tuple


# Pure deploy-hook and Compose tests that need no database, Docker daemon,
# or Delphi image build. They run in the standalone deploy-hooks job of
# python-ci.yml so compose/nginx/script edits never trigger the full Delphi
# math and poller test matrix.
DEPLOY_HOOK_TEST_FILES: Tuple[str, ...] = (
    "delphi/tests/test_after_install_hook.py",
    "delphi/tests/test_before_install_hook.py",
    "delphi/tests/test_validate_service_hook.py",
    "delphi/tests/test_compose_math_env.py",
    "delphi/tests/test_compose_delphi_shadow.py",
    "delphi/tests/test_build_images.py",
    "delphi/tests/test_shadow_graph_compose.py",
)


# Authoritative per-workflow path rules.
# Structure: workflow_key -> {output_key -> {"include": (...), "exclude": (...)}}
# Every workflow automatically includes ci/workflow_path_filter.py and its own
# workflow definition file so edits to the filter or workflow always run it.
WORKFLOW_RULES: Dict[str, Dict[str, Dict[str, Tuple[str, ...]]]] = {
    "coordinator": {
        "run": {
            "include": (
                "coordinator-rs/**",
                "delphi/polismath/**",
                "delphi/tests/coordinator/**",
                "math/**",
                "server/src/**",
                "server/postgres/migrations/**",
                "server/package.json",
                "server/package-lock.json",
                "server/tsconfig.json",
                "server/__tests__/integration/math-bundle-coherence.test.ts",
                "server/__tests__/unit/mathBundle.test.ts",
                "server/__tests__/unit/mathBundleRequests.test.ts",
                "ci/host_ports.py",
                "ci/test_host_ports.py",
                "ci/local/coordinator.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/coordinator-ci.yml",
            ),
            "exclude": (),
        },
    },
    "cypress-tests": {
        "run": {
            "include": (
                "e2e/**",
                "client-admin/**",
                "client-participation/**",
                "client-participation-alpha/**",
                "client-report/**",
                "client-topic-map/**",
                "client-topic-map-embed/**",
                "client-topic-report/**",
                "file-server/Dockerfile",
                "file-server/Dockerfile.dockerignore",
                "file-server/.dockerignore",
                "file-server/app.js",
                "file-server/package.json",
                "file-server/package-lock.json",
                "file-server/nginx.Dockerfile",
                "file-server/nginx/nginx-ssl.site.default.conf",
                "file-server/nginx/docker-entrypoint.sh",
                "file-server/nginx/edge-errors.js",
                "file-server/nginx/static-proxy.conf.template",
                "file-server/nginx/node-proxy.conf.template",
                "file-server/nginx/rust-routes.sh",
                "file-server/nginx/certs/**",
                "server/app.ts",
                "server/index.ts",
                "server/src/**",
                "server/types/**",
                "server/postgres/**",
                "server/Dockerfile",
                "server/Dockerfile-db",
                "server/Dockerfile.dockerignore",
                "server/.dockerignore",
                "server/package.json",
                "server/package-lock.json",
                "server/tsconfig.json",
                "server/unsupportedBrowser.html",
                "oidc-simulator/**",
                "delphi/Dockerfile",
                "delphi/.dockerignore",
                "delphi/pyproject.toml",
                "delphi/requirements.lock",
                "delphi/uv.lock",
                "delphi/embedding-model.lock.json",
                "delphi/create_dynamodb_tables.py",
                "delphi/polismath/**",
                "delphi/scripts/math_poller.py",
                "delphi/start_poller.py",
                "queue-rs/polis-migrate/**",
                "docker-compose.test.yml",
                "test.env",
                "VERSION",
                "VERSION_STABLE_COMMIT",
                "scripts/build_identity.py",
                "scripts/build-identity.cjs",
                "scripts/client-error-prelude.cjs",
                "ci/test-migrations.sh",
                "ci/host_ports.py",
                "ci/local/e2e.sh",
                "ci/local/e2e_run.cjs",
                "ci/local/e2e_shards.py",
                "ci/local/e2e-spec-durations.json",
                "ci/local/test-images.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/cypress-tests.yml",
                ".github/workflows/test-images.yml",
            ),
            "exclude": (),
        },
    },
    "server-integration": {
        "run": {
            "include": (
                "server/**",
                "client-participation-alpha/src/contracts/**",
                "client-report/src/contracts/**",
                "file-server/Dockerfile",
                "file-server/Dockerfile.dockerignore",
                "file-server/.dockerignore",
                "file-server/app.js",
                "file-server/package.json",
                "file-server/package-lock.json",
                "oidc-simulator/**",
                "delphi/create_dynamodb_tables.py",
                "queue-rs/polis-migrate/**",
                "docker-compose.test.yml",
                "test.env",
                "VERSION",
                "VERSION_STABLE_COMMIT",
                "scripts/build_identity.py",
                "scripts/build-identity.cjs",
                "ci/test-migrations.sh",
                "ci/host_ports.py",
                "ci/local/server-integration.sh",
                "ci/local/test-images.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/jest-server-test.yml",
            ),
            "exclude": (),
        },
    },
    "collective-statement-recordings": {
        "run": {
            "include": (
                "server/app.ts",
                "server/index.ts",
                "server/src/**",
                "server/types/**",
                "server/postgres/**",
                "server/package.json",
                "server/package-lock.json",
                "server/tsconfig.json",
                "server/characterization/collective-statement/**",
                "server/characterization/seed-vote.cjs",
                "server/characterization/dynamo-schema.json",
                "server/characterization/delphi/tables.cjs",
                "delphi/umap_narrative/reset_conversation.py",
                "ci/host_ports.py",
                "ci/local/collective-statement-recordings.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/collective-statement-recordings.yml",
            ),
            "exclude": (),
        },
    },
    "vote-conventions": {
        "run": {
            "include": (
                "ci/vote_convention/**",
                "ci/host_ports.py",
                "ci/local/vote-conventions.sh",
                "ci/workflow_path_filter.py",
                "server/app.ts",
                "server/index.ts",
                "server/src/**",
                "server/postgres/migrations/**",
                "server/package.json",
                "server/package-lock.json",
                "server/tsconfig.json",
                "server/characterization/seed-vote.cjs",
                "server/characterization/stored-votes.test.cjs",
                "delphi/polismath/**",
                "delphi/tests/vote_fixtures.py",
                "coordinator-rs/ci/replay_pins_convention.py",
                "coordinator-rs/ci/fold_declared.py",
                "coordinator-rs/src/vote_convention.rs",
                "coordinator-rs/evidence/python-requirements.txt",
                ".github/workflows/vote-convention-*.yml",
            ),
            "exclude": (),
        },
    },
    "lint": {
        "run": {
            "include": (
                "client-admin/**",
                "server/**",
                "client-report/**",
                "e2e/**",
                "ci/local/lint.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/lint.yml",
            ),
            "exclude": (),
        },
    },
    "delphi-characterization": {
        "run": {
            "include": (
                "delphi/polismath/delphi_storage/**",
                "delphi/tests/test_delphi_storage_codec.py",
                "delphi/tests/test_delphi_postgres_results.py",
                "delphi/tests/test_delphi_result_resource.py",
                "delphi/tests/test_delphi_legacy_import.py",
                "server/characterization/delphi/**",
                "server/characterization/dynamo-schema.json",
                "server/characterization/seed-vote.cjs",
                "server/app.ts",
                "server/index.ts",
                "server/src/**",
                "server/postgres/migrations/**",
                "server/package.json",
                "server/package-lock.json",
                "server/tsconfig.json",
                "ci/host_ports.py",
                "ci/local/delphi-characterization.sh",
                "ci/workflow_path_filter.py",
                ".github/workflows/delphi-characterization.yml",
            ),
            "exclude": (),
        },
    },
    "python-ci": {
        "deploy_hooks": {
            "include": (
                "docker-compose.yml",
                "docker-compose.derived.yml",
                "docker-compose.dev.yml",
                "docker-compose.test.yml",
                "scripts/*install.sh",
                "scripts/application_stop.sh",
                "scripts/validate_service.sh",
                "scripts/test-deploy-hooks.sh",
                "scripts/test-deploy-hooks-host.sh",
                "scripts/vote-writer-probe.py",
                "scripts/topic-report-environment.py",
                "scripts/check-shadow-graph.py",
                "scripts/rust-api-switch.sh",
                "scripts/tests/test_topic_report_compose.py",
                "scripts/tests/test_vote_writer_compose.py",
                "file-server/nginx/render-rust-api.sh",
                "file-server/nginx/rust-api/**",
                "deploy/build-images.sh",
                "deploy/build-on-box.sh",
                "delphi/Dockerfile",
                "delphi/.dockerignore",
                "delphi/embedding-model.lock.json",
                "delphi/polismath/components/config.py",
                "queue-rs/polis-api/src/pca.rs",
                "VERSION",
                "ci/workflow_path_filter.py",
                ".github/workflows/python-ci.yml",
            ) + DEPLOY_HOOK_TEST_FILES,
            "exclude": (),
        },
        "delphi": {
            "include": (
                "delphi/**/*.py",
                "delphi/requirements*.txt",
                "delphi/requirements.lock",
                "delphi/pyproject.toml",
                "delphi/uv.lock",
                "delphi/Dockerfile",
                "delphi/.dockerignore",
                "delphi/embedding-model.lock.json",
                "delphi/real_data/**",
                "scripts/run-import-dry-run.py",
                "docker-compose.test.yml",
                "test.env",
                "server/Dockerfile-db",
                "server/postgres/**",
                "server/src/**",
                "queue-rs/polis-migrate/**",
                "queue-rs/src/**",
                "queue-rs/Cargo.toml",
                "queue-rs/Cargo.lock",
                "queue-rs/polis-routing-equation/tests/fixtures/**",
                "queue-rs/polis-topic-map/tests/fixtures/**",
                "queue-rs/polis-topic-names/tests/fixtures/**",
                "ci/test-migrations.sh",
                "ci/local/delphi-python.sh",
                "ci/local/delphi-python-tests.sh",
                "ci/local/delphi_python_results.py",
                "ci/tests/test_delphi_python_results.py",
                "ci/local/delphi-test-durations.json",
                "ci/local/test-images.sh",
                "ci/p022_recordings_manifest.py",
                "ci/p022_battery_digest.py",
                "ci/private_cert/**",
                "ci/probe_box/**",
                "ci/workflow_path_filter.py",
                ".github/workflows/python-ci.yml",
                ".github/workflows/test-images.yml",
            ),
            "exclude": DEPLOY_HOOK_TEST_FILES,
        },
    },
    "mixed-identity": {
        "run": {
            "include": (
                "ci/host_ports.py",
                "ci/test_host_ports.py",
                "ci/local/mixed-identity.sh",
                "ci/workflow_path_filter.py",
                "Makefile",
                "server/app.ts",
                "server/index.ts",
                "server/package.json",
                "server/package-lock.json",
                "server/src/auth/**",
                "server/src/invites/**",
                "server/src/participant.ts",
                "server/postgres/migrations/**",
                "queue-rs/polis-auth/**",
                "queue-rs/polis-api/src/**",
                "queue-rs/polis-api/Cargo.toml",
                "queue-rs/polis-api/conformance/mixed-identity*",
                "queue-rs/polis-migrate/**",
                "queue-rs/Cargo.toml",
                "queue-rs/Cargo.lock",
                "queue-rs/rust-toolchain.toml",
                "queue-rs/vendor/postgres/**",
                ".github/workflows/mixed-identity.yml",
            ),
            "exclude": (),
        },
    },
}


def compile_glob(pattern: str) -> re.Pattern[str]:
    """Translate a GitHub-style path glob (supporting **, *, ?) to a regex."""
    i = 0
    out = ["^"]
    n = len(pattern)
    while i < n:
        if pattern[i:i + 3] == "**/":
            out.append("(?:.*/)?")
            i += 3
        elif pattern[i:i + 2] == "**":
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    out.append("$")
    return re.compile("".join(out))


_COMPILED_CACHE: Dict[str, re.Pattern[str]] = {}


def match_pattern(path: str, pattern: str) -> bool:
    """Return True if repo-relative path matches pattern."""
    regex = _COMPILED_CACHE.get(pattern)
    if regex is None:
        regex = compile_glob(pattern)
        _COMPILED_CACHE[pattern] = regex
    return bool(regex.match(path))


def match_rule(
    changed_files: Iterable[str],
    include: Sequence[str],
    exclude: Sequence[str] = (),
) -> List[str]:
    """Return sorted changed files that match include and not exclude."""
    hits: List[str] = []
    for raw in changed_files:
        path = raw.strip()
        while path.startswith("./"):
            path = path[2:]
        if not path:
            continue
        if any(match_pattern(path, pat) for pat in exclude):
            continue
        if any(match_pattern(path, pat) for pat in include):
            hits.append(path)
    return sorted(set(hits))


def evaluate_workflow(
    workflow: str,
    changed_files: Optional[Sequence[str]],
    event: str = "pull_request",
) -> Tuple[Dict[str, bool], Dict[str, List[str]], str]:
    """Decide which output keys of `workflow` should run.

    Fail-open contract:
    - Any event other than `pull_request` (push, merge_group, schedule,
      workflow_dispatch, or unknown) runs every key.
    - If `changed_files` is None (diff could not be resolved), every key runs.
    """
    if workflow not in WORKFLOW_RULES:
        raise ValueError(f"unknown workflow key: {workflow!r}")
    rules = WORKFLOW_RULES[workflow]
    if event != "pull_request":
        return (
            {k: True for k in rules},
            {k: [] for k in rules},
            f"full run for event={event!r}",
        )
    if changed_files is None:
        return (
            {k: True for k in rules},
            {k: [] for k in rules},
            "full run: base commit unavailable (fail-open)",
        )
    decisions: Dict[str, bool] = {}
    matched: Dict[str, List[str]] = {}
    for key, spec in rules.items():
        hits = match_rule(changed_files, spec["include"], spec.get("exclude", ()))
        decisions[key] = bool(hits)
        matched[key] = hits
    return decisions, matched, f"pull_request diff ({len(changed_files)} changed files)"


def resolve_changed_files(
    repo_root: Path,
    base_sha: str = "",
    head_sha: str = "HEAD",
) -> Optional[List[str]]:
    """Compute changed file list via git diff --name-only --no-renames.

    Returns None on any git error so callers fail open and run all checks.
    """
    def git_ok(*args: str) -> Optional[str]:
        proc = subprocess.run(
            ["git", *args],
            cwd=repo_root,
            text=True,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            return None
        return proc.stdout

    # On GitHub Actions pull_request merge commits, HEAD has two parents:
    # HEAD^1 is the target branch tip and HEAD^2 is the PR head. Diffing
    # HEAD^1..HEAD gives the exact file set changed by the PR with fetch-depth: 2.
    if head_sha == "HEAD" and git_ok("rev-parse", "--verify", "--quiet", "HEAD^2") is not None:
        out = git_ok("diff", "--name-only", "--no-renames", "HEAD^1", "HEAD")
        if out is not None:
            return [line for line in out.splitlines() if line.strip()]

    clean_base = base_sha.strip()
    if clean_base and set(clean_base) != {"0"}:
        if git_ok("rev-parse", "--verify", "--quiet", f"{clean_base}^{{commit}}") is not None:
            out = git_ok("diff", "--name-only", "--no-renames", f"{clean_base}...{head_sha}")
            if out is not None:
                return [line for line in out.splitlines() if line.strip()]

    if head_sha == "HEAD" and git_ok("rev-parse", "--verify", "--quiet", "HEAD^1") is not None:
        out = git_ok("diff", "--name-only", "--no-renames", "HEAD^1", "HEAD")
        if out is not None:
            return [line for line in out.splitlines() if line.strip()]

    return None


def evaluate_required_result(
    changed: str,
    job_result: str,
    changes_result: str = "success",
) -> Tuple[bool, str]:
    """Evaluate the required-check truth table.

    Passing states:
    - changes_result == 'success' AND job_result == 'success'
    - changes_result == 'success' AND changed == 'false' AND job_result == 'skipped'

    Every other state fails closed:
    - changes job failed, cancelled, or skipped
    - changed == 'true' and job_result == 'skipped'
    - job_result in {'failure', 'cancelled', 'timed_out', '', ...}
    - changed not in {'true', 'false'}
    """
    if changes_result != "success":
        return False, f"FAIL: changes job ended {changes_result!r}"
    if changed not in ("true", "false"):
        return False, f"FAIL: invalid changed flag {changed!r} (job_result={job_result!r})"
    if job_result == "success":
        return True, f"PASS: job succeeded (changed={changed})"
    if changed == "false" and job_result == "skipped":
        return True, "PASS: rightly skipped (no watched path changed)"
    return False, f"FAIL: changed={changed!r} with job_result={job_result!r}"


def _cmd_match(args: argparse.Namespace) -> int:
    root = Path(args.repo_root).resolve()
    changed_files: Optional[List[str]]
    if args.event != "pull_request":
        changed_files = None
    elif args.files is not None:
        changed_files = list(args.files)
    else:
        changed_files = resolve_changed_files(
            root, base_sha=args.base_sha or "", head_sha=args.head_sha or "HEAD"
        )
    decisions, matched, reason = evaluate_workflow(
        args.workflow, changed_files, event=args.event
    )
    print(f"[path-filter] workflow={args.workflow}: {reason}")
    for key, should_run in decisions.items():
        val = "true" if should_run else "false"
        sample = matched[key][:10]
        extra = f" (+{len(matched[key]) - 10} more)" if len(matched[key]) > 10 else ""
        if sample:
            print(f"[path-filter]   {key}={val} matched: {', '.join(sample)}{extra}")
        else:
            print(f"[path-filter]   {key}={val}")
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as fh:
            for key, should_run in decisions.items():
                fh.write(f"{key}={'true' if should_run else 'false'}\n")
    return 0


def _cmd_check_result(args: argparse.Namespace) -> int:
    ok, message = evaluate_required_result(
        changed=args.changed,
        job_result=args.result,
        changes_result=args.changes_result,
    )
    prefix = f"[required-check:{args.name}] " if args.name else "[required-check] "
    stream = sys.stdout if ok else sys.stderr
    print(f"{prefix}{message}", file=stream)
    return 0 if ok else 1


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_match = sub.add_parser("match", help="Compute path-filter outputs for a workflow")
    p_match.add_argument("--workflow", required=True, choices=sorted(WORKFLOW_RULES))
    p_match.add_argument("--event", default=os.environ.get("GITHUB_EVENT_NAME", ""))
    p_match.add_argument("--base-sha", default="")
    p_match.add_argument("--head-sha", default="HEAD")
    p_match.add_argument("--repo-root", default=str(Path(__file__).resolve().parents[1]))
    p_match.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT", ""))
    p_match.add_argument("--files", nargs="*", default=None)
    p_match.set_defaults(func=_cmd_match)

    p_check = sub.add_parser("check-result", help="Enforce required-check truth table")
    p_check.add_argument("--name", default="")
    p_check.add_argument("--changes-result", default="success")
    p_check.add_argument("--changed", required=True)
    p_check.add_argument("--result", required=True)
    p_check.set_defaults(func=_cmd_check_result)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
