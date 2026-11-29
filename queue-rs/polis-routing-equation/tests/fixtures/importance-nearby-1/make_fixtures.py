#!/usr/bin/env python3
"""Independent generator for the importance-nearby/1 fixtures.

Written from the term's specification, not from the Rust source: plain
dictionaries, plain loops, Python's own math.exp and math.log. The Rust test
`tests/importance_nearby.rs` reads every JSON file this script writes and
requires the library's multipliers to match within 1e-12.

The term, for opinion groups g (G of them) and a scored comment j:

  a_i   = 1 if V_i >= D * U_i, else V_i / (D * U_i)      (D = votes_per_mark)
  A_gl  = sum of a_i over markers i in g who marked l
  S_gl  = the group's votes seen on l (agreed + disagreed + passed counts)
  R_g   = sum_l A_gl / sum_l S_gl   (undefined when either sum is 0)
  N(j)  = j (weight 1) and j's listed neighbours (their edge weights); a
          comment with no list is its own neighbourhood. Under "own-only", a
          moderated-out neighbour l != j is left out of the sums.
  E_gj  = sum over N(j) of K * A_gl;  St_gj = sum over N(j) of K * S_gl
  t1    = 1 - exp(-A_gj / own_scale)
  rate:  x = ((E + kappa R) / (St + kappa)) / R;  t2 = 1 - exp(-(x - 1) / excess_scale) if x > 1 else 0
  count: c = E - R St;                           t2 = 1 - exp(-c / count_scale)        if c > 0 else 0
  (t2 = 0 when R is undefined)
  f     = bump t1 + lift t2
  geomean:  m = exp(sum_g log(1 + strength f) / G)
  noisy-or: m = 1 + strength (bump + lift) (1 - prod_g (1 - f / (bump + lift)))

Neutral (every multiplier exactly 1, nothing composed): strength 0 or
bump + lift = 0; fewer than min_groups or more than max_groups groups; no
marker in a group marked anything; no scored comment has a mark in its
neighbourhood.

Usage: python3 -I make_fixtures.py <output directory>
"""

import json
import math
import struct
import sys

# The rank kernel at k = 10, as float4 bits (exp(-rank / 10), rank 1..10).
RANK_K10_BITS = [0x3F67A36D, 0x3F519857, 0x3F3DA643, 0x3F2B9A18, 0x3F1B4598,
                 0x3F0C7EEB, 0x3EFE406E, 0x3EE60E72, 0x3ED029E6, 0x3EBC5AB2]


def f32(bits):
    return struct.unpack("<f", struct.pack("<I", bits))[0]


RANK_K10 = [f32(b) for b in RANK_K10_BITS]

BASE_PARAMS = {
    "combine": "geomean", "dilution": "issue217-added-bounded", "votes_per_mark": 20,
    "own_scale": 0.5, "form": "rate", "prior_strength": 2.0, "excess_scale": 1.0,
    "count_scale": 3.0, "bump": 0.15, "lift": 0.6, "strength": 1.0,
    "min_groups": 2, "max_groups": 8, "moderated": "spread",
}


def reference(case):
    p = case["params"]
    groups = sorted(g["id"] for g in case["groups"])
    G = len(groups)
    b1, b2, sig = p["bump"], p["lift"], p["strength"]
    if sig == 0 or b1 + b2 == 0:
        return {"neutral": "StrengthZero"}
    if G < p["min_groups"]:
        return {"neutral": "TooFewGroups"}
    if G > p["max_groups"]:
        return {"neutral": "TooManyGroups"}
    D = p["votes_per_mark"]
    A = {}
    for m in case["markers"]:
        if m["group"] is None:
            continue
        V, U = m["votes_cast"], m["marks_used"]
        a = 1.0 if V >= D * U else V / (D * U)
        for c in m["marks"]:
            A[(m["group"], c)] = A.get((m["group"], c), 0.0) + a
    if not A:
        return {"neutral": "NoMarks"}
    S = {}
    for g, c, ag, dg, pg in case["cells"]:
        S[(g, c)] = ag + dg + pg
    R = {}
    for g in groups:
        num = 0.0
        for (gg, c) in sorted(A, key=lambda k: k[1]):
            if gg == g:
                num += A[(gg, c)]
        den = sum(v for (gg, _), v in S.items() if gg == g)
        R[g] = num / den if num > 0 and den > 0 else None
    rows = {}
    if case["neighbours"] is not None:
        ids = case["neighbours"]["ids"]
        for idx, j in enumerate(ids):
            rows[j] = [(ids[t], w) for t, w in case["neighbours"]["rows"][idx]]
    moderated = set(case["moderated_out"])
    own_only = p["moderated"] == "own-only"
    out = []
    reached = False
    for j in sorted(case["scored"]):
        nb = [(j, 1.0)]
        for l, w in rows.get(j, []):
            if own_only and l in moderated:
                continue
            nb.append((l, w))
        fs = []
        for g in groups:
            if any(A.get((g, l), 0.0) > 0 for l, _ in nb):
                reached = True
            own = A.get((g, j), 0.0)
            E = 0.0
            St = 0.0
            for l, w in nb:
                E += w * A.get((g, l), 0.0)
                St += w * S.get((g, l), 0)
            t1 = 1.0 - math.exp(-own / p["own_scale"])
            t2 = 0.0
            if R[g] is not None:
                if p["form"] == "rate":
                    x = ((E + p["prior_strength"] * R[g]) / (St + p["prior_strength"])) / R[g]
                    if x > 1:
                        t2 = 1.0 - math.exp(-(x - 1.0) / p["excess_scale"])
                else:
                    c = E - R[g] * St
                    if c > 0:
                        t2 = 1.0 - math.exp(-c / p["count_scale"])
            fs.append(b1 * t1 + b2 * t2)
        if p["combine"] == "geomean":
            m = math.exp(sum(math.log(1.0 + sig * f) for f in fs) / G)
        else:
            prod = 1.0
            for f in fs:
                prod *= 1.0 - f / (b1 + b2)
            m = 1.0 + sig * (b1 + b2) * (1.0 - prod)
        out.append([j, m])
    if not reached:
        return {"neutral": "NoMarkedScored"}
    return {"lifted": out}


def two_groups_four_comments():
    # F1's set-up: groups A (0) and B (1), two members each, every participant
    # votes on all four comments (seen 2 per group and comment); k = 1 with
    # the rank-1 weight 1/e as float4; a1 marks c1 (V 4, U 1); b1 marks c1
    # and c2 (V 4, U 2).
    k1 = RANK_K10[9]  # 1/e: the k = 1 kernel's one weight
    return {
        "params": dict(BASE_PARAMS),
        "groups": [{"id": 0, "members": 2}, {"id": 1, "members": 2}],
        "cells": [[g, c, 1, 1, 0] for g in (0, 1) for c in (1, 2, 3, 4)],
        "scored": [1, 2, 3, 4],
        "markers": [
            {"group": 0, "votes_cast": 4, "marks_used": 1, "marks": [1]},
            {"group": 1, "votes_cast": 4, "marks_used": 2, "marks": [1, 2]},
        ],
        "neighbours": {"ids": [1, 2, 3, 4], "rows": [[[1, k1]], [[0, k1]], [[1, k1]], [[2, k1]]]},
        "moderated_out": [],
    }


def cases():
    out = {}
    f1 = two_groups_four_comments()
    f1["name"] = "F1"
    f1["what"] = "two groups, four comments, k = 1: rate form, geometric mean"
    out["f1-two-groups.json"] = f1

    f1c = two_groups_four_comments()
    f1c["name"] = "F1-count"
    f1c["what"] = "F1 with tier 2 as a count above the usual (count form)"
    f1c["params"]["form"] = "count"
    out["f1-count.json"] = f1c

    f1n = two_groups_four_comments()
    f1n["name"] = "F1-noisy-or"
    f1n["what"] = "F1 combined over groups by noisy-or"
    f1n["params"]["combine"] = "noisy-or"
    out["f1-noisy-or.json"] = f1n

    f2 = two_groups_four_comments()
    f2["name"] = "F2"
    f2["what"] = "F1 with b1's marks removed: group B marks nothing and is neutral"
    f2["markers"] = f2["markers"][:1]
    out["f2-one-group-marks.json"] = f2

    f3 = two_groups_four_comments()
    f3["name"] = "F3"
    f3["what"] = "one opinion group only: neutral"
    f3["groups"] = f3["groups"][:1]
    f3["cells"] = [c for c in f3["cells"] if c[0] == 0]
    f3["markers"] = f3["markers"][:1]
    out["f3-one-group.json"] = f3

    f4 = two_groups_four_comments()
    f4["name"] = "F4"
    f4["what"] = "no marks at all: neutral"
    f4["markers"] = []
    out["f4-no-marks.json"] = f4

    f5 = two_groups_four_comments()
    f5["name"] = "F5"
    f5["what"] = "comment 5 has no vector: its own neighbourhood, lifted by its own mark only"
    f5["cells"] += [[0, 5, 1, 0, 0], [1, 5, 0, 1, 0]]
    f5["scored"] = [1, 2, 3, 4, 5]
    f5["markers"] = [{"group": 0, "votes_cast": 40, "marks_used": 1, "marks": [5]}]
    out["f5-no-vector.json"] = f5

    k = RANK_K10
    f6 = {
        "name": "F6",
        "what": "a tie: comments 2 and 3 alike in every input give the same bits, whatever the marker order",
        "params": dict(BASE_PARAMS),
        "groups": [{"id": 3, "members": 6}, {"id": 7, "members": 6}],
        "cells": [[g, c, 1, 0, 0] for g in (3, 7) for c in (1, 2, 3)]
        + [[g, c, 2, 2, 1] for g in (3, 7) for c in range(4, 10)],
        "scored": list(range(1, 10)),
        "markers": [
            {"group": 7, "votes_cast": 30, "marks_used": 1, "marks": [1]},
            {"group": 3, "votes_cast": 30, "marks_used": 3, "marks": [1]},
            {"group": None, "votes_cast": 9, "marks_used": 1, "marks": [2]},
        ],
        "neighbours": {"ids": [1, 2, 3], "rows": [[[1, k[0]], [2, k[1]]], [[0, k[0]], [2, k[1]]], [[0, k[0]], [1, k[1]]]]},
        "moderated_out": [],
    }
    out["f6-tie.json"] = f6

    out["f7-ring-40000.json"] = ring_case()
    return out


def ring_case():
    # A constructed large case, defined by formula (the Rust test builds the
    # same inputs from the same formula): 39,900 comments with vectors on a
    # ring (row j: the next ten tids, rank kernel at k = 10), 100 comments with
    # no vector, three groups, 3,000 markers, moderated-out tids every 1,009th
    # under "own-only". Expected values are given for a sample of comments.
    spec = {"ring": 39900, "unplaced": 100, "groups": 3, "markers": 3000}
    n, extra = spec["ring"], spec["unplaced"]
    total = n + extra
    case = {
        "params": dict(BASE_PARAMS, prior_strength=20.0, moderated="own-only"),
        "groups": [{"id": g, "members": 1000} for g in range(3)],
        "cells": [],
        "scored": list(range(total)),
        "markers": [],
        "neighbours": {"ids": list(range(n)), "rows": []},
        "moderated_out": [c for c in range(total) if c % 1009 == 0],
    }
    for c in range(total):
        for g in range(3):
            seen = 1 + (c * 7 + g * 13) % 50
            case["cells"].append([g, c, seen // 2, seen - seen // 2, 0])
    for j in range(n):
        case["neighbours"]["rows"].append([[(j + r) % n, RANK_K10[r - 1]] for r in range(1, 11)])
    for m in range(spec["markers"]):
        group = None if m % 11 == 0 else m % 3
        U = 1 + (m * 17) % 60
        V = U + 20 + (m * 31) % 400
        ln = min(1 + m % 5, U)
        marks = sorted({(m * 7919 + i * 104729) % total for i in range(ln)})
        case["markers"].append({"group": group, "votes_cast": V, "marks_used": U, "marks": marks})
    full = reference(case)
    sample = sorted({(i * 4001) % total for i in range(60)} | {mk for mm in case["markers"][:8] for mk in mm["marks"]})
    lifted = dict((j, m) for j, m in full["lifted"])
    return {
        "name": "F7",
        "what": "a constructed large case by formula: 40,000 comments, k = 10, three groups, own-only",
        "formula": spec,
        "params": case["params"],
        "expected_sample": [[j, lifted[j]] for j in sample],
    }


def main():
    outdir = sys.argv[1]
    for name, case in cases().items():
        if "formula" not in case:
            case["expected"] = reference(case)
        with open(f"{outdir}/{name}", "w") as fh:
            json.dump(case, fh, indent=1, sort_keys=True)
            fh.write("\n")


if __name__ == "__main__":
    main()
