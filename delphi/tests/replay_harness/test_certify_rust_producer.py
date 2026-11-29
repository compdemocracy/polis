"""The rust producer of the certification battery (polismath.replay.rust_producer)."""
from __future__ import annotations

import csv
import os
from pathlib import Path

import pytest

from polismath.replay import certify as cert
from polismath.replay import real_data
from polismath.replay import rust_producer as rp
from polismath.utils import vote_convention as vc

VW = "vw"


def _comments_csv(dataset: str) -> Path:
    path = cert.comments_csv_path(dataset)
    assert path is not None
    return path


def test_certify_rust_producer_refuses_a_flipped_export(tmp_path):
    ds = real_data.load_export_votes(VW)
    # The public export as it is: its sign reads as recorded.
    checked = rp.check_export_sign(ds, _comments_csv(VW))
    assert checked["distance_to_agrees"] < checked["distance_to_disagrees"]
    # The same export with agree and disagree exchanged: refused.
    votes_csv = cert.votes_csv_path(VW)
    flipped = tmp_path / "flipped-votes.csv"
    # Agree and disagree exchanged, named by the export convention's values.
    agree, disagree = str(vc.EXPORT_AGREE_VALUE), str(vc.SEMANTIC_DISAGREE)
    swap = {agree: disagree, disagree: agree}
    with open(votes_csv, newline="") as src, open(flipped, "w", newline="") as dst:
        reader = csv.DictReader(src)
        writer = csv.DictWriter(dst, fieldnames=reader.fieldnames)
        writer.writeheader()
        for row in reader:
            row["vote"] = swap.get(row["vote"], row["vote"])
            writer.writerow(row)
    with pytest.raises(rp.RustProducerError) as refused:
        rp.check_export_sign(real_data.load_votes_csv(flipped), _comments_csv(VW))
    assert refused.value.stage == "vote-sign"


def test_an_export_without_its_comments_file_is_refused():
    ds = real_data.load_export_votes(VW)
    with pytest.raises(rp.RustProducerError):
        rp.check_export_sign(ds, None)


def test_votes_go_to_the_binary_as_the_exports_numbers():
    ds = real_data.load_export_votes(VW)
    rows = rp.export_vote_rows(ds.votes[:5])
    assert rows == [[v.t_ms, v.pid, v.tid, v.sign] for v in ds.votes[:5]]
    assert rp.SOURCE_AGREE_EXPORT == "+1"


def test_the_projection_keeps_only_what_the_chain_computes():
    blob = {"n": 3, "n-cmts": 2, "tids": [0, 1], "in-conv": [1, 2],
            "pca": {"center": [0.5, -0.5], "comps": [[1.0, 0.0], [0.0, 1.0]],
                    "comment-projection": [[0.1, 0.2], [0.3, 0.4]],
                    "comment-extremity": [0.1, 0.2]},
            "base-clusters": {"id": [0], "members": [[1, 2]], "x": [0.1], "y": [0.2], "count": [2]},
            "group-clusters": [{"id": 0, "members": [0], "center": [0.1, 0.2]}],
            "repness": {"0": []}, "consensus": {}, "user-vote-counts": {"1": 2}}
    out = rp.produced_projection(blob)
    assert set(out) <= set(rp.PRODUCED_KEYS)
    assert set(out["pca"]) == {"center", "comps"}
    assert "repness" not in out and "user-vote-counts" not in out


def test_the_walk_locates_a_discrete_difference_and_sizes_floats():
    report = {"discrete": [], "floats": {}}
    rp.walk({"n": 3, "pca": {"comps": [[1.0, 2.0]]}}, {"n": 4, "pca": {"comps": [[-1.0, -2.0]]}},
            "", report, 2)
    assert report["discrete"] == [{"step": 2, "path": "n", "rust": 3, "python": 4}]
    # A component's sign flip is not a difference.
    assert report["floats"]["pca"]["max_abs"] == 0.0


def test_moderation_follows_the_events_in_order():
    from polismath.replay.types import ModEvent
    out = rp._moderated_out(set(), [ModEvent(1, 5, -1), ModEvent(2, 6, 0, is_meta=True),
                                    ModEvent(3, 5, 1)])
    assert out == {6}


def test_a_steps_moderation_reaches_the_math_at_the_next_update():
    """A small moderated schedule by hand: step 0 moderates comment 5 out,
    step 1 brings 5 back and moderates 7 out, step 2 has no events. As the
    Python driver orders it (recompute, then this step's events), update 0
    sees nothing out, update 1 sees {5}, update 2 sees {7}. Applying a step's
    events before its own update would give [5], [7], [7] and fails here."""
    from types import SimpleNamespace

    from polismath.replay.types import ModEvent
    steps = [SimpleNamespace(mod_events=(ModEvent(1, 5, -1),)),
             SimpleNamespace(mod_events=(ModEvent(2, 5, 1), ModEvent(3, 7, -1))),
             SimpleNamespace(mod_events=())]
    assert rp.moderated_out_per_update(steps) == [[], [5], [7]]


def test_the_battery_inventory_is_unchanged_without_the_rust_producer():
    assert cert.PRODUCERS == ("clj", "py", "rust")
    entry = cert.load_battery()[0]
    expected = cert.prepare_entry(entry)
    assert [i["engine"] for i in expected.inventory()] == ["clj", "py"]


@pytest.mark.skipif(not os.environ.get("POLIS_MATH_CHAIN_BIN"), reason="needs the built binary")
def test_the_binary_refuses_a_vote_outside_the_three_choices():
    binary = rp.locate_binary(build=False)
    with pytest.raises(rp.RustProducerError):
        rp.run_update(binary, {"format": rp.FORMAT, "source_agree": "+1",
                               "votes": [[1, 0, 0, 2]], "moderated_out": [], "state": None})
    with pytest.raises(rp.RustProducerError):
        rp.run_update(binary, {"format": rp.FORMAT, "votes": [[1, 0, 0, 1]],
                               "moderated_out": [], "state": None})
