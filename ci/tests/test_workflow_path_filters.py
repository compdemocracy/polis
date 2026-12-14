#!/usr/bin/env python3
"""Deterministic tests for workflow path observation, dependency matching, and required reporting.

Standard library only:
    python3 -m unittest ci/tests/test_workflow_path_filters.py

Covers:
  1. Workflow YAML contract: zero workflow-level `paths:`, skips disabled
     (`--mode observe`), exact required check names preserved, always-running
     aggregators (`if: always()`), and exhaustive truth tables for both
     `observe` and `enforce` modes.
  2. Broad-plan fail-open guarantees for all four required triggers
     (unclassified paths, selector/test/workflow changes, incomplete diffs,
     and shared inputs of uncertain coverage) plus observation output format.
  3. Automated dependency comparison: parses every managed workflow, Makefile
     recipe, sourced shell script, compose file, and Dockerfile COPY/ADD source
     (with active .dockerignore) and asserts every real input is listed in
     WORKFLOW_RULES — plus negative self-tests proving omissions fail.
  4. Exhaustive repository path coverage across 100% of tracked files from
     `git ls-files`.
  5. Replay of real recent commits through the exact matcher code.
"""

from __future__ import annotations

import copy
import itertools
import os
from pathlib import Path
import re
import shlex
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


# ---------------------------------------------------------------------------
# Automated dependency extractor (reads real repo files: workflows, Makefile,
# sourced shell scripts, docker-compose files, Dockerfiles, and .dockerignore)
# ---------------------------------------------------------------------------

def _clean_compose_val(value: str) -> str:
    cleaned = re.sub(r"\s+#.*$", "", value).strip().strip("'\"")
    if cleaned in (".", "./"):
        return "."
    return os.path.normpath(cleaned).lstrip("./")


def parse_makefile_recipes(root: Path) -> dict[str, list[str]]:
    recipes: dict[str, list[str]] = {}
    cur: str | None = None
    for line in (root / "Makefile").read_text(encoding="utf-8").splitlines():
        m = re.match(r"^([A-Za-z0-9_.-]+):(?:\s|$)", line)
        if m and not line.startswith("."):
            cur = m.group(1)
            recipes.setdefault(cur, [])
        elif cur and line.startswith("\t"):
            recipes[cur].append(line.lstrip("\t"))
        elif line.strip() and not line.startswith("#") and not line.startswith("\t"):
            cur = None
    return recipes


def parse_compose_builds(root: Path, compose_rel: str) -> dict[str, dict]:
    fp = root / compose_rel
    if not fp.is_file():
        return {}
    raw: dict[str, dict] = {}
    in_services = False
    cur_svc: str | None = None
    in_build = False
    in_add_ctx = False
    for line in fp.read_text(encoding="utf-8").splitlines():
        if re.match(r"^services:\s*$", line):
            in_services = True
            continue
        if in_services and line and not line[0].isspace() and not line.startswith("#"):
            in_services = False
            continue
        if not in_services:
            continue
        m_svc = re.match(r"^  ([A-Za-z0-9_.-]+):\s*$", line)
        if m_svc:
            cur_svc = m_svc.group(1)
            in_build = False
            in_add_ctx = False
            continue
        if not cur_svc:
            continue
        if re.match(r"^    build:\s*$", line):
            in_build = True
            in_add_ctx = False
            raw[cur_svc] = {"context": ".", "dockerfile": "Dockerfile", "additional_contexts": {}}
            continue
        m_bstr = re.match(r"^    build:\s+(\S+)", line)
        if m_bstr:
            raw[cur_svc] = {
                "context": m_bstr.group(1),
                "dockerfile": "Dockerfile",
                "additional_contexts": {},
            }
            in_build = False
            continue
        if in_build:
            if re.match(r"^    [A-Za-z0-9_.-]+:", line):
                in_build = False
                in_add_ctx = False
                continue
            m_ctx = re.match(r"^      context:\s*(.+)$", line)
            if m_ctx:
                raw[cur_svc]["context"] = m_ctx.group(1)
            m_df = re.match(r"^      dockerfile:\s*(.+)$", line)
            if m_df:
                raw[cur_svc]["dockerfile"] = m_df.group(1)
            if re.match(r"^      additional_contexts:\s*$", line):
                in_add_ctx = True
                continue
            if in_add_ctx:
                m_ac = re.match(r"^        ([A-Za-z0-9_.-]+):\s*(.+)$", line)
                m_ac2 = re.match(r"^        -\s*([A-Za-z0-9_.-]+)=(.+)$", line)
                if m_ac:
                    raw[cur_svc]["additional_contexts"][m_ac.group(1)] = m_ac.group(2)
                elif m_ac2:
                    raw[cur_svc]["additional_contexts"][m_ac2.group(1)] = m_ac2.group(2)
                elif line.strip() and not line.startswith("        "):
                    in_add_ctx = False

    out: dict[str, dict] = {}
    for svc, info in raw.items():
        ctx = _clean_compose_val(info["context"])
        df = _clean_compose_val(info["dockerfile"])
        df_full = df if (root / df).is_file() else os.path.normpath(os.path.join(ctx, df)).lstrip("./")
        acs = {k: _clean_compose_val(v) for k, v in info["additional_contexts"].items()}
        out[svc] = {"context": ctx, "dockerfile": df_full, "additional_contexts": acs}
    return out


def parse_dockerignore_rules(root: Path, ign_rel: str) -> list[tuple[bool, str]]:
    fp = root / ign_rel
    if not fp.is_file():
        return []
    rules: list[tuple[bool, str]] = []
    for line in fp.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            continue
        neg = s.startswith("!")
        if neg:
            s = s[1:].strip()
        while s.startswith("./"):
            s = s[2:]
        rules.append((neg, s))
    return rules


def _is_dockerignored(rel_in_ctx: str, rules: list[tuple[bool, str]]) -> bool:
    ignored = False
    for neg, pat in rules:
        p_clean = pat.rstrip("/")
        if (
            rel_in_ctx == p_clean
            or rel_in_ctx.startswith(p_clean + "/")
            or wpf.match_pattern(rel_in_ctx, pat)
            or wpf.match_pattern(rel_in_ctx, "**/" + pat)
        ):
            ignored = not neg
    return ignored


def parse_dockerfile_copy_entries(
    root: Path,
    dockerfile_rel: str,
    context_rel: str,
    extra_contexts: dict[str, str],
) -> list[tuple[str, str, bool]]:
    """Return list of (repo_rel_src, detail, from_extra_context)."""
    df_path = root / dockerfile_rel
    if not df_path.is_file():
        return []
    entries: list[tuple[str, str, bool]] = [(dockerfile_rel, f"Dockerfile {dockerfile_rel}", False)]
    df_ign = f"{dockerfile_rel}.dockerignore"
    ctx_ign = ".dockerignore" if context_rel == "." else f"{context_rel}/.dockerignore"
    for ign in (df_ign, ctx_ign):
        if (root / ign).is_file():
            entries.append((ign, f"dockerignore for {dockerfile_rel}", False))

    joined: list[str] = []
    buf = ""
    for line in df_path.read_text(encoding="utf-8").splitlines():
        s = line.strip()
        if not s or s.startswith("#"):
            if not buf:
                continue
        if s.endswith("\\"):
            buf += s[:-1] + " "
        else:
            buf += s
            joined.append(buf)
            buf = ""
    if buf:
        joined.append(buf)

    stages: set[str] = set()
    for stmt in joined:
        m_from = re.match(r"(?i)^FROM\s+.*?\s+AS\s+([A-Za-z0-9_.-]+)\b", stmt)
        if m_from:
            stages.add(m_from.group(1))

    for stmt in joined:
        m_ca = re.match(r"(?i)^(COPY|ADD)\s+(.+)$", stmt)
        if not m_ca:
            continue
        rest = m_ca.group(2).strip()
        try:
            parts = shlex.split(rest)
        except ValueError:
            parts = rest.split()
        from_src: str | None = None
        tokens: list[str] = []
        for tok in parts:
            if tok.startswith("--from="):
                from_src = tok.split("=", 1)[1]
            elif tok.startswith("--"):
                continue
            else:
                tokens.append(tok)
        if len(tokens) < 2:
            continue
        srcs = tokens[:-1]
        is_extra = False
        if from_src is not None:
            if from_src in stages:
                continue
            if from_src in extra_contexts:
                base_ctx = extra_contexts[from_src]
                is_extra = True
            else:
                continue
        else:
            base_ctx = context_rel

        for src in srcs:
            if src.startswith(("http://", "https://")) or "$" in src:
                continue
            if src in (".", "./"):
                resolved = base_ctx
            else:
                resolved = os.path.normpath(os.path.join(base_ctx, src.lstrip("/")))
            resolved = "." if resolved == "." else wpf.normalize_path(resolved)
            entries.append((resolved, f"{dockerfile_rel}: {stmt[:80]}", is_extra))
    return entries


def discover_workflow_real_inputs(
    root: Path,
    wf_key: str,
    wf_path: Path,
    tracked_files: list[str],
    mk_recipes: dict[str, list[str]],
    dc_test_builds: dict[str, dict],
) -> dict[str, dict[str, str]]:
    """Return {track_key -> {repo_rel_path -> dependency_chain}} for a managed workflow."""
    tracked_set = set(tracked_files)
    wf_rel = str(wf_path.relative_to(root))
    parsed = parse_workflow_structure(wf_path.read_text(encoding="utf-8"))
    jobs = parsed["jobs"]

    ti_text = (root / "ci/local/test-images.sh").read_text(encoding="utf-8")
    m_all = re.search(r"ALL_IMAGES=\(([^)]+)\)", ti_text)
    all_test_images = m_all.group(1).split() if m_all else []

    # Map workflow tracks -> which jobs belong to that track
    if wf_key == "python-ci":
        track_jobs = {
            "deploy_hooks": ["deploy-hooks"],
            "delphi": ["images", "shard", "test"],
        }
    else:
        _, req_job_id, _, heavy_jobs, uses_agg = MANAGED_WORKFLOWS[wf_key]
        track_jobs = {"run": list(heavy_jobs) + ([req_job_id] if not uses_agg else [])}

    results: dict[str, dict[str, str]] = {}
    for track, jnames in track_jobs.items():
        jtxt = "\n".join(str(jobs[jn]["raw"]) for jn in jnames if jn in jobs)
        deps: dict[str, str] = {}
        docker_builds: list[tuple[str, str, dict[str, str], str]] = []
        visited: set[str] = set()
        queue: list[tuple[str, str]] = []

        def add_dep(path: str, chain: str) -> None:
            p = wpf.normalize_path(os.path.normpath(path))
            if p in tracked_set and p not in deps:
                deps[p] = chain

        add_dep(wf_rel, "workflow file")

        # 1. make check-* recipes
        for m in re.finditer(r"\bmake\s+(check-[A-Za-z0-9_.-]+)", jtxt):
            tgt = m.group(1)
            add_dep("Makefile", f"{wf_rel} -> make {tgt}")
            for rline in mk_recipes.get(tgt, []):
                for sm in re.finditer(
                    r"(?:bash|sh|python3?|node)\s+([A-Za-z0-9_./-]+\.(?:sh|py|cjs|mjs|js))",
                    rline,
                ):
                    sp = wpf.normalize_path(sm.group(1))
                    add_dep(sp, f"{wf_rel} -> make {tgt} -> {sp}")
                    if sp.endswith(".sh"):
                        queue.append((sp, f"{wf_rel} -> make {tgt} -> {sp}"))

        # 2. Direct script calls in the track's job(s)
        for sm in re.finditer(
            r"(?:bash|sh|python3?|node)\s+([A-Za-z0-9_./-]+\.(?:sh|py|cjs|mjs|js))",
            jtxt,
        ):
            sp = wpf.normalize_path(sm.group(1))
            if sp in tracked_set and sp != "ci/workflow_path_filter.py":
                add_dep(sp, f"{wf_rel} -> {sp}")
                if sp.endswith(".sh"):
                    queue.append((sp, f"{wf_rel} -> {sp}"))

        # 3. Direct compose files & requirements
        for cm in re.finditer(r"docker\s+compose\s+[^\n]*?-f\s+([A-Za-z0-9_./-]+\.ya?ml)", jtxt):
            add_dep(cm.group(1), f"{wf_rel} -> compose -f {cm.group(1)}")
        for rm in re.finditer(r"-r\s+([A-Za-z0-9_./-]+\.txt)", jtxt):
            add_dep(rm.group(1), f"{wf_rel} -> pip -r {rm.group(1)}")

        # 4. Reusable test-images.yml call
        if "./.github/workflows/test-images.yml" in jtxt:
            add_dep(".github/workflows/test-images.yml", f"{wf_rel} -> uses test-images.yml")
            add_dep("ci/local/test-images.sh", f"{wf_rel} -> test-images.yml -> ci/local/test-images.sh")
            add_dep("docker-compose.test.yml", f"{wf_rel} -> test-images.yml -> docker-compose.test.yml")
            add_dep("test.env", f"{wf_rel} -> test-images.yml -> test.env")
            m_ti = re.search(
                r"uses:\s*\./\.github/workflows/test-images\.yml.*?(?:\n    with:\n((?:      [^\n]*\n)+))?",
                jtxt,
                re.S,
            )
            imgs = all_test_images
            if m_ti and m_ti.group(1):
                m_im = re.search(r"^\s+images:\s*([A-Za-z0-9_,-]+)", m_ti.group(1), re.M)
                if m_im:
                    imgs = [x.strip() for x in m_im.group(1).split(",") if x.strip()]
            for img in imgs:
                if img in dc_test_builds:
                    b = dc_test_builds[img]
                    docker_builds.append(
                        (b["dockerfile"], b["context"], b["additional_contexts"], f"{wf_rel} -> test-images({img})")
                    )

        # 5. Recursive shell script trace (source / . / sub-scripts / test-images.sh / compose)
        while queue:
            sp, ch = queue.pop(0)
            if sp in visited or sp not in tracked_set:
                continue
            # For python-ci:delphi, scripts/test-deploy-hooks.sh inputs are owned by deploy_hooks.
            if wf_key == "python-ci" and track == "delphi" and sp == "scripts/test-deploy-hooks.sh":
                continue
            visited.add(sp)
            stext = (root / sp).read_text(encoding="utf-8", errors="replace")
            sdir = str(Path(sp).parent)
            code = "\n".join(l for l in stext.splitlines() if not l.lstrip().startswith("#"))

            for sline in code.splitlines():
                m_src = re.match(r"""^\s*(?:source|\.)\s+(.+?)\s*$""", sline)
                if not m_src:
                    continue
                raw = m_src.group(1).split(";", 1)[0].split("&&", 1)[0].strip()
                if (raw.startswith('"') and raw.endswith('"')) or (raw.startswith("'") and raw.endswith("'")):
                    raw = raw[1:-1]
                cand = re.sub(r'^\$\(dirname\s+[^)]+\)/', "", raw)
                cand = re.sub(r'^\$\{?(?:ROOT|REPO_ROOT|CHECK_ROOT|SCRIPT_DIR|HERE)\}?/', "", cand)
                for try_p in (cand, os.path.normpath(os.path.join(sdir, cand))):
                    try_p = wpf.normalize_path(try_p)
                    if try_p in tracked_set:
                        add_dep(try_p, f"{ch} -> source {try_p}")
                        queue.append((try_p, f"{ch} -> source {try_p}"))
                        break

            for m in re.finditer(
                r"""(?:(?:bash|sh|python3?|node)\s+)?["']?(?:\$(?:\{?ROOT\}?|\{?CHECK_ROOT\}?)/)?([A-Za-z0-9_./-]+\.(?:sh|py|cjs|mjs|js))["']?""",
                code,
            ):
                sub = wpf.normalize_path(m.group(1))
                for try_p in (sub, wpf.normalize_path(os.path.normpath(os.path.join(sdir, sub)))):
                    if try_p in tracked_set and try_p != sp:
                        if wf_key == "python-ci" and track == "delphi" and try_p == "scripts/test-deploy-hooks.sh":
                            break
                        add_dep(try_p, f"{ch} -> {try_p}")
                        if try_p.endswith(".sh"):
                            queue.append((try_p, f"{ch} -> {try_p}"))
                        break

            for m in re.finditer(r"ci/local/test-images\.sh\s+build\s+([^\n]+)", code):
                rest = m.group(1)
                add_dep("ci/local/test-images.sh", f"{ch} -> test-images.sh")
                add_dep("docker-compose.test.yml", f"{ch} -> test-images.sh -> docker-compose.test.yml")
                add_dep("test.env", f"{ch} -> test-images.sh -> test.env")
                m_only = re.search(r"--only\s+([A-Za-z0-9_,-]+)", rest)
                imgs = [x.strip() for x in m_only.group(1).split(",")] if m_only else all_test_images
                for img in imgs:
                    if img in dc_test_builds:
                        b = dc_test_builds[img]
                        docker_builds.append(
                            (b["dockerfile"], b["context"], b["additional_contexts"], f"{ch} -> test-images({img})")
                        )

            for m in re.finditer(r"-f\s+([A-Za-z0-9_./-]+\.ya?ml)", code):
                cf = wpf.normalize_path(m.group(1))
                if cf in tracked_set:
                    add_dep(cf, f"{ch} -> compose -f {cf}")

        # 6. Expand every Dockerfile COPY/ADD source against tracked files & active .dockerignore
        for df_rel, ctx_rel, extra_ctxs, bchain in docker_builds:
            df_ign = f"{df_rel}.dockerignore"
            ctx_ign = ".dockerignore" if ctx_rel == "." else f"{ctx_rel}/.dockerignore"
            active_ign = df_ign if (root / df_ign).is_file() else (ctx_ign if (root / ctx_ign).is_file() else "")
            ign_rules = parse_dockerignore_rules(root, active_ign) if active_ign else []

            for src_rel, detail, is_extra in parse_dockerfile_copy_entries(root, df_rel, ctx_rel, extra_ctxs):
                if src_rel in tracked_set:
                    add_dep(src_rel, f"{bchain} -> {detail}")
                    continue
                use_ign = [] if is_extra else ign_rules

                def _keep(path: str) -> bool:
                    if ctx_rel == ".":
                        rel_ctx = path
                    elif path.startswith(ctx_rel + "/"):
                        rel_ctx = path[len(ctx_rel) + 1 :]
                    else:
                        rel_ctx = path
                    return not _is_dockerignored(rel_ctx, use_ign)

                if src_rel == ".":
                    matches = [f for f in tracked_files if _keep(f)]
                elif any(c in src_rel for c in "*?[]"):
                    matches = [
                        f
                        for f in tracked_files
                        if (wpf.match_pattern(f, src_rel) or wpf.match_pattern(f, src_rel + "/**")) and _keep(f)
                    ]
                else:
                    pfx = src_rel.rstrip("/") + "/"
                    matches = [f for f in tracked_files if f.startswith(pfx) and _keep(f)]

                for ef in matches:
                    add_dep(ef, f"{bchain} -> {detail}")

        results[track] = deps
    return results


def find_missing_rule_inputs(
    discovered: dict[str, dict[str, dict[str, str]]],
    rules_table: dict,
) -> list[tuple[str, str, str, str]]:
    """Return list of (workflow, track, missing_path, chain) not matched by rules_table."""
    missing: list[tuple[str, str, str, str]] = []
    for wf_key, track_map in discovered.items():
        for track, dep_map in track_map.items():
            spec = rules_table[wf_key][track]
            inc = spec["include"]
            exc = spec.get("exclude", ())
            for dep_path, chain in sorted(dep_map.items()):
                if not wpf.match_rule([dep_path], inc, exc):
                    missing.append((wf_key, track, dep_path, chain))
    return missing


# ---------------------------------------------------------------------------
# Test 1: Required-name preservation, observation mode, and truth tables
# ---------------------------------------------------------------------------

class RequiredReportingAndTruthTableTests(unittest.TestCase):
    """Test 1: Required check names, observation mode (skips off), and truth tables."""

    def test_every_managed_workflow_runs_in_observation_mode_with_no_workflow_paths(self):
        self.assertEqual(set(MANAGED_WORKFLOWS), set(wpf.WORKFLOW_RULES))
        for wf_key, (wf_path, req_job_id, req_display, heavy_jobs, uses_agg) in MANAGED_WORKFLOWS.items():
            with self.subTest(workflow=wf_key, file=wf_path.name):
                self.assertTrue(wf_path.is_file(), f"missing workflow {wf_path}")
                text = wf_path.read_text(encoding="utf-8")
                self.assertNotIn("--mode enforce", text, f"{wf_path.name} must keep skips off")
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
                    self.assertIn("--mode observe", jobs["changes"]["raw"])
                    self.assertEqual(req_job["if"], "always()", f"{wf_path.name}:{req_job_id} must run if: always()")
                    self.assertIn("changes", req_job["needs"])
                    self.assertIn("workflow_path_filter.py check-result", req_job["raw"])
                    self.assertIn("--mode observe", req_job["raw"])
                    self.assertIn("--changes-result", req_job["raw"])
                    self.assertIn("--proposed-action", req_job["raw"])
                    self.assertIn("--matched-rule", req_job["raw"])
                    self.assertIn("--reason", req_job["raw"])
                    for hjob in heavy_jobs:
                        self.assertIn(hjob, jobs, f"{wf_path.name} missing heavy job {hjob}")
                        self.assertIn("changes", jobs[hjob]["needs"])
                        # Skips stay OFF: no heavy job may carry an `if:` skip condition!
                        self.assertIsNone(
                            jobs[hjob]["if"],
                            f"{wf_path.name}:{hjob} must run unconditionally in observation mode",
                        )
                        self.assertIn(hjob, req_job["needs"])
                        self.assertIn(f"needs.{hjob}.result", req_job["raw"])
                else:
                    # coordinator-ci.yml single always-running job contract (with skips off):
                    self.assertIsNone(req_job["if"])
                    self.assertIn(f"--workflow {wf_key}", req_job["raw"])
                    self.assertIn("--mode observe", req_job["raw"])
                    self.assertNotIn("steps.paths.outputs.run", req_job["raw"])
                    self.assertIn("fetch-depth: 0", req_job["raw"])
                    self.assertIn("npm ci --prefix server", req_job["raw"])
                    self.assertIn("python coordinator-rs/ci/run.py", req_job["raw"])

                try:
                    import yaml  # type: ignore

                    loaded = yaml.safe_load(text)
                    self.assertIn(req_job_id, loaded["jobs"])
                except ModuleNotFoundError:
                    pass

    def test_required_result_truth_table_exhaustive_both_modes(self):
        changes_states = ("success", "failure", "cancelled", "skipped", "")
        changed_values = ("true", "false", "", "yes", "0")
        job_results = ("success", "failure", "cancelled", "skipped", "timed_out", "")

        for ch_res, changed, j_res in itertools.product(changes_states, changed_values, job_results):
            # Active default: observe mode (skips OFF -> skipped is ALWAYS a failure!)
            expected_observe = (
                ch_res == "success" and changed in ("true", "false") and j_res == "success"
            )
            with self.subTest(mode="observe", changes_result=ch_res, changed=changed, job_result=j_res):
                ok, msg = wpf.evaluate_required_result(
                    changed=changed, job_result=j_res, changes_result=ch_res, mode="observe"
                )
                self.assertEqual(ok, expected_observe)
                if ch_res == "success" and changed == "false" and j_res == "failure":
                    self.assertIn("mismatch", msg)

            # Future enforce mode truth table:
            expected_enforce = (
                ch_res == "success"
                and (
                    (changed in ("true", "false") and j_res == "success")
                    or (changed == "false" and j_res == "skipped")
                )
            )
            with self.subTest(mode="enforce", changes_result=ch_res, changed=changed, job_result=j_res):
                ok, _ = wpf.evaluate_required_result(
                    changed=changed, job_result=j_res, changes_result=ch_res, mode="enforce"
                )
                self.assertEqual(ok, expected_enforce)

    def test_cli_check_result_matches_truth_table(self):
        cases = [
            # (mode, changes_result, changed, job_result, want_rc)
            ("observe", "success", "true", "success", 0),
            ("observe", "success", "false", "success", 0),
            ("observe", "success", "false", "skipped", 1),  # skips are OFF in observe mode!
            ("observe", "success", "true", "skipped", 1),
            ("observe", "success", "false", "failure", 1),
            ("observe", "success", "true", "failure", 1),
            ("observe", "failure", "true", "success", 1),
            ("enforce", "success", "true", "success", 0),
            ("enforce", "success", "false", "skipped", 0),
            ("enforce", "success", "false", "success", 0),
            ("enforce", "success", "true", "skipped", 1),
            ("enforce", "success", "true", "failure", 1),
            ("enforce", "success", "false", "failure", 1),
            ("enforce", "success", "true", "cancelled", 1),
            ("enforce", "success", "true", "timed_out", 1),
            ("enforce", "success", "", "skipped", 1),
            ("enforce", "failure", "false", "skipped", 1),
            ("enforce", "cancelled", "false", "skipped", 1),
        ]
        script = str(ROOT / "ci/workflow_path_filter.py")
        for mode, ch_res, changed, j_res, want_rc in cases:
            with self.subTest(mode=mode, ch_res=ch_res, changed=changed, j_res=j_res):
                proc = subprocess.run(
                    [
                        sys.executable,
                        script,
                        "check-result",
                        "--mode",
                        mode,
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


# ---------------------------------------------------------------------------
# Test 2: Broad-plan fail-open guarantees & observation output contract
# ---------------------------------------------------------------------------

class BroadPlanFailOpenTests(unittest.TestCase):
    """Test 2: All 4 broad-plan triggers force every managed check to would_run."""

    def _assert_all_broad(self, files, expected_cause: str, event: str = "pull_request"):
        for wf_key in wpf.WORKFLOW_RULES:
            plan, _ = wpf.evaluate_workflow_plan(wf_key, files, event=event)
            for track, info in plan.items():
                self.assertTrue(info["run"], f"{wf_key}:{track} must run on {expected_cause}")
                self.assertEqual(info["proposed_action"], "would_run")
                self.assertTrue(info["broad_plan"], f"{wf_key}:{track} must mark broad_plan=True")
                self.assertEqual(info["broad_plan_cause"], expected_cause)
                self.assertTrue(info["matched_rule"].startswith("broad_plan:"))
                self.assertTrue(info["reason"])

    def test_broad_plan_trigger_1_unclassified_path(self):
        for unknown in ("new-service/main.rs", "unknown-top-config.toml", "edge-proxy/router.lua"):
            with self.subTest(path=unknown):
                self._assert_all_broad([unknown], "unclassified_path")
                # Even mixed with a benign doc change, one unclassified path forces broad plan.
                self._assert_all_broad(["docs/README.md", unknown], "unclassified_path")

    def test_broad_plan_trigger_2_selector_tests_or_workflow_change(self):
        for path in (
            "ci/workflow_path_filter.py",
            "ci/tests/test_workflow_path_filters.py",
            ".github/workflows/lint.yml",
            ".github/workflows/test-images.yml",
            ".github/workflows/python-ci.yml",
        ):
            with self.subTest(path=path):
                self._assert_all_broad([path], "verifier_or_workflow_change")

    def test_broad_plan_trigger_3_incomplete_diff_and_non_pr_events(self):
        for event in ("push", "workflow_dispatch", "merge_group", "schedule", ""):
            with self.subTest(event=event):
                self._assert_all_broad(["docs/README.md"], "non_pr_event", event=event)

        self._assert_all_broad(None, "incomplete_diff")
        self._assert_all_broad([], "incomplete_diff")

        # Verify resolve_changed_files returns None in a single-commit repo with unknown base
        # and handles --no-renames so moving a file out of a watched directory still triggers.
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

    def test_broad_plan_trigger_4_shared_inputs_of_uncertain_coverage(self):
        for shared in wpf.SHARED_UNCERTAIN_INPUTS:
            with self.subTest(shared=shared):
                self._assert_all_broad([shared], "shared_uncertain_input")

    def test_observation_cli_emits_mode_rule_action_and_summary(self):
        script = str(ROOT / "ci/workflow_path_filter.py")
        with tempfile.TemporaryDirectory() as tmp:
            gh_out = Path(tmp) / "github_output.txt"
            gh_sum = Path(tmp) / "step_summary.md"
            proc = subprocess.run(
                [
                    sys.executable,
                    script,
                    "match",
                    "--workflow",
                    "python-ci",
                    "--mode",
                    "observe",
                    "--event",
                    "pull_request",
                    "--github-output",
                    str(gh_out),
                    "--step-summary",
                    str(gh_sum),
                    "--files",
                    "docker-compose.yml",
                    "scripts/after_install.sh",
                ],
                text=True,
                capture_output=True,
                check=True,
            )
            self.assertIn("mode=observe enforced=false", proc.stdout)
            self.assertIn("deploy_hooks=true proposed_action=would_run", proc.stdout)
            self.assertIn("delphi=false proposed_action=would_skip", proc.stdout)
            out_map = dict(line.split("=", 1) for line in gh_out.read_text(encoding="utf-8").splitlines())
            self.assertEqual(out_map["mode"], "observe")
            self.assertEqual(out_map["enforced"], "false")
            self.assertEqual(out_map["deploy_hooks_action"], "would_run")
            self.assertEqual(out_map["delphi_action"], "would_skip")
            self.assertEqual(out_map["delphi_rule"], "none")
            self.assertTrue(out_map["deploy_hooks_reason"])
            self.assertTrue(out_map["delphi_reason"])
            summary = gh_sum.read_text(encoding="utf-8")
            self.assertIn("Path Filter Observation", summary)
            self.assertIn("`would_skip`", summary)
            self.assertIn("`would_run`", summary)


# ---------------------------------------------------------------------------
# Test 3: Automated dependency comparison across all 9 managed workflows
# ---------------------------------------------------------------------------

class AutomatedDependencyComparisonTests(unittest.TestCase):
    """Test 3: Compare every workflow's real script/Makefile/Dockerfile inputs to WORKFLOW_RULES."""

    @classmethod
    def setUpClass(cls):
        cls.tracked_files = subprocess.check_output(
            ["git", "ls-files"], cwd=ROOT, text=True
        ).splitlines()
        cls.mk_recipes = parse_makefile_recipes(ROOT)
        cls.dc_test_builds = parse_compose_builds(ROOT, "docker-compose.test.yml")
        cls.discovered = {
            wf_key: discover_workflow_real_inputs(
                ROOT, wf_key, wf_path, cls.tracked_files, cls.mk_recipes, cls.dc_test_builds
            )
            for wf_key, (wf_path, *_rest) in MANAGED_WORKFLOWS.items()
        }

    def test_all_discovered_real_inputs_are_covered_by_workflow_rules(self):
        # Sanity check: ensure extractor actually discovered scripts AND Dockerfile COPY files.
        self.assertGreater(len(self.discovered["cypress-tests"]["run"]), 1000)
        self.assertGreater(len(self.discovered["server-integration"]["run"]), 1000)
        self.assertGreater(len(self.discovered["python-ci"]["delphi"]), 1000)
        self.assertIn("file-server/nginx/render-rust-api.sh", self.discovered["cypress-tests"]["run"])
        self.assertIn("ci/local/runtime.sh", self.discovered["server-integration"]["run"])
        self.assertIn("Makefile", self.discovered["lint"]["run"])

        missing = find_missing_rule_inputs(self.discovered, wpf.WORKFLOW_RULES)
        if missing:
            sample = "\n".join(f"  {wf}:{tr} missing {p}  [{ch}]" for wf, tr, p, ch in missing[:30])
            self.fail(
                f"Automated dependency comparison found {len(missing)} uncovered real input(s):\n{sample}"
            )

        # Also verify evaluate_workflow returns True for a representative sample per workflow.
        for wf_key, track_map in self.discovered.items():
            for track, dep_map in track_map.items():
                for sample_path in sorted(dep_map)[:25]:
                    dec, _, _ = wpf.evaluate_workflow(wf_key, [sample_path], event="pull_request")
                    self.assertTrue(dec[track], f"{wf_key}:{track} failed evaluate_workflow on {sample_path}")

    def test_negative_control_detects_missing_dockerfile_copy_source(self):
        broken = copy.deepcopy(wpf.WORKFLOW_RULES)
        broken["cypress-tests"]["run"]["include"] = tuple(
            p for p in broken["cypress-tests"]["run"]["include"] if p != "file-server/**"
        )
        missing = find_missing_rule_inputs({"cypress-tests": self.discovered["cypress-tests"]}, broken)
        missing_paths = {p for _, _, p, _ in missing}
        self.assertIn("file-server/nginx/render-rust-api.sh", missing_paths)

    def test_negative_control_detects_missing_sourced_runtime_helper(self):
        broken = copy.deepcopy(wpf.WORKFLOW_RULES)
        broken["server-integration"]["run"]["include"] = tuple(
            p for p in broken["server-integration"]["run"]["include"] if p != "ci/local/runtime.sh"
        )
        missing = find_missing_rule_inputs(
            {"server-integration": self.discovered["server-integration"]}, broken
        )
        missing_paths = {p for _, _, p, _ in missing}
        self.assertIn("ci/local/runtime.sh", missing_paths)

    def test_negative_control_detects_missing_makefile_dependency(self):
        broken = copy.deepcopy(wpf.WORKFLOW_RULES)
        broken["lint"]["run"]["include"] = tuple(
            p for p in broken["lint"]["run"]["include"] if p != "Makefile"
        )
        missing = find_missing_rule_inputs({"lint": self.discovered["lint"]}, broken)
        missing_paths = {p for _, _, p, _ in missing}
        self.assertIn("Makefile", missing_paths)


# ---------------------------------------------------------------------------
# Test 4: Exhaustive repo-wide path coverage across 100% of git ls-files
# ---------------------------------------------------------------------------

class RepoWidePathCoverageTests(unittest.TestCase):
    """Test 4: Exhaustive coverage across 100% of tracked files in git ls-files."""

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

            if path.startswith("queue-rs/polis-api/src/"):
                self.assertIn("mixed-identity:run", trigs, f"{path} missed mixed-identity")
            if path.startswith(("queue-rs/polis-auth/", "queue-rs/polis-migrate/", "queue-rs/vendor/postgres/")):
                self.assertIn("mixed-identity:run", trigs, f"{path} missed mixed-identity")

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

            if path in wpf.DEPLOY_HOOK_TEST_FILES:
                self.assertIn("python-ci:deploy_hooks", trigs, f"{path} missed deploy_hooks")
                self.assertNotIn("python-ci:delphi", trigs, f"{path} should not trigger full delphi")
            elif path.startswith("delphi/") and path.endswith(".py"):
                self.assertIn("python-ci:delphi", trigs, f"{path} missed python-ci:delphi")
            if path.startswith("delphi/polismath/"):
                for need in ("coordinator:run", "vote-conventions:run", "cypress-tests:run"):
                    self.assertIn(need, trigs, f"{path} missed {need}")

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

            if path.startswith("coordinator-rs/"):
                self.assertIn("coordinator:run", trigs, f"{path} missed coordinator")
            if path.startswith("ci/vote_convention/"):
                self.assertIn("vote-conventions:run", trigs, f"{path} missed vote-conventions")

    def test_every_tracked_file_is_classified_with_zero_unaccounted(self):
        unaccounted = [p for p in self.all_files if not wpf.is_classified_path(p)]
        matched_count = sum(1 for p in self.all_files if self._triggers(p))
        self.assertGreater(matched_count, 3500)
        self.assertEqual(unaccounted, [], f"unclassified tracked files: {unaccounted}")


# ---------------------------------------------------------------------------
# Test 5: Real-commit replay & counterexample regressions
# ---------------------------------------------------------------------------

class RealCommitReplayTests(unittest.TestCase):
    """Test 5: Replay real recent commits and counterexamples through the exact matcher."""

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

    def test_cypress_builds_nginx_image_even_with_rust_routes_disabled(self):
        for path in (
            "file-server/nginx/render-rust-api.sh",
            "file-server/nginx/rust-api/postComments-target.conf.template",
            "file-server/nginx.Dockerfile.dockerignore",
        ):
            with self.subTest(path=path):
                self.assertTrue(self._eval_all([path])["cypress-tests:run"])
        self.assertFalse(self._eval_all(["docs/README.md"])["cypress-tests:run"])

    def test_make_launched_jobs_track_shared_inputs(self):
        for workflow, (workflow_file, *_) in MANAGED_WORKFLOWS.items():
            if "make check-" not in workflow_file.read_text(encoding="utf-8"):
                continue
            for path in ("Makefile", "ci/local/runtime.sh"):
                with self.subTest(workflow=workflow, path=path):
                    self.assertTrue(self._eval_all([path])[f"{workflow}:run"])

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
        # deploy-hooks, cypress-tests (nginx.Dockerfile COPY), and server-integration
        # (file-server/Dockerfile COPY file-server/. .) must run; full Delphi and 6 other
        # heavy workflows propose would_skip.
        self.assertTrue(res["python-ci:deploy_hooks"])
        self.assertTrue(res["cypress-tests:run"])
        self.assertTrue(res["server-integration:run"])
        for skipped in (
            "python-ci:delphi",
            "coordinator:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "mixed-identity:run",
        ):
            self.assertFalse(res[skipped], f"9-file compose/nginx change should propose skip for {skipped}")

    def test_replay_merged_writers_own_service_commit(self):
        files = self._commit_files("0eb7cc592")
        if files is None:
            self.skipTest("commit 0eb7cc592 absent in shallow clone")
        res = self._eval_all(files)
        self.assertTrue(res["python-ci:deploy_hooks"])
        self.assertTrue(res["cypress-tests:run"])
        self.assertTrue(res["server-integration:run"])
        # Note: merged commit adds queue-rs/polis-api/conformance/nginx-routing.sh,
        # which is copied into postgres/delphi images via COPY --from=queue-rs . .
        self.assertTrue(res["python-ci:delphi"])
        self.assertFalse(res["coordinator:run"])
        self.assertFalse(res["lint:run"])
        self.assertFalse(res["collective-statement-recordings:run"])
        self.assertFalse(res["vote-conventions:run"])
        self.assertFalse(res["delphi-characterization:run"])

    def test_replay_rust_vote_writer_commit(self):
        files = self._commit_files("3964b718f")
        if files is None:
            self.skipTest("commit 3964b718f absent in shallow clone")
        res = self._eval_all(files)
        self.assertTrue(res["mixed-identity:run"])
        # server/Dockerfile-db and delphi/Dockerfile COPY --from=queue-rs . .
        self.assertTrue(res["cypress-tests:run"])
        self.assertTrue(res["server-integration:run"])
        self.assertTrue(res["python-ci:delphi"])
        for skipped in (
            "coordinator:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "python-ci:deploy_hooks",
        ):
            self.assertFalse(res[skipped], f"3964b718f should propose skip for {skipped}")

    def test_replay_rust_next_comment_commit(self):
        files = self._commit_files("7feb416d7")
        if files is None:
            self.skipTest("commit 7feb416d7 absent in shallow clone")
        res = self._eval_all(files)
        # Proves the narrow mixed-identity trigger bug is fixed for polis-api/src changes.
        self.assertTrue(res["mixed-identity:run"])
        self.assertTrue(res["cypress-tests:run"])
        self.assertTrue(res["server-integration:run"])
        self.assertTrue(res["python-ci:delphi"])
        for skipped in (
            "coordinator:run",
            "collective-statement-recordings:run",
            "vote-conventions:run",
            "lint:run",
            "delphi-characterization:run",
            "python-ci:deploy_hooks",
        ):
            self.assertFalse(res[skipped], f"7feb416d7 should propose skip for {skipped}")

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
            self.assertFalse(res[skipped], f"176352b45 should propose skip for {skipped}")

    def test_replay_cdk_storage_commit(self):
        files = self._commit_files("f2f345954")
        if files is None:
            self.skipTest("commit f2f345954 absent in shallow clone")
        res = self._eval_all(files)
        for key, val in res.items():
            self.assertFalse(val, f"CDK-only commit f2f345954 should propose skip for {key}")


if __name__ == "__main__":
    unittest.main()
