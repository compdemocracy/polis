#!/usr/bin/env python3
"""Path filter, observation reporter, and required-check verdict helper.

Standard library only so every GitHub Actions workflow and local test executes
the exact same matching, observation, broad-plan, and result-checking logic
without external actions or packages.

Default mode is `observe` (skips stay off): every heavy job runs beside the
selector, which records what it would have skipped or run along with the
matched rule and a one-line explanation.

Usage:
  python3 ci/workflow_path_filter.py match --workflow <name> \
      [--mode observe|enforce] [--event <event>] \
      [--base-sha <sha>] [--head-sha <sha>] \
      [--github-output <path>] [--step-summary <path>]

  python3 ci/workflow_path_filter.py check-result \
      [--mode observe|enforce] --name <label> \
      --changes-result <result> --changed <true|false> --result <result> \
      [--proposed-action <action>] [--matched-rule <rule>] [--reason <text>] \
      [--step-summary <path>]
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple


# Pure deploy-hook and Compose tests that need no database, Docker daemon,
# or Delphi image build. They run in the standalone deploy-hooks job of
# python-ci.yml so compose/nginx/script edits can be observed independently
# from the full Delphi math and poller test matrix.
DEPLOY_HOOK_TEST_FILES: Tuple[str, ...] = (
    "delphi/tests/test_after_install_hook.py",
    "delphi/tests/test_before_install_hook.py",
    "delphi/tests/test_validate_service_hook.py",
    "delphi/tests/test_compose_math_env.py",
    "delphi/tests/test_compose_delphi_shadow.py",
    "delphi/tests/test_build_images.py",
    "delphi/tests/test_shadow_graph_compose.py",
)


# Broad-plan trigger 2: any change to the selector, its tests, or any workflow
# definition forces the broad plan (every managed job proposes would_run).
SELECTOR_AND_WORKFLOW_PATTERNS: Tuple[str, ...] = (
    "ci/workflow_path_filter.py",
    "ci/tests/test_workflow_path_filters.py",
    ".github/workflows/**",
)


# Broad-plan trigger 4: shared repository-wide inputs whose transitive reach
# spans multiple workflows, test stacks, or base image contexts.
SHARED_UNCERTAIN_INPUTS: Tuple[str, ...] = (
    "Makefile",
    "ci/local/runtime.sh",
    "ci/host_ports.py",
    "ci/test_host_ports.py",
    "ci/test-migrations.sh",
    "ci/local/test-images.sh",
    ".dockerignore",
    "docker-compose.test.yml",
    "test.env",
    "VERSION",
    "VERSION_STABLE_COMMIT",
)


# Known tracked files that belong to dedicated external workflows or
# non-executable documentation/editor metadata outside the 9 managed workflows.
# Any changed path matching neither WORKFLOW_RULES nor this list is treated as
# unclassified and forces the broad plan (broad-plan trigger 1).
KNOWN_NON_MANAGED_PATTERNS: Tuple[str, ...] = (
    "docs/**",
    "cdk/**",
    "polis-cli/**",
    "delphi/docs/**",
    "delphi/tests/**",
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
    "scripts/**",
    "deploy/**",
    "ci/**",
    ".github/**",
    ".vscode/**",
    ".cursor/**",
    "bin/**",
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
)


# Authoritative per-workflow path rules.
# Structure: workflow_key -> {output_key -> {"include": (...), "exclude": (...)}}
# Every workflow includes every real script, Makefile target, sourced helper,
# and Dockerfile COPY source verified by the automated dependency test.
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
                "ci/local/runtime.sh",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
                "Makefile",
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
                # file-server/Dockerfile copies file-server/. . and nginx.Dockerfile
                # copies file-server/nginx/** unconditionally even with Rust routes off.
                "file-server/**",
                # server/Dockerfile copies server/. . and server/Dockerfile-db uses
                # server/.dockerignore and server/postgres/**.
                "server/**",
                "oidc-simulator/**",
                # delphi/Dockerfile copies polismath/, umap_narrative/, scripts/,
                # *.py, lock/config files, and job_graph test-model files.
                "delphi/Dockerfile",
                "delphi/.dockerignore",
                "delphi/pyproject.toml",
                "delphi/requirements.lock",
                "delphi/uv.lock",
                "delphi/embedding-model.lock.json",
                "delphi/*.py",
                "delphi/polismath/**",
                "delphi/umap_narrative/**",
                "delphi/scripts/**",
                "delphi/tests/job_graph/graph_test_models.py",
                "delphi/tests/job_graph/job-test-models.json",
                # Both server/Dockerfile-db and delphi/Dockerfile execute
                # `COPY --from=queue-rs . .` across the Cargo workspace.
                "queue-rs/**",
                "docker-compose.test.yml",
                "test.env",
                "VERSION",
                "VERSION_STABLE_COMMIT",
                ".dockerignore",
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
                "ci/local/runtime.sh",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
                "Makefile",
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
                # ci/local/server-integration.sh builds file-server (which compiles
                # all five client bundles and copies file-server/. .) and postgres
                # (server/Dockerfile-db, which copies --from=queue-rs . .).
                "client-admin/**",
                "client-participation/**",
                "client-participation-alpha/src/contracts/**",
                "client-report/**",
                "client-topic-map/**",
                "client-topic-map-embed/**",
                "client-topic-report/**",
                "file-server/**",
                "oidc-simulator/**",
                "delphi/create_dynamodb_tables.py",
                "queue-rs/**",
                "docker-compose.test.yml",
                "test.env",
                "VERSION",
                "VERSION_STABLE_COMMIT",
                ".dockerignore",
                "scripts/build_identity.py",
                "scripts/build-identity.cjs",
                "scripts/client-error-prelude.cjs",
                "ci/test-migrations.sh",
                "ci/host_ports.py",
                "ci/local/server-integration.sh",
                "ci/local/runtime.sh",
                "Makefile",
                "ci/local/test-images.sh",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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
                "ci/local/runtime.sh",
                "Makefile",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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
                "ci/local/runtime.sh",
                "Makefile",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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
                "ci/local/runtime.sh",
                "Makefile",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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
                "ci/local/runtime.sh",
                "Makefile",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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
                "scripts/build_identity.py",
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
                "Makefile",
                "ci/local/runtime.sh",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
                ".github/workflows/python-ci.yml",
            ) + DEPLOY_HOOK_TEST_FILES,
            "exclude": (),
        },
        "delphi": {
            "include": (
                "delphi/**/*.py",
                "delphi/polismath/**",
                "delphi/umap_narrative/**",
                "delphi/scripts/**",
                "delphi/tests/job_graph/graph_test_models.py",
                "delphi/tests/job_graph/job-test-models.json",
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
                "server/.dockerignore",
                "server/postgres/**",
                "server/src/**",
                # Both server/Dockerfile-db and delphi/Dockerfile execute
                # `COPY --from=queue-rs . .` across the Cargo workspace.
                "queue-rs/**",
                "ci/test-migrations.sh",
                "ci/host_ports.py",
                "ci/local/delphi-python.sh",
                "ci/local/delphi-python-tests.sh",
                "ci/local/delphi_python_results.py",
                "ci/tests/test_delphi_python_results.py",
                "ci/local/delphi-test-durations.json",
                "ci/local/test-images.sh",
                "ci/local/runtime.sh",
                "ci/p022_recordings_manifest.py",
                "ci/p022_battery_digest.py",
                "ci/private_cert/**",
                "ci/probe_box/**",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
                "Makefile",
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
                "ci/local/runtime.sh",
                "ci/workflow_path_filter.py",
                "ci/tests/test_workflow_path_filters.py",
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


def normalize_path(raw: str) -> str:
    """Normalize a repo-relative path without stripping leading dotfiles."""
    path = raw.strip()
    while path.startswith("./"):
        path = path[2:]
    return path


def match_rule(
    changed_files: Iterable[str],
    include: Sequence[str],
    exclude: Sequence[str] = (),
) -> List[str]:
    """Return sorted changed files that match include and not exclude."""
    hits, _ = match_rule_with_patterns(changed_files, include, exclude)
    return hits


def match_rule_with_patterns(
    changed_files: Iterable[str],
    include: Sequence[str],
    exclude: Sequence[str] = (),
) -> Tuple[List[str], List[str]]:
    """Return (sorted matched files, matching include patterns in rule order)."""
    hits: List[str] = []
    matched_patterns: List[str] = []
    seen_patterns = set()
    for raw in changed_files:
        path = normalize_path(raw)
        if not path:
            continue
        if any(match_pattern(path, pat) for pat in exclude):
            continue
        matched_any = False
        for pat in include:
            if match_pattern(path, pat):
                matched_any = True
                if pat not in seen_patterns:
                    seen_patterns.add(pat)
                    matched_patterns.append(pat)
                break
        if matched_any:
            hits.append(path)
    return sorted(set(hits)), matched_patterns


def _all_managed_include_patterns() -> Tuple[str, ...]:
    pats: List[str] = []
    seen = set()
    for rules in WORKFLOW_RULES.values():
        for spec in rules.values():
            for pat in spec["include"]:
                if pat not in seen:
                    seen.add(pat)
                    pats.append(pat)
    return tuple(pats)


def is_classified_path(path: str) -> bool:
    """Return True if path matches any managed workflow rule or known external pattern."""
    clean = normalize_path(path)
    if not clean:
        return False
    if any(match_pattern(clean, pat) for pat in _all_managed_include_patterns()):
        return True
    if any(match_pattern(clean, pat) for pat in KNOWN_NON_MANAGED_PATTERNS):
        return True
    return False


def detect_broad_plan(
    changed_files: Optional[Sequence[str]],
    event: str = "pull_request",
) -> Optional[Tuple[str, str, List[str], str]]:
    """Check the four broad-plan fail-open conditions.

    Returns (cause, matched_rule, triggering_files, reason) when the broad plan
    must be selected, or None when per-workflow rules may be evaluated.
    """
    if event != "pull_request":
        ev = event or "unset"
        return (
            "non_pr_event",
            f"broad_plan:non_pr_event:{ev}",
            [],
            f"broad plan: full run required for event={ev}",
        )

    if changed_files is None:
        return (
            "incomplete_diff",
            "broad_plan:incomplete_diff",
            [],
            "broad plan: base commit or diff unavailable (fail-open)",
        )

    clean_files = sorted({normalize_path(p) for p in changed_files if normalize_path(p)})
    if not clean_files:
        return (
            "incomplete_diff",
            "broad_plan:incomplete_diff",
            [],
            "broad plan: empty diff on pull_request (fail-open)",
        )

    # Trigger 2: selector, its tests, or any workflow file changed.
    ver_hits, ver_pats = match_rule_with_patterns(clean_files, SELECTOR_AND_WORKFLOW_PATTERNS)
    if ver_hits:
        return (
            "verifier_or_workflow_change",
            f"broad_plan:verifier_or_workflow:{ver_pats[0]}",
            ver_hits,
            f"broad plan: selector, test, or workflow changed ({ver_hits[0]})",
        )

    # Trigger 4: shared input of uncertain coverage changed.
    shared_hits, shared_pats = match_rule_with_patterns(clean_files, SHARED_UNCERTAIN_INPUTS)
    if shared_hits:
        return (
            "shared_uncertain_input",
            f"broad_plan:shared_input:{shared_pats[0]}",
            shared_hits,
            f"broad plan: shared input of uncertain coverage changed ({shared_hits[0]})",
        )

    # Trigger 1: any unclassified path changed.
    unclassified = [p for p in clean_files if not is_classified_path(p)]
    if unclassified:
        return (
            "unclassified_path",
            "broad_plan:unclassified_path",
            unclassified,
            f"broad plan: unclassified path changed ({unclassified[0]})",
        )

    return None


def evaluate_workflow_plan(
    workflow: str,
    changed_files: Optional[Sequence[str]],
    event: str = "pull_request",
) -> Tuple[Dict[str, Dict[str, Any]], str]:
    """Produce a full observation/selection plan for every key of `workflow`."""
    if workflow not in WORKFLOW_RULES:
        raise ValueError(f"unknown workflow key: {workflow!r}")
    rules = WORKFLOW_RULES[workflow]

    broad = detect_broad_plan(changed_files, event=event)
    if broad is not None:
        cause, rule_tag, trig_files, reason = broad
        plan: Dict[str, Dict[str, Any]] = {}
        for key in rules:
            plan[key] = {
                "run": True,
                "proposed_action": "would_run",
                "matched_rule": rule_tag,
                "matched_files": list(trig_files),
                "reason": reason,
                "broad_plan": True,
                "broad_plan_cause": cause,
            }
        return plan, reason

    clean_files = sorted({normalize_path(p) for p in (changed_files or []) if normalize_path(p)})
    plan = {}
    for key, spec in rules.items():
        hits, pats = match_rule_with_patterns(clean_files, spec["include"], spec.get("exclude", ()))
        if hits:
            extra = f" (+{len(hits) - 1} more)" if len(hits) > 1 else ""
            plan[key] = {
                "run": True,
                "proposed_action": "would_run",
                "matched_rule": pats[0],
                "matched_files": hits,
                "reason": f"matched {pats[0]} via {hits[0]}{extra}",
                "broad_plan": False,
                "broad_plan_cause": "",
            }
        else:
            excluded_hits = [
                p for p in clean_files if any(match_pattern(p, ep) for ep in spec.get("exclude", ()))
            ]
            if excluded_hits:
                reason = (
                    f"only standalone deploy-hook test files changed ({excluded_hits[0]}); "
                    "covered by deploy-hooks"
                )
            else:
                reason = f"no watched path changed across {len(clean_files)} classified files"
            plan[key] = {
                "run": False,
                "proposed_action": "would_skip",
                "matched_rule": "none",
                "matched_files": [],
                "reason": reason,
                "broad_plan": False,
                "broad_plan_cause": "",
            }
    return plan, f"pull_request diff ({len(clean_files)} changed files)"


def evaluate_workflow(
    workflow: str,
    changed_files: Optional[Sequence[str]],
    event: str = "pull_request",
) -> Tuple[Dict[str, bool], Dict[str, List[str]], str]:
    """Backward-compatible wrapper returning (decisions, matched_files, summary)."""
    plan, summary = evaluate_workflow_plan(workflow, changed_files, event=event)
    decisions = {k: bool(v["run"]) for k, v in plan.items()}
    matched = {k: list(v["matched_files"]) for k, v in plan.items()}
    return decisions, matched, summary


def resolve_changed_files(
    repo_root: Path,
    base_sha: str = "",
    head_sha: str = "HEAD",
) -> Optional[List[str]]:
    """Compute changed file list via git diff --name-only --no-renames.

    Returns None on any git error so callers select the broad plan.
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
    mode: str = "observe",
) -> Tuple[bool, str]:
    """Evaluate the required-check truth table.

    In `observe` mode (skips off, active default):
    - PASS only when changes_result == 'success' AND changed in {'true', 'false'}
      AND job_result == 'success'.
    - Any skipped, failed, cancelled, or timed_out heavy job FAILS closed.
    - If changed == 'false' (selector proposed would_skip) and job_result != 'success',
      the message flags the selector miss explicitly.

    In `enforce` mode (for later enablement after observation clears):
    - PASS when changes_result == 'success' AND job_result == 'success'
      AND changed in {'true', 'false'}.
    - PASS when changes_result == 'success' AND changed == 'false'
      AND job_result == 'skipped'.
    - Every other state FAILS closed.
    """
    if mode not in ("observe", "enforce"):
        return False, f"FAIL: invalid mode {mode!r}"
    if changes_result != "success":
        return False, f"FAIL: changes job ended {changes_result!r}"
    if changed not in ("true", "false"):
        return False, f"FAIL: invalid changed flag {changed!r} (job_result={job_result!r})"
    if mode == "observe":
        proposed = "would_run" if changed == "true" else "would_skip"
        if job_result == "success":
            return True, f"PASS (observe): full check succeeded (proposed={proposed})"
        if changed == "false" and job_result != "skipped":
            return (
                False,
                f"FAIL (observe mismatch): selector proposed would_skip but full check ended {job_result!r}",
            )
        return (
            False,
            f"FAIL (observe): skips are disabled; full check ended {job_result!r} (proposed={proposed})",
        )
    if job_result == "success":
        return True, f"PASS: job succeeded (changed={changed})"
    if changed == "false" and job_result == "skipped":
        return True, "PASS: rightly skipped (no watched path changed)"
    return False, f"FAIL: changed={changed!r} with job_result={job_result!r}"


def _sanitize_output_value(value: str) -> str:
    return value.replace("\r", " ").replace("\n", " ").strip()


def _append_step_summary(path: str, lines: Sequence[str]) -> None:
    if not path:
        return
    with open(path, "a", encoding="utf-8") as fh:
        for line in lines:
            fh.write(line + "\n")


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
    plan, summary = evaluate_workflow_plan(
        args.workflow, changed_files, event=args.event
    )
    enforced = "true" if args.mode == "enforce" else "false"
    print(f"[path-filter] workflow={args.workflow} mode={args.mode} enforced={enforced}: {summary}")
    summary_lines = [
        f"### Path Filter Observation (`{args.workflow}`, mode=`{args.mode}`, enforced=`{enforced}`)",
        "",
        "| Track | Proposed Action | Matched Rule | Reason |",
        "| --- | --- | --- | --- |",
    ]
    for key, info in plan.items():
        val = "true" if info["run"] else "false"
        action = info["proposed_action"]
        rule = info["matched_rule"]
        reason = info["reason"]
        print(
            f"[path-filter]   {key}={val} proposed_action={action} "
            f"matched_rule={rule} reason={reason}"
        )
        summary_lines.append(f"| `{key}` | `{action}` | `{rule}` | {reason} |")
    summary_lines.append("")
    _append_step_summary(args.step_summary, summary_lines)

    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as fh:
            fh.write(f"mode={args.mode}\n")
            fh.write(f"enforced={enforced}\n")
            for key, info in plan.items():
                fh.write(f"{key}={'true' if info['run'] else 'false'}\n")
                fh.write(f"{key}_action={_sanitize_output_value(info['proposed_action'])}\n")
                fh.write(f"{key}_rule={_sanitize_output_value(info['matched_rule'])}\n")
                fh.write(f"{key}_reason={_sanitize_output_value(info['reason'])}\n")
    return 0


def _cmd_check_result(args: argparse.Namespace) -> int:
    ok, message = evaluate_required_result(
        changed=args.changed,
        job_result=args.result,
        changes_result=args.changes_result,
        mode=args.mode,
    )
    prefix = f"[required-check:{args.name}] " if args.name else "[required-check] "
    detail = ""
    if args.proposed_action or args.matched_rule or args.reason:
        detail = (
            f" | proposed={args.proposed_action or 'unknown'}"
            f" rule={args.matched_rule or 'none'}"
            f" reason={args.reason or 'n/a'}"
        )
    stream = sys.stdout if ok else sys.stderr
    print(f"{prefix}{message}{detail}", file=stream)
    if args.step_summary:
        _append_step_summary(
            args.step_summary,
            [
                f"- **`{args.name or 'check'}`** (mode=`{args.mode}`): "
                f"actual=`{args.result}`, proposed=`{args.proposed_action or ('would_run' if args.changed == 'true' else 'would_skip')}`, "
                f"rule=`{args.matched_rule or 'none'}`, reason={args.reason or 'n/a'} -> "
                f"**{'PASS' if ok else 'FAIL'}**"
            ],
        )
    return 0 if ok else 1


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_match = sub.add_parser("match", help="Compute path-filter outputs for a workflow")
    p_match.add_argument("--workflow", required=True, choices=sorted(WORKFLOW_RULES))
    p_match.add_argument("--mode", default="observe", choices=("observe", "enforce"))
    p_match.add_argument("--event", default=os.environ.get("GITHUB_EVENT_NAME", ""))
    p_match.add_argument("--base-sha", default="")
    p_match.add_argument("--head-sha", default="HEAD")
    p_match.add_argument("--repo-root", default=str(Path(__file__).resolve().parents[1]))
    p_match.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT", ""))
    p_match.add_argument("--step-summary", default=os.environ.get("GITHUB_STEP_SUMMARY", ""))
    p_match.add_argument("--files", nargs="*", default=None)
    p_match.set_defaults(func=_cmd_match)

    p_check = sub.add_parser("check-result", help="Enforce required-check truth table")
    p_check.add_argument("--mode", default="observe", choices=("observe", "enforce"))
    p_check.add_argument("--name", default="")
    p_check.add_argument("--changes-result", default="success")
    p_check.add_argument("--changed", required=True)
    p_check.add_argument("--result", required=True)
    p_check.add_argument("--proposed-action", default="")
    p_check.add_argument("--matched-rule", default="")
    p_check.add_argument("--reason", default="")
    p_check.add_argument("--step-summary", default=os.environ.get("GITHUB_STEP_SUMMARY", ""))
    p_check.set_defaults(func=_cmd_check_result)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
