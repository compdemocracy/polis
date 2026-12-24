#!/usr/bin/env python3
"""Python's own bytes and bits for what the Rust document writer and
participant_info are compared with in tests/python_bytes.rs and
tests/stored_fields_witness.rs. Four recordings, one per flag:

  --float-repr       float-repr.json: json.dumps(x) (which writes repr(x))
                     for chosen and generated floats: ties between two
                     equally near shortest strings, subnormals, the largest
                     and smallest exponents, every power of two, the bounds
                     of the positional form, negative zero, and generated
                     bit patterns and count ratios.
  --vote-stats-tie   vote-stats-tie.json: the engine's _compute_vote_stats on
                     one comment with 65,537 agrees and 65,535 disagrees
                     (agree_ratio 65,537 / 131,072, exactly halfway between
                     two 16-digit strings); the SHA-256 and length of
                     json.dumps of the whole vote_stats, and the text of the
                     comment's entry.
  --participant-info participant-info-wide.json: the engine's
                     _compute_participant_info_optimized on generated
                     conversations wider than NumPy's 8,192-value reduction
                     block, and on 20 participants by 461 comments, under
                     threadpoolctl's limit of one BLAS thread (and, for the
                     last, also twelve): every correlation by its bits.
  --field-bytes DIR  field-bytes.json: for every update of every recording
                     in DIR (../document), the SHA-256 and length of
                     json.dumps of its vote_stats, proj and participant_info
                     (the bytes those fields have inside the stored
                     document, which json.dumps writes field by field).

The generated conversations: n participants, k comments and a shift s,
every participant votes on every comment; participant i agrees with comment
j when (37 * j + s * i) % 101 < 43, for i < n // 2, and disagrees otherwise;
the others the opposite. Two groups: id 0 the first n // 2 participants, id 1 the rest. In
the engine's matrix agree is 1.0 and disagree -1.0 (its _compute_vote_stats
counts abs(v - 1) < 0.001 as agree). No vote is read from or written to any
database; nothing is written but --out.

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python -I make_python_bytes.py \
      --delphi <tree>/delphi (--float-repr | --vote-stats-tie |
      --participant-info | --field-bytes <dir>) --out <file.json>
"""
import argparse
import decimal
import hashlib
import json
import math
import pathlib
import platform
import random
import struct
import sys


def hexbits(x):
    return '%016x' % struct.unpack('<Q', struct.pack('<d', float(x)))[0]


def from_hex(h):
    return struct.unpack('<d', struct.pack('<Q', int(h, 16)))[0]


def digest(text):
    raw = text.encode()
    return {"sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}


def is_tie(x):
    """The exact value lies halfway between the two strings of repr's length."""
    r = repr(abs(x)).split('e')[0].replace('.', '').lstrip('0')
    shortest = len(r.rstrip('0')) or 1
    exact = format(decimal.Decimal(abs(x)), 'f').replace('.', '').strip('0')
    return len(exact) == shortest + 1 and exact.endswith('5')


def float_repr():
    rng = random.Random(20261223)
    xs = [0.0, -0.0, 65537 / 131072, -(65537 / 131072), 5e-324, -5e-324,
          2.225073858507201e-308, 2.2250738585072014e-308, sys.float_info.max,
          -sys.float_info.max, 1e308, 1e300, 1e-300, 1e22, 1e23, 1e21,
          1e16, 1e16 - 2, 1e15, 999999999999999.9, 123456789012345678.0,
          1e-4, 9.999999999999999e-05, 0.00010000000000000002, 1e-5, 1.5e-5,
          0.1, 0.2, 0.3, 0.1 + 0.2, 1 / 3, 2 / 3, 0.5, 1.0, -1.0, 100.0,
          2.0 ** 53, 2.0 ** 53 + 2, 2.0 ** 63, 2.0 ** 64, math.pi, math.e,
          math.sqrt(2), 1.0000000000000002, 0.9999999999999999]
    xs += [math.ldexp(1.0, k) for k in range(-1074, 1024)]
    xs += [math.ldexp(float(m), -1074) for m in range(2, 200)]
    xs += [math.nextafter(2.225073858507201e-308, 0.0) * f for f in (1.0, 0.5, 0.25)]
    ties = []
    while len(ties) < 400:
        k = rng.randint(17, 64)
        x = rng.randrange(1, 2 ** k, 2) / 2 ** k
        if is_tie(x):
            ties.append(x)
    xs += ties
    for d in (131072, 262144, 524288, 1048576):
        xs += [a / d for a in rng.sample(range(1, d), 300)]
    xs += [rng.randrange(1, 200001) / rng.randrange(1, 200001) for _ in range(1500)]
    xs += [rng.random() for _ in range(1500)]
    n = 0
    while n < 4000:
        x = struct.unpack('<d', struct.pack('<Q', rng.getrandbits(64)))[0]
        if math.isfinite(x):
            xs.append(x)
            n += 1
    cases = []
    seen = set()
    for x in xs:
        h = hexbits(x)
        if h in seen:
            continue
        seen.add(h)
        text = json.dumps(x)
        assert text == repr(x) and float(text) == x
        cases.append([h, text])
    return {"ties": sum(1 for h, _ in cases if is_tie(from_hex(h))), "cases": cases}


def engine(delphi):
    sys.path.insert(0, str(pathlib.Path(delphi).resolve()))
    import logging
    logging.disable(logging.CRITICAL)
    from polismath.conversation.conversation import Conversation
    return Conversation


def vote_stats_tie(delphi):
    import numpy as np
    import pandas as pd
    Conversation = engine(delphi)
    agrees, n = 65537, 131072
    values = np.where(np.arange(n) < agrees, 1.0, -1.0).reshape(-1, 1)
    c = Conversation(4242)
    c.raw_rating_mat = c.rating_mat = pd.DataFrame(values)
    c._compute_vote_stats()
    text = json.dumps(c.vote_stats)
    entry = json.dumps(c.vote_stats['comment_stats'][0])
    assert '0.5000076293945312' in entry
    return {"participants": n, "agrees": agrees, "vote_stats": digest(text),
            "comment_0": entry}


def generated(n, k, shift):
    import numpy as np
    h = n // 2
    j = np.arange(k)
    v = np.vstack([np.where(((37 * j + shift * i) % 101 < 43) != (i >= h), 1.0, -1.0) for i in range(n)])
    groups = [dict(id=0, members=list(range(h))), dict(id=1, members=list(range(h, n)))]
    return v, groups


def participant_info(delphi):
    import numpy as np
    import pandas as pd
    from threadpoolctl import threadpool_limits, threadpool_info
    Conversation = engine(delphi)
    cases = []
    # 6 by 8,193 (shift 0) is the read's input; 14 by 16,385 and by 24,577
    # (shift 11) are the widths whose group means tell 8,192-value blocks from
    # one pairwise sum, from blocks of 4,096 and from blocks of 16,384.
    for n, k, shift, threads in [(6, 8193, 0, [1]), (14, 16385, 11, [1]), (14, 24577, 11, [1]),
                                 (20, 461, 0, [1, 12])]:
        v, groups = generated(n, k, shift)
        for t in threads:
            with threadpool_limits(limits=t, user_api='blas'):
                blas = [(i['internal_api'], i.get('version'), i.get('architecture'), i['num_threads'])
                        for i in threadpool_info() if i['user_api'] == 'blas']
                runs = []
                for _ in range(3):
                    c = Conversation(4242)
                    stats = c._compute_participant_info_optimized(pd.DataFrame(v), groups)['stats']
                    runs.append([[int(pid), int(gid), hexbits(r)]
                                 for pid, e in stats.items() for gid, r in e['group_correlations'].items()])
                assert runs[0] == runs[1] == runs[2], (n, k, t)
            cases.append({"participants": n, "comments": k, "shift": shift, "blas_threads": t, "blas": blas,
                          "correlations": runs[0]})
    return {"cases": cases}


def decode(x):
    if isinstance(x, list):
        return [decode(v) for v in x]
    if not isinstance(x, dict):
        return x
    if 'o' in x:
        return {k: decode(v) for k, v in x['o']}
    return from_hex(x['f'])


def field_bytes(folder):
    out = {}
    for f in sorted(pathlib.Path(folder).glob('*.json')):
        if f.stem == 'set-orders':
            continue
        for t in json.loads(f.read_bytes())['ticks']:
            doc = decode(t['document'])
            whole = json.dumps(doc).encode()
            assert len(whole) == t['encoded_bytes']
            assert hashlib.sha256(whole).hexdigest() == t['encoded_sha256']
            out['%s update %d' % (f.stem, t['tick'])] = {
                k: digest(json.dumps(doc[k])) for k in ('vote_stats', 'proj', 'participant_info') if k in doc}
    return {"updates": out}


def main():
    p = argparse.ArgumentParser()
    p.add_argument('--delphi')
    p.add_argument('--out', required=True)
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument('--float-repr', action='store_true')
    g.add_argument('--vote-stats-tie', action='store_true')
    g.add_argument('--participant-info', action='store_true')
    g.add_argument('--field-bytes')
    a = p.parse_args()
    if a.float_repr:
        body = float_repr()
    elif a.vote_stats_tie:
        body = vote_stats_tie(a.delphi)
    elif a.participant_info:
        body = participant_info(a.delphi)
    else:
        body = field_bytes(a.field_bytes)
    import numpy
    head = {"python": platform.python_version(), "machine": platform.machine(),
            "numpy": numpy.__version__}
    pathlib.Path(a.out).write_text(json.dumps({**head, **body}, indent=1) + "\n")


if __name__ == '__main__':
    main()
