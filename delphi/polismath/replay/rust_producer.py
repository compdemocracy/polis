"""The ``rust`` producer of the certification battery.

The battery certifies a math engine by replaying recorded math updates and
comparing what the engine computes with what the Python engine recorded for
the same updates. The Clojure and Python producers are in :mod:`certify`.
This module adds a third, ``rust``: the Rust math crate
(``queue-rs/polis-pca-kmeans``) driven through its ``math-chain`` binary, one
recorded update at a time, carrying the binary's state from each update to
the next.

What the Rust chain computes is compared, and nothing else: ``n``,
``n-cmts``, ``tids``, ``in-conv``, ``pca`` (``center`` and ``comps``),
``base-clusters`` and ``group-clusters``. Everything after the clusters
(representativeness, consensus, group votes, comment priorities, participant
statistics, the comment projections) is not produced, is never filled in
from anywhere else, and is named in every report as not produced.

The comparison is the battery's own: the acceptance projection
(:func:`certify.project_acceptance`), the hash-first match, then the
acceptance-projecting :class:`StepComparer` with its default tolerances,
applied to the produced keys of both sides. The report adds, per entry and
per key, every discrete difference with its update and path, and the largest
float difference.

The Rust producer is selected only by running this module
(``python -m polismath.replay.rust_producer run``). The battery runner in
:mod:`certify` and its CLI are unchanged by it.

Vote sign: the recordings' input is the public export, agree = +1 (read
verbatim by :func:`real_data.read_export_vote_rows`). Each vote goes to the
binary as the export's number with the declaration ``source_agree: "+1"``;
the binary decodes it through the vote contract's conversion and refuses a
value outside agree, disagree and pass. Before any update is produced, the
export is checked against its own comments file: the agree count of every
comment, from the latest votes, must be nearer the file's ``agrees`` than its
``disagrees``. A flipped export is refused.
"""
from __future__ import annotations

import csv
import hashlib
import json
import math
import os
import subprocess
import sys
from importlib import metadata
from pathlib import Path
from typing import Any

from polismath.replay import certify as cert
from polismath.replay import real_data
from polismath.replay import schedule as sched
from polismath.replay import store as st
from polismath.replay.types import ReplayDataset

PRODUCER = "rust"
FORMAT = "polis-math-chain/1"
#: The export convention's agree, as the binary's declaration spells it.
SOURCE_AGREE_EXPORT = "+1"
#: The served-document keys the Rust chain computes.
PRODUCED_KEYS: tuple[str, ...] = (
    "n", "n-cmts", "tids", "in-conv", "pca", "base-clusters", "group-clusters",
)
#: Inside ``pca``, the leaves the Rust chain computes.
PRODUCED_PCA_KEYS: tuple[str, ...] = ("center", "comps")
#: The StepComparer defaults the battery uses, stated in every report.
TOLERANCE = {"abs": 1e-6, "rel": 0.01, "outlier_fraction": 0.01,
             "pca_sign_flip_ignored": True}
#: The walk's own bound, every float, no outliers: the tight tolerance of the
#: stage comparison (``stagecompare.TIGHT``). An entry matches only when the
#: comparer matches AND the walk finds no discrete difference and no float
#: over this bound.
WALK_TOLERANCE = {"abs": 1e-6, "rel": 1e-4, "outlier_fraction": 0.0,
                  "pca_sign_flip_ignored": "per component row"}

_REPO_ROOT = cert._REPO_ROOT
_CRATE_MANIFEST = _REPO_ROOT / "queue-rs" / "polis-pca-kmeans" / "Cargo.toml"
_BIN_NAME = "math-chain"


class RustProducerError(cert.CertifyError):
    """A refusal of the Rust producer, with the stage it happened in."""


# ---------------------------------------------------------------------------
# The binary.
# ---------------------------------------------------------------------------
def locate_binary(*, build: bool = True) -> Path:
    """The ``math-chain`` binary: ``POLIS_MATH_CHAIN_BIN`` when set, else built
    with ``cargo build --release --offline`` (no network) into
    ``CARGO_TARGET_DIR`` or the workspace's ``target``."""
    explicit = os.environ.get("POLIS_MATH_CHAIN_BIN")
    if explicit:
        path = Path(explicit)
        if not path.is_file():
            raise RustProducerError("rust-binary", f"POLIS_MATH_CHAIN_BIN {path} is not a file")
        return path
    target = Path(os.environ.get("CARGO_TARGET_DIR") or (_REPO_ROOT / "queue-rs" / "target"))
    path = target / "release" / _BIN_NAME
    if build:
        result = subprocess.run(
            ["cargo", "build", "--release", "--offline", "--bin", _BIN_NAME,
             "--manifest-path", str(_CRATE_MANIFEST)],
            capture_output=True, text=True,
        )
        if result.returncode != 0:
            raise RustProducerError("rust-build", (result.stderr or "cargo failed").strip()[-1000:])
    if not path.is_file():
        raise RustProducerError("rust-binary", f"{path} was not built")
    return path


def run_update(binary: Path, update: dict[str, Any]) -> dict[str, Any]:
    """One update through the binary: the document in, the result out."""
    result = subprocess.run([str(binary)], input=json.dumps(update), capture_output=True,
                            text=True, timeout=cert.driver_timeout_seconds())
    if result.returncode != 0:
        raise RustProducerError("rust-update", (result.stderr or "non-zero exit").strip()[:1000])
    out = json.loads(result.stdout)
    if out.get("format") != FORMAT or tuple(out.get("produced", ())) != PRODUCED_KEYS:
        raise RustProducerError("rust-update", "the binary's output is not the format this producer reads")
    return out


# ---------------------------------------------------------------------------
# The inputs, and the sign check.
# ---------------------------------------------------------------------------
def export_vote_rows(votes) -> list[list[Any]]:
    """The export's votes as the binary's rows ``[created, pid, tid, vote]``.

    The vote is the export's number, unchanged (agree = +1): no sign is
    computed here. The binary decodes it with the declared convention and
    refuses anything that is not agree, disagree or pass."""
    return [[v.t_ms, v.pid, v.tid, v.sign] for v in votes]


def check_export_sign(ds: ReplayDataset, comments_csv: Path | None) -> dict[str, int]:
    """Refuses a flipped export. From the latest vote of each participant on
    each comment, the number of agrees per comment is compared with the
    comments file's ``agrees`` and ``disagrees`` columns: the agree count must
    be nearer ``agrees`` in total. An export with no comments file cannot be
    checked and is refused."""
    if comments_csv is None or not Path(comments_csv).is_file():
        raise RustProducerError("vote-sign", "no comments file to check the export's sign against")
    latest: dict[tuple[int, int], tuple[int, int]] = {}
    for v in ds.votes:
        key = (v.pid, v.tid)
        if key not in latest or v.t_ms >= latest[key][0]:
            latest[key] = (v.t_ms, v.sign)
    ours: dict[int, int] = {}
    for (_pid, tid), (_t, sign) in latest.items():
        if sign == int(SOURCE_AGREE_EXPORT):
            ours[tid] = ours.get(tid, 0) + 1
    to_agrees = to_disagrees = 0
    with open(comments_csv, newline="") as fh:
        for row in csv.DictReader(fh):
            tid = int(row["comment-id"])
            n = ours.get(tid, 0)
            to_agrees += abs(n - int(row["agrees"]))
            to_disagrees += abs(n - int(row["disagrees"]))
    if to_agrees >= to_disagrees:
        raise RustProducerError(
            "vote-sign", f"the export reads flipped: agree counts are {to_agrees} from the "
                         f"comments file's agrees and {to_disagrees} from its disagrees")
    return {"distance_to_agrees": to_agrees, "distance_to_disagrees": to_disagrees}


def _moderated_out(current: set[int], events) -> set[int]:
    """The comments moderated out after ``events``, in order: a meta comment
    or ``mod == -1`` is out; any other moderation puts it back."""
    out = set(current)
    for m in events:
        if m.is_meta or m.mod == -1:
            out.add(m.tid)
        else:
            out.discard(m.tid)
    return out


def moderated_out_per_update(steps) -> list[list[int]]:
    """The moderated-out set each update is given, in step order, as the
    Python driver gives it: the driver recomputes on the moderation of the
    steps before this one and applies this step's events after it (the votes
    recompute first, then ``mod_update``), so an event reaches the math at
    the next update, never at its own step's."""
    sets: list[list[int]] = []
    mod_out: set[int] = set()
    for step in steps:
        sets.append(sorted(mod_out))
        mod_out = _moderated_out(mod_out, step.mod_events)
    return sets


# ---------------------------------------------------------------------------
# Producing a recording.
# ---------------------------------------------------------------------------
def produce_recording(expected: cert.ExpectedEntry, out_dir: Path, binary: Path) -> dict[str, Any]:
    """Runs every checkpoint of ``expected`` through the binary, in order,
    each carrying the state the one before it wrote, and writes
    ``step-NNN.json`` (the cursor and ``blob``, as the Python recording does)
    into ``out_dir``. Returns what the run checked."""
    if expected.events_meta_sha is not None:
        raise RustProducerError("inventory", "the rust producer reads export CSV entries only")
    ds = real_data.load_export_votes(expected.entry.dataset)
    if ds.n != expected.stream_end:
        raise RustProducerError("input-changed", "the export changed after the inventory")
    sign = check_export_sign(ds, cert.comments_csv_path(expected.entry.dataset))
    steps = sched.slice_schedule(ds, expected.spec)
    if [s.cut_slot for s in steps] != [c["cut_slot"] for c in expected.checkpoints]:
        raise RustProducerError("checkpoint-identity", "the schedule's cuts differ from the inventory")
    out_dir.mkdir(parents=True, exist_ok=True)
    for old in out_dir.glob("step-*.json"):
        old.unlink()
    state = None
    moderated = moderated_out_per_update(steps)
    for step, checkpoint, mod_out in zip(steps, expected.checkpoints, moderated):
        result = run_update(binary, {
            "format": FORMAT,
            "source_agree": SOURCE_AGREE_EXPORT,
            "votes": export_vote_rows(ds.votes[:step.cut_slot]),
            "moderated_out": mod_out,
            "state": state,
        })
        state = result["state"]
        record = {**checkpoint, "blob": result["blob"]}
        (out_dir / f"step-{checkpoint['index']:03d}.json").write_text(json.dumps(record, sort_keys=True))
    return {"vote_sign": sign, "restart_after": expected.spec.restart_after,
            # The binary has no reload: its state is carried through the
            # Python driver's restart seam, so the seam is not exercised.
            "rust_restart": None if expected.spec.restart_after is None
            else "not replayed: the chain's state is carried through the seam",
            "moderation_events": sum(len(s.mod_events) for s in steps)}


def ensure_python_recording(expected: cert.ExpectedEntry, root: Path) -> Path:
    """The Python engine's recording for the entry, made with THIS
    interpreter's packages (``sys.executable``, not ``uv run``), so the
    versions it was made with are the ones the report names. Reused when its
    manifest matches."""
    entry, spec = expected.entry, expected.spec
    py_dir = st.recording_dir(entry.dataset, entry.schedule_id, root=root) / "py"
    manifest = {"manifest_version": 1, "votes_sha256": expected.votes_sha,
                "schedule_hash": cert.canonical_schedule_hash(spec),
                "engine_tree_sha256": cert._engine_tree_hash_cached(),
                "python": sys.executable, "packages": package_versions(),
                **({"comments_csv_sha256": expected.comments_sha} if expected.comments_sha else {})}
    path = py_dir / "rust_cache_manifest.json"
    if path.is_file() and json.loads(path.read_text()) == manifest:
        return py_dir
    tmp_schedule = cert._write_temp_schedule(spec, root)
    cert._clear_recording(py_dir)
    env = dict(os.environ, OMP_NUM_THREADS="1", OPENBLAS_NUM_THREADS="1")
    result = subprocess.run(
        [sys.executable, "scripts/replay_driver.py", "run", "--schedule", str(tmp_schedule),
         "--out", str(root)], cwd=str(cert._DELPHI_ROOT), env=env, capture_output=True,
        text=True, timeout=cert.driver_timeout_seconds())
    if result.returncode != 0:
        raise RustProducerError("py-driver", (result.stderr or result.stdout).strip()[:1000])
    path.write_text(json.dumps(manifest, sort_keys=True))
    return py_dir


def package_versions() -> dict[str, str]:
    out = {}
    for name in ("numpy", "scipy", "scikit-learn", "pandas"):
        try:
            out[name] = metadata.version(name)
        except metadata.PackageNotFoundError:
            out[name] = "absent"
    return out


# ---------------------------------------------------------------------------
# Comparing.
# ---------------------------------------------------------------------------
def produced_projection(blob: dict[str, Any]) -> dict[str, Any]:
    """The acceptance projection, restricted to what the Rust chain computes."""
    projected = cert.project_acceptance(blob)
    out = {k: projected[k] for k in PRODUCED_KEYS if k in projected}
    if isinstance(out.get("pca"), dict):
        out["pca"] = {k: out["pca"][k] for k in PRODUCED_PCA_KEYS if k in out["pca"]}
    return out


def _within(a: float, b: float) -> bool:
    return abs(a - b) <= WALK_TOLERANCE["abs"] + WALK_TOLERANCE["rel"] * max(abs(a), abs(b))


def walk(rust: Any, py: Any, path: str, report: dict[str, Any], step: int) -> None:
    """Every leaf of both sides: integers, strings, booleans and shapes
    exactly; floats by their difference (a PCA component row by the smaller
    of its two signs, as the comparer allows a sign flip)."""
    key = path.split(".")[0].split("[")[0]
    floats = report["floats"].setdefault(key, {"values": 0, "bits_differ": 0, "max_abs": 0.0,
                                               "at": None, "over_tolerance": 0})
    if path == "pca.comps" and isinstance(rust, list) and isinstance(py, list) and len(rust) == len(py):
        for i, (r, p) in enumerate(zip(rust, py)):
            if isinstance(r, list) and isinstance(p, list) and len(r) == len(p) and r:
                same = sum(abs(a - b) for a, b in zip(r, p))
                flipped = sum(abs(a + b) for a, b in zip(r, p))
                if flipped < same:
                    p = [-x for x in p]
            walk(r, p, f"{path}[{i}]", report, step)
        return
    if isinstance(rust, dict) and isinstance(py, dict):
        if set(rust) != set(py):
            report["discrete"].append({"step": step, "path": path, "rust_keys": sorted(rust),
                                       "python_keys": sorted(py)})
        for k in sorted(set(rust) & set(py)):
            walk(rust[k], py[k], f"{path}.{k}" if path else k, report, step)
        return
    if isinstance(rust, list) and isinstance(py, list):
        if len(rust) != len(py):
            report["discrete"].append({"step": step, "path": path, "rust_len": len(rust),
                                       "python_len": len(py)})
            return
        for i, (r, p) in enumerate(zip(rust, py)):
            walk(r, p, f"{path}[{i}]", report, step)
        return
    if isinstance(rust, float) or isinstance(py, float):
        if isinstance(rust, (int, float)) and isinstance(py, (int, float)) \
                and not isinstance(rust, bool) and not isinstance(py, bool):
            a, b = float(rust), float(py)
            floats["values"] += 1
            if a != b:
                floats["bits_differ"] += 1
            d = abs(a - b) if math.isfinite(a) and math.isfinite(b) else math.inf
            if d > floats["max_abs"]:
                floats["max_abs"], floats["at"] = d, f"step-{step:03d} {path}"
            if not _within(a, b):
                floats["over_tolerance"] += 1
            return
    if rust != py or type(rust) is not type(py):
        report["discrete"].append({"step": step, "path": path, "rust": rust, "python": py})


def compare(rust_dir: Path, py_dir: Path, expected: cert.ExpectedEntry) -> dict[str, Any]:
    """The battery's comparison of the produced keys, step by step, and the
    walk's counts. The Python recording's inventory is validated first."""
    cert.validate_recording_inventory(py_dir, "py", expected)
    py_blobs = st.load_step_blobs(py_dir)
    rust_blobs = [json.loads((rust_dir / f"step-{c['index']:03d}.json").read_text())["blob"]
                  for c in expected.checkpoints]
    if len(py_blobs) != len(rust_blobs):
        raise RustProducerError("step-count-mismatch", f"rust={len(rust_blobs)}, py={len(py_blobs)}")
    comparer = cert._acceptance_projecting_comparer()
    report: dict[str, Any] = {"discrete": [], "floats": {}}
    per_step = []
    for i, (r_blob, p_blob) in enumerate(zip(rust_blobs, py_blobs)):
        cut = expected.checkpoints[i]["cut_slot"]
        cert.validate_checkpoint_blob(r_blob, f"rust: step-{i:03d}", require_keys=cut != 0)
        r, p = produced_projection(r_blob), produced_projection(p_blob)
        missing = sorted(set(PRODUCED_KEYS) - set(p))
        walk(r, p, "", report, i)
        if cert._canonical_hash(r) == cert._canonical_hash(p):
            per_step.append({"step": i, "match": True, "hash_match": True})
            continue
        step = comparer.compare_step(r, p, i)
        per_step.append({"step": i, "match": step["match"], "hash_match": False,
                         "families": step["families"],
                         **({"python_lacks": missing} if missing else {})})
    return {"per_step": per_step, **report}


def certify_entry(entry: cert.BatteryEntry, *, root: Path, binary: Path) -> dict[str, Any]:
    """One battery entry with the Rust producer, against the Python recording."""
    base = {"dataset": entry.dataset, "schedule_id": entry.schedule_id, "producer": PRODUCER}
    try:
        expected = cert.prepare_entry(entry)
        py_dir = ensure_python_recording(expected, root)
        rust_dir = st.recording_dir(entry.dataset, entry.schedule_id, root=root) / PRODUCER
        checked = produce_recording(expected, rust_dir, binary)
        result = compare(rust_dir, py_dir, expected)
    except Exception as exc:  # noqa: BLE001 - one bad entry must not end the run
        return {**base, **cert._entry_error(entry, exc)}
    diverged = [s["step"] for s in result["per_step"] if not s["match"]]
    over = {k: v["over_tolerance"] for k, v in result["floats"].items() if v["over_tolerance"]}
    matched = not diverged and not result["discrete"] and not over
    return {**base, "verdict": "MATCH" if matched else "DIVERGENCE",
            "walk_over_tolerance": over,
            "checkpoints": len(expected.checkpoints), "diverged_steps": diverged,
            "discrete_differences": result["discrete"], "floats": result["floats"],
            "per_step": result["per_step"], **checked}


def run(entries: list[cert.BatteryEntry], *, root: Path, only: str | None = None) -> dict[str, Any]:
    if only is not None:
        entries = cert._filter_only(entries, only)
    binary = locate_binary()
    results = [certify_entry(e, root=root, binary=binary) for e in entries]
    return {
        "schema": "polis-certification-rust/1",
        "producer": PRODUCER,
        "compared": list(PRODUCED_KEYS),
        "compared_pca": list(PRODUCED_PCA_KEYS),
        "not_produced": "everything else in the served document: repness, consensus, "
                        "group-aware-consensus, group-votes, votes-base, comment-priorities, "
                        "user-vote-counts, mod-in, mod-out, meta-tids, timestamps, "
                        "pca.comment-projection, pca.comment-extremity",
        "not_compared": [
            "the served document's list order: both sides are canonicalized (tids, in-conv, "
            "base-cluster and group order) before they are compared",
            "a restart: the binary has no reload, so at a restart seam its state is carried "
            "straight through (rust_restart on such entries); the seam is not exercised",
            "moderation, on any entry whose moderation_events is 0",
            "the participants' projections, except through the base-cluster centres",
            "the chosen k and the smoother's state, except through the groups they give",
        ],
        "verdict_rule": "MATCH only when the battery's comparer matches at every step AND the "
                        "walk finds no discrete difference and no float over walk_tolerance",
        "tolerance": TOLERANCE,
        "walk_tolerance": WALK_TOLERANCE,
        "python": {"executable": sys.executable, "packages": package_versions()},
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "entries": results,
    }


def main(argv: list[str] | None = None) -> int:
    import argparse

    parser = argparse.ArgumentParser(prog="python -m polismath.replay.rust_producer")
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("run", help="the battery with the rust producer")
    p.add_argument("--battery", type=Path, default=cert.DEFAULT_BATTERY_PATH)
    p.add_argument("--only", default=None)
    p.add_argument("--root", type=Path, default=None)
    p.add_argument("--report", type=Path, required=True)
    args = parser.parse_args(argv)
    root = args.root or st.replays_root()
    report = run(cert.load_battery(args.battery), root=root, only=args.only)
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2, sort_keys=True, default=str))
    for e in report["entries"]:
        floats = {k: f"{v['max_abs']:.3g}" for k, v in e.get("floats", {}).items()}
        print(f"{e['dataset']}:{e['schedule_id']} {e['verdict']} checkpoints={e.get('checkpoints')} "
              f"discrete={len(e.get('discrete_differences', []))} max_float={floats} "
              f"{e.get('reason', '')}")
    ok = all(e["verdict"] in ("MATCH", "SKIPPED") for e in report["entries"])
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
