"""The reference for the crate's own exp, ln, 1 - e^(-x) and geometric mean
(src/basic_math.rs), computed in 60-digit decimal arithmetic, independent of
the Rust code and of any math library.

Every input and every expected value is written as the 16 hex digits of its
64-bit float, so nothing is lost in printing. Each expected value is the
exact value rounded once to the nearest double (float() of a Decimal rounds
correctly). Inputs are drawn from Python's own seeded generator and the
points named below. Run: python3 -I make_reference.py > reference.json
"""
import decimal
import json
import math
import random
import struct
import sys

decimal.getcontext().prec = 60
D = decimal.Decimal


def bits(x):
    return "%016x" % struct.unpack("<Q", struct.pack("<d", x))[0]


def exact(x):
    return D(x)  # a double is a finite binary fraction: exact in Decimal


def one_minus_exp_neg(x):
    # 1 - e^(-x) loses its digits to cancellation for small x at any fixed
    # precision, so below 1e-3 it is the alternating series x - x^2/2 + ...
    # summed until a term is below 10^-70 of the result.
    d = exact(x)
    if x >= 1e-3:
        return float(1 - (-d).exp())
    total, term, k = D(0), d, 1
    while term != 0 and abs(term) > abs(total) * D(10) ** -70:
        total += term
        k += 1
        term = -term * d / k
    return float(total)


def exp(x):
    return float(exact(x).exp())


def ln(y):
    return float(exact(y).ln())


def geomean(fs):
    s = sum(exact(f).ln() for f in fs)
    return float((s / len(fs)).exp())


rng = random.Random(20261128)
LN2 = float(D(2).ln())  # no math library anywhere in the inputs

tiers = [0.0, 5e-324, 2.0 ** -1074, 1e-300, 39.999999999999, 40.0]
tiers += [2.0 ** -k for k in range(1, 61)]
for k in range(0, 59):
    edge = (k + 0.5) * LN2
    lo = hi = edge
    tiers.append(edge)
    for _ in range(3):
        lo, hi = math.nextafter(lo, 0.0), math.nextafter(hi, math.inf)
        tiers += [lo, hi]
tiers += [rng.random() for _ in range(600)]
tiers += [5.0 * rng.random() for _ in range(600)]
tiers += [41.0 * rng.random() for _ in range(600)]

exps = [0.0, 1e-300, 1.0, 700.0] + [15.0 * rng.random() for _ in range(600)]
exps += [700.0 * rng.random() for _ in range(200)]

lns = [1.0, 2.0, 2.0 ** 0.5, 2000001.0] + [1.0 + 2.0 ** -k for k in range(1, 53)]
lns += [1.0 + rng.random() for _ in range(600)]
lns += [1.0 + 2.1e6 * rng.random() ** 6 for _ in range(600)]

means = []
for _ in range(500):
    g = rng.choice([2, 2, 3, 4, 5, 6, 8, 10, 30])
    top = rng.choice([1.5, 3.0, 101.0, 2000001.0])
    means.append([1.0 + (top - 1.0) * rng.random() ** 3 for _ in range(g)])
means.append([2000001.0] * 1000)
means.append([1.0] * 7)

out = {
    "format": "basic-math-1",
    "note": "inputs and expected values as the hex of their 64-bit floats; expected values from 60-digit decimal arithmetic, rounded once",
    "one_minus_exp_neg": [[bits(x), bits(one_minus_exp_neg(x))] for x in tiers],
    "exp": [[bits(x), bits(exp(x))] for x in exps],
    "ln": [[bits(y), bits(ln(y))] for y in lns],
    "geomean": [[[bits(f) for f in fs], bits(geomean(fs))] for fs in means],
}
json.dump(out, sys.stdout, separators=(",", ":"))
sys.stdout.write("\n")
