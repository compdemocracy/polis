"""Shards and result records for ci/local/delphi-python.sh.

Registered from conftest.pytest_configure. It does nothing unless the entry
point sets one of these environment variables:

  DELPHI_TEST_SHARD="I/N"      keep only shard I of N (1-based). Tests are
                               split by unit: an xdist_group name when the
                               test has one (so shared fixtures or heavy
                               imports run in one shard and on one worker),
                               otherwise its module file. Units are spread
                               over shards by expected two-pass wall seconds
                               (ci/local/delphi-test-durations.json, with
                               conservative defaults spread across shards for
                               unlisted units) so the shards finish together.
                               The plan depends only on the collection and that
                               file, never on the machine, so every shard
                               computes the same plan.
  DELPHI_TEST_MANIFEST=<path>  write the collected and selected node ids
                               (before -m), so the combine step can prove every
                               test ran in exactly one shard.
  DELPHI_TEST_RESULTS=<path>   append one JSON line per test report
                               (controller side under xdist) and write
                               pytest's summary counts to <path>.counts.json.

Selection never drops a test from the whole run: each unit is in exactly one
shard, and the combine step fails if the shard manifests do not add up to the
collected set.
"""

from __future__ import annotations

import json
import os
from pathlib import Path

try:
    import pytest
except ImportError:  # pragma: no cover - stdlib-only host checks
    pytest = None  # type: ignore[assignment]

# Seconds assumed for a test in a unit the durations file does not list.
DEFAULT_TEST_SECONDS = 0.5
# Minimum parallel-pass seconds assumed for an unlisted unit with parallel tests.
DEFAULT_UNIT_SECONDS = 2.0
# Workers assumed when turning parallel-pass seconds into wall seconds (a
# hosted runner's CPUs). A constant, so the plan is the same on every machine.
PLAN_WORKERS = 4
# Fixed cost of starting the second sequential pytest pass (-m serial) when a
# shard has at least one serial-marked test.
SERIAL_PASS_OVERHEAD_SECONDS = 8.0

# Fast test modules that pay a large one-time module import or Numba JIT cost
# per worker process. Keeping each family in one xdist_group amortizes that
# one-time startup across one worker instead of repeating it on every worker.
SHARED_WORKER_GROUPS: dict[str, tuple[str, ...]] = {
    "run-pipeline": (
        "tests/test_bool_flags.py",
        "tests/test_embedding_reuse.py",
        "tests/test_input_bundle.py",
        "tests/test_names_of.py",
        "tests/test_run_delphi_exit_codes.py",
        "tests/test_run_delphi_shadow_switches.py",
        "tests/test_shadow_comment_rules.py",
        "tests/test_shadow_selection.py",
        "tests/test_topic_namer.py",
        "tests/test_topic_namer_provider.py",
        "tests/test_topic_namer_receipt.py",
        "tests/test_topic_namer_record.py",
        "tests/test_topic_namer_scratch.py",
        "tests/test_umap_narrative_pipeline.py",
    ),
    "cluster-seed": (
        "tests/job_graph/test_cluster_seed.py",
    ),
}

_FILE_TO_WORKER_GROUP: dict[str, str] = {
    relpath: group
    for group, paths in SHARED_WORKER_GROUPS.items()
    for relpath in paths
}


def base_nodeid(nodeid: str) -> str:
    """Strip the '@group' suffix xdist's loadgroup scheduler appends."""
    if "@" in nodeid.rsplit("::", 1)[-1]:
        return nodeid.rsplit("@", 1)[0]
    return nodeid


def module_path_of(nodeid: str) -> str:
    """The test file path part of a nodeid."""
    return base_nodeid(nodeid).split("::", 1)[0]


def dataset_of(item) -> str:
    """The dataset a test is parametrized with ('' if none); the same rule as
    conftest's reordering (composite '<dataset>-<blob>' ids map to the dataset)."""
    params = getattr(getattr(item, "callspec", None), "params", None) or {}
    for name in ("dataset_name", "dataset_blob_id"):
        value = params.get(name)
        if isinstance(value, str):
            for suffix in ("-incremental", "-cold_start"):
                if value.endswith(suffix):
                    return value[: -len(suffix)]
            return value
    return ""


def shared_worker_group_of(nodeid: str) -> str:
    """Shared xdist_group name for a fast heavy-import module, or '' if none."""
    return _FILE_TO_WORKER_GROUP.get(module_path_of(nodeid), "")


def unit_of(item) -> str:
    mark = item.get_closest_marker("xdist_group")
    if mark is not None:
        name = mark.kwargs.get("name", mark.args[0] if mark.args else "")
        if name:
            return f"group:{name}"
    return "file:" + module_path_of(item.nodeid)


def _normalize_entry(value) -> tuple[float, float, float]:
    """Normalize a durations entry to (parallel, serial, longest) seconds."""
    if isinstance(value, (list, tuple)):
        values = list(value)
        parallel, serial, longest = (values + [0.0, 0.0, 0.0])[:3]
        return float(parallel), float(serial), float(longest)
    scalar = float(value)
    return scalar * PLAN_WORKERS, 0.0, scalar


def load_duration_table(
    path: str | Path | None = None,
) -> tuple[dict[str, tuple[float, float, float]], dict[int, float]]:
    """Load per-unit [parallel, serial, longest] timings and optional per-shard
    fixed overhead seconds (e.g. shard 1's deploy-hook step)."""
    if path is None:
        path = os.environ.get("DELPHI_TEST_DURATIONS")
    if not path or not Path(path).is_file():
        return {}, {}
    data = json.loads(Path(path).read_text())
    units = {
        str(unit): _normalize_entry(value)
        for unit, value in data.get("units", {}).items()
    }
    overhead: dict[int, float] = {}
    for key, value in data.get("shard_overhead", {}).items():
        try:
            idx = int(key)
        except (TypeError, ValueError):
            continue
        if idx >= 1 and float(value) > 0:
            overhead[idx] = float(value)
    return units, overhead


def _load_durations() -> dict[str, tuple[float, float, float]]:
    units, _ = load_duration_table()
    return units


def unit_floor(unit: str, parallel: float, longest: float) -> float:
    """Minimum parallel-pass wall seconds for one unit on a single worker.

    Under pytest-xdist --dist loadgroup, every test carrying an xdist_group
    runs sequentially on one worker, so its worker floor is its entire
    parallel-pass sum rather than a single test.
    """
    if unit.startswith("group:"):
        return parallel
    return longest


def shard_wall_seconds(
    parallel: float,
    serial: float,
    floor: float,
    has_serial: bool,
    overhead: float = 0.0,
    workers: int = PLAN_WORKERS,
) -> float:
    """Expected wall seconds of a shard across its parallel and serial passes."""
    par_wall = max(parallel / workers, floor) if (parallel > 0 or floor > 0) else 0.0
    ser_wall = (serial + SERIAL_PASS_OVERHEAD_SECONDS) if has_serial else 0.0
    return overhead + par_wall + ser_wall


def _unit_metrics(
    unit: str,
    total_count: int,
    serial_count: int,
    durations: dict[str, tuple[float, float, float] | float],
) -> tuple[float, float, float, bool, bool]:
    """Return (parallel, serial, floor, has_serial, is_known) for a unit."""
    if unit in durations:
        parallel, serial, longest = _normalize_entry(durations[unit])
        has_ser = serial > 0 or serial_count > 0
        return parallel, serial, unit_floor(unit, parallel, longest), has_ser, True
    par_count = max(total_count - serial_count, 0)
    parallel = max(par_count * DEFAULT_TEST_SECONDS, DEFAULT_UNIT_SECONDS) if par_count > 0 else 0.0
    serial = serial_count * DEFAULT_TEST_SECONDS
    longest = DEFAULT_TEST_SECONDS if par_count > 0 else 0.0
    return parallel, serial, unit_floor(unit, parallel, longest), serial_count > 0, False


def _eval_bucket(
    bucket: list[str],
    metrics: dict[str, tuple[float, float, float, bool, bool]],
    overhead: float,
) -> tuple[float, float]:
    """Return (expected_wall_seconds, total_cpu_and_serial_seconds) for a bucket."""
    parallel = sum(metrics[u][0] for u in bucket)
    serial = sum(metrics[u][1] for u in bucket)
    floor = max((metrics[u][2] for u in bucket), default=0.0)
    has_ser = any(metrics[u][3] for u in bucket)
    wall = shard_wall_seconds(parallel, serial, floor, has_ser, overhead=overhead)
    return wall, parallel + serial + overhead


def assign_shards(
    units: dict[str, int],
    durations: dict[str, tuple[float, float, float] | float],
    count: int,
    *,
    serial_counts: dict[str, int] | None = None,
    shard_overhead: dict[int, float] | None = None,
) -> dict[str, int]:
    """Assign each unit to a 1-based shard minimizing expected max wall time.

    Known units are placed first by descending standalone wall time using the
    two-pass shard wall model, followed by a deterministic local refinement
    pass that moves units off the bottleneck shard while strictly improving
    (max_wall, sum_wall). Unlisted units are then spread across distinct shards
    so newly added test files do not pile onto a single shard.
    """
    if count <= 1 or not units:
        return {u: 1 for u in units}
    ser_map = serial_counts or {}
    overheads = [
        float((shard_overhead or {}).get(i + 1, 0.0)) for i in range(count)
    ]
    metrics = {
        u: _unit_metrics(u, n, ser_map.get(u, 0), durations)
        for u, n in units.items()
    }

    def standalone_key(u: str) -> tuple[float, float, str]:
        p, s, fl, hs, _ = metrics[u]
        wall = shard_wall_seconds(p, s, fl, hs)
        return (-wall, -(p + s), u)

    known_units = sorted((u for u in units if metrics[u][4]), key=standalone_key)
    unknown_units = sorted((u for u in units if not metrics[u][4]), key=standalone_key)

    buckets: list[list[str]] = [[] for _ in range(count)]

    # Phase 1: greedy placement of measured units.
    for u in known_units:
        best = min(
            range(count),
            key=lambda i: (
                round(_eval_bucket(buckets[i] + [u], metrics, overheads[i])[0], 6),
                round(_eval_bucket(buckets[i], metrics, overheads[i])[1], 6),
                i,
            ),
        )
        buckets[best].append(u)

    # Phase 2: deterministic lexicographic min-max single-unit move refinement.
    # Minimizes the sorted descending vector of shard walls, then total wall,
    # so secondary shards balance and redundant serial passes collapse even
    # when one shard holds a single long-running unit.
    walls = [_eval_bucket(buckets[i], metrics, overheads[i])[0] for i in range(count)]

    def vector_obj(ws: list[float]) -> tuple[tuple[float, ...], float]:
        rounded = [round(w, 3) for w in ws]
        return (tuple(sorted(rounded, reverse=True)), round(sum(rounded), 3))

    for _ in range(200):
        cur_obj = vector_obj(walls)
        best_move = None
        best_obj = cur_obj
        for src in range(count):
            if len(buckets[src]) <= 1:
                continue
            for idx, u in enumerate(buckets[src]):
                rem = buckets[src][:idx] + buckets[src][idx + 1:]
                w_src = _eval_bucket(rem, metrics, overheads[src])[0]
                for dst in range(count):
                    if dst == src:
                        continue
                    w_dst = _eval_bucket(buckets[dst] + [u], metrics, overheads[dst])[0]
                    cand_walls = list(walls)
                    cand_walls[src] = w_src
                    cand_walls[dst] = w_dst
                    cand_obj = vector_obj(cand_walls)
                    if cand_obj < best_obj:
                        best_obj = cand_obj
                        best_move = (src, dst, u, w_src, w_dst)
        if best_move is None:
            break
        src, dst, unit, w_src, w_dst = best_move
        buckets[src].remove(unit)
        buckets[dst].append(unit)
        walls[src] = w_src
        walls[dst] = w_dst

    # Phase 3: spread unlisted units across shards (fewest unlisted first,
    # while still respecting shard wall time).
    unknown_per_shard = [0] * count
    for u in unknown_units:
        best = min(
            range(count),
            key=lambda i: (
                unknown_per_shard[i],
                round(_eval_bucket(buckets[i] + [u], metrics, overheads[i])[0], 6),
                round(_eval_bucket(buckets[i], metrics, overheads[i])[1], 6),
                i,
            ),
        )
        buckets[best].append(u)
        unknown_per_shard[best] += 1

    # Ensure every shard runs at least one unit when there are enough units.
    if len(units) >= count:
        for empty_i in range(count):
            if buckets[empty_i]:
                continue
            donor = max(
                (j for j in range(count) if len(buckets[j]) > 1),
                key=lambda j: (len(buckets[j]), -j),
            )
            # Move the lightest non-serial unit from donor to keep overhead minimal.
            candidate = min(
                buckets[donor],
                key=lambda u: (metrics[u][3], metrics[u][0] + metrics[u][1], u),
            )
            buckets[donor].remove(candidate)
            buckets[empty_i].append(candidate)

    out: dict[str, int] = {}
    for i, bucket in enumerate(buckets):
        for u in bucket:
            out[u] = i + 1
    return out


def _parse_shard(text: str) -> tuple[int, int]:
    try:
        index, count = (int(p) for p in text.split("/"))
    except ValueError:
        msg = f"DELPHI_TEST_SHARD must look like 2/3, got {text!r}"
        raise (pytest.UsageError(msg) if pytest is not None else ValueError(msg))
    if not 1 <= index <= count:
        msg = f"DELPHI_TEST_SHARD out of range: {text!r}"
        raise (pytest.UsageError(msg) if pytest is not None else ValueError(msg))
    return index, count


def _is_xdist_worker(config) -> bool:
    return hasattr(config, "workerinput")


def _tryfirst_hook(fn):
    return pytest.hookimpl(tryfirst=True)(fn) if pytest is not None else fn


class CiPartition:
    def __init__(self, config):
        self.config = config
        self.shard = os.environ.get("DELPHI_TEST_SHARD") or None
        self.manifest = os.environ.get("DELPHI_TEST_MANIFEST") or None
        self.results = os.environ.get("DELPHI_TEST_RESULTS") or None
        # Opened once, before any test runs: some tests monkeypatch open().
        self._results_fh = None
        if self.results and not _is_xdist_worker(config):
            self._results_fh = open(self.results, "a", buffering=1)

    # tryfirst: see the full collection before -m/-k deselect anything.
    @_tryfirst_hook
    def pytest_collection_modifyitems(self, session, config, items):
        # Keep dataset tests and shared heavy-import modules on one xdist
        # worker (--dist loadgroup) and in one shard, so expensive session
        # caches and module imports run once instead of once per worker.
        for item in items:
            if item.get_closest_marker("xdist_group") is not None:
                continue
            ds = dataset_of(item)
            if ds:
                item.add_marker(pytest.mark.xdist_group(f"dataset-{ds}"))
                continue
            if item.get_closest_marker("serial") is None:
                group = shared_worker_group_of(item.nodeid)
                if group:
                    item.add_marker(pytest.mark.xdist_group(group))
        collected = [base_nodeid(i.nodeid) for i in items]
        units: dict[str, int] = {}
        serial_counts: dict[str, int] = {}
        for item in items:
            u = unit_of(item)
            units[u] = units.get(u, 0) + 1
            if item.get_closest_marker("serial") is not None:
                serial_counts[u] = serial_counts.get(u, 0) + 1
        durations, shard_overhead = load_duration_table()
        index, count = _parse_shard(self.shard) if self.shard else (1, 1)
        if count > 1:
            plan = assign_shards(
                units,
                durations,
                count,
                serial_counts=serial_counts,
                shard_overhead=shard_overhead,
            )
            keep, drop = [], []
            for item in items:
                (keep if plan[unit_of(item)] == index else drop).append(item)
            if drop:
                config.hook.pytest_deselected(items=drop)
            # Dispatch longest-running ungrouped units first within the shard
            # so xdist starts slow tests at t=0 rather than as tail stragglers.
            keep.sort(
                key=lambda item: -unit_floor(
                    unit_of(item),
                    durations.get(unit_of(item), (0.0, 0.0, 0.0))[0],
                    durations.get(unit_of(item), (0.0, 0.0, 0.0))[2],
                )
            )
            items[:] = keep
        # One writer: the plain run, or the first xdist worker (every worker
        # collects the same list; xdist refuses to run otherwise).
        worker = getattr(config, "workerinput", {}).get("workerid")
        if self.manifest and worker in (None, "gw0"):
            Path(self.manifest).write_text(json.dumps({
                "shard": f"{index}/{count}",
                "collected": collected,
                "selected": [base_nodeid(i.nodeid) for i in items],
                "units": {base_nodeid(i.nodeid): unit_of(i) for i in items},
                "serial": [base_nodeid(i.nodeid) for i in items
                           if i.get_closest_marker("serial") is not None],
            }))

    def pytest_runtest_logreport(self, report):
        if self._results_fh is None:
            return
        node = getattr(report, "node", None)
        self._results_fh.write(json.dumps({
            "nodeid": base_nodeid(report.nodeid),
            "when": report.when,
            "outcome": report.outcome,
            "xfail": hasattr(report, "wasxfail"),
            "duration": report.duration,
            "worker": node.gateway.id if node is not None else None,
        }) + "\n")

    # The same numbers as pytest's final summary line, from the controller.
    def pytest_terminal_summary(self, terminalreporter):
        if not self.results or _is_xdist_worker(self.config):
            return
        counts = {key: len(reports) for key, reports in terminalreporter.stats.items()
                  if key and key != "warnings"}
        Path(self.results + ".counts.json").write_text(json.dumps(counts, sort_keys=True))

def register(config):
    if pytest is not None and any(
        os.environ.get(k) for k in ("DELPHI_TEST_SHARD", "DELPHI_TEST_MANIFEST", "DELPHI_TEST_RESULTS")
    ):
        config.pluginmanager.register(CiPartition(config), "delphi_ci_partition")
