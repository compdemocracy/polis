"""Writes the neighbour-list fixtures from the definition alone.

Independent of the Rust code: pure Python, whose floats are IEEE f64, so the
reference is computed exactly as the definition reads. Each vector is
renormalised in f64 (squares summed in index order, then sqrt), every pair is
scored in f64 (products summed in index order), each row is sorted by
similarity descending then id ascending, and the first k are kept. The rank
kernel's weights are exp(-r / 10) rounded to f32; the script checks them
against the bit patterns the library embeds.

The vectors come from SplitMix64, the same generator the Rust tests use; no
real comment data. Run with `python3 -I make_neighbours.py` in this folder;
it rewrites the four JSON files beside it.
"""

import json
import math
import os
import struct

MASK = (1 << 64) - 1
KERNEL_BITS = [0x3F67A36D, 0x3F519857, 0x3F3DA643, 0x3F2B9A18, 0x3F1B4598,
               0x3F0C7EEB, 0x3EFE406E, 0x3EE60E72, 0x3ED029E6, 0x3EBC5AB2]


def f32_bits(x):
    return struct.unpack("<I", struct.pack("<f", x))[0]


class Mix:
    def __init__(self, seed):
        self.state = seed & MASK

    def next(self):
        self.state = (self.state + 0x9E3779B97F4A7C15) & MASK
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        return z ^ (z >> 31)

    def raw(self):
        """A 24-bit signed integer in [-2^23, 2^23)."""
        return (self.next() >> 40) - (1 << 23)


def generate(seed, n, dims, row_factor, copies, zeros):
    g = Mix(seed)
    v = []
    for r in range(n):
        fac = row_factor[r % len(row_factor)]
        row = []
        for _ in range(dims):
            i = g.raw()
            if fac == 1:
                row.append(i / float(1 << 23))
            else:
                row.append(((i >> 11) * fac) / float(1 << 12))
        v.append(row)
    for dst, src in copies:
        v[dst] = list(v[src])
    for z in zeros:
        v[z] = [0.0] * dims
    return v


def build(ids, v, k):
    kept, units, zero = [], [], 0
    for tid, row in zip(ids, v):
        s = 0.0
        for x in row:
            s += x * x
        if s == 0.0:
            zero += 1
            continue
        norm = math.sqrt(s)
        kept.append(tid)
        units.append([x / norm for x in row])
    m = len(kept)
    offsets, targets, weights, sims = [0], [], [], []
    for a in range(m):
        scored = []
        for b in range(m):
            if b == a:
                continue
            s = 0.0
            for x, y in zip(units[a], units[b]):
                s += x * y
            scored.append((-s, b, s))
        scored.sort()
        for r, (_, b, s) in enumerate(scored[:k]):
            targets.append(b)
            weights.append(KERNEL_BITS[r])
            sims.append(s)
        offsets.append(len(targets))
    return {"ids": kept, "offsets": offsets, "targets": targets,
            "weight_bits": weights, "refused_zero_norm": zero,
            "similarities": sims}


CASES = [
    ("random-40", 101, 40, 384, 10, [1], [], [], lambda i: 2 * i + 5),
    ("duplicates-30", 202, 30, 384, 10, [1], [[4, 1], [9, 1], [17, 1], [20, 6]], [],
     lambda i: 7 * i + 1),
    ("scaled-40", 303, 40, 384, 10, [1, 7, 1000, 3], [], [11], lambda i: 3 * i + 2),
    ("small-6", 404, 6, 384, 10, [1], [], [2], lambda i: i + 100),
]


def main():
    for r, bits in enumerate(KERNEL_BITS, start=1):
        assert f32_bits(math.exp(-r / 10.0)) == bits, r
    here = os.path.dirname(os.path.abspath(__file__))
    for name, seed, n, dims, k, factor, copies, zeros, idf in CASES:
        ids = [idf(i) for i in range(n)]
        v = generate(seed, n, dims, factor, copies, zeros)
        doc = {
            "about": "neighbour lists from the definition; vectors from SplitMix64; "
                     "written by make_neighbours.py",
            "seed": seed, "n": n, "dims": dims, "k": k, "row_factor": factor,
            "copies": copies, "zeros": zeros, "ids": ids,
            "check_values": [x for row in v[:1] for x in row[:8]],
            "expected": build(ids, v, k),
        }
        with open(os.path.join(here, name + ".json"), "w") as f:
            json.dump(doc, f, indent=None, separators=(",", ":"))
            f.write("\n")


if __name__ == "__main__":
    main()
