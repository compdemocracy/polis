#!/usr/bin/env python3
"""The whole math_main document as the Python poller stores it, per update,
for tests/document_witness.rs.

Runs the Python engine's OWN functions, unchanged, on ONE export (public
fixtures from delphi/real_data, or the generated CSVs of ../degenerate), in
the order the poller's cold path runs them (polismath/poller/service.py,
_load_or_init): a Conversation(zid, last_updated=1) floored to 0, then per
update update_votes (recompute=False) with the update's votes and the
watermark advance_watermark gives, update_moderation (recompute=False) when
the update has a moderation poll, and recompute(). Then the document exactly
as MathWriter.write_conv_updates makes it (polismath/poller/math_writer.py):
to_dict(), and for a conversation with no vote empty_contract_payloads; the
service's encoder (encode_math_blob, json.dumps with convert_numpy_types)
and json.loads back, the value the service sends to Postgres. A document
json.dumps cannot write without NaN or Infinity is recorded as refused, the
reason given (Postgres refuses NaN in jsonb, so the service's whole write
fails on one). The document is made from the conversation itself, not a copy,
as the writer makes it: a copy rebuilds the conversation's sets, and the
order a set of ids is written in can change with each rebuild.

Votes are read by the replay package's sign-aware reader (export convention:
agree = +1, taken verbatim); nothing is written anywhere but --out. The
conversation id is made up (ZID below).

Recorded form: the document with its key order kept: an object is
{"o": [[key, value], ...]} in the engine's order, an array is an array, a
float is {"f": its 16 hex digits of IEEE-754 bits}, integers, strings,
booleans and null as they are. Per update also: the moderation poll given
(null when update_moderation was not called), the SHA-256 and length of the
encoded bytes.

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python -I make_document_witness.py \
      --delphi <tree>/delphi --votes-csv <votes.csv> (--ticks N | --cuts a,b,...) \
      [--poll-every] [--mod-out "2:5,19;3:19"] [--mod-in "2:3"] [--meta "2:7"] --out <file.json>

An update is given a moderation poll when --poll-every is given or any of the
three specs names it; a poll's lists are the specs' entries for it (empty
when not named), in the order written.

  python -I make_document_witness.py --delphi <tree>/delphi --set-orders --out <file.json>

records instead list(set(xs)) and list(copy.deepcopy(set(xs))) for
generated lists of comment ids: the order the engine's to_dict writes a set
of ids in (its moderation lists are sets).
"""
import argparse
import copy
import hashlib
import json
import platform
import random
import struct
import sys

ZID = 4242


def bits(x):
    return struct.unpack('<Q', struct.pack('<d', float(x)))[0]


def ordered(v):
    if v is None or isinstance(v, (bool, str)):
        return v
    if isinstance(v, int):
        return v
    if isinstance(v, float):
        return {'f': '%016x' % bits(v)}
    if isinstance(v, list):
        return [ordered(x) for x in v]
    if isinstance(v, dict):
        return {'o': [[k, ordered(x)] for k, x in v.items()]}
    raise TypeError(f'not a JSON value: {type(v).__name__}')


def parse_spec(spec):
    out = {}
    if not spec:
        return out
    for part in spec.split(';'):
        tick, tids = part.split(':')
        out[int(tick)] = [int(t) for t in tids.split(',') if t != '']
    return out


def stored_document(conv, np):
    """What MathWriter.write_conv_updates sends to Postgres for this
    conversation: (value, encoded bytes) or (None, refusal)."""
    from polismath.database.postgres import encode_math_blob
    from polismath.poller.math_writer import empty_contract_payloads
    from polismath.utils.serialization import convert_numpy_types
    # On the conversation itself, as the writer calls it: a copy would
    # rebuild its sets, which can change the order they are written in.
    data = conv.to_dict()
    if getattr(conv, 'raw_rating_mat', None) is not None and conv.raw_rating_mat.empty:
        data, _, _ = empty_contract_payloads(conv, ZID, data)
    try:
        json.dumps(data, default=convert_numpy_types, allow_nan=False)
    except ValueError as e:
        return None, f'refused: {e}'
    encoded = encode_math_blob(data)
    return json.loads(encoded), encoded


def run(a):
    sys.path.insert(0, a.delphi)
    import contextlib
    import numpy as np
    import pandas
    import scipy
    import sklearn
    from polismath.conversation.conversation import Conversation
    from polismath.poller.service import advance_watermark
    from polismath.replay.real_data import read_export_vote_rows

    with open(a.votes_csv, 'rb') as fh:
        csv_sha = hashlib.sha256(fh.read()).hexdigest()
    rows = read_export_vote_rows(a.votes_csv)
    rows.sort(key=lambda r: r[0])
    votes = [{'pid': p, 'tid': t, 'vote': s, 'created': ts} for ts, p, t, s in rows]
    n = len(votes)
    if a.cuts:
        cuts = [0] + [int(x) for x in a.cuts.split(',')]
    else:
        cuts = [i * n // a.ticks for i in range(a.ticks + 1)]
    mod_out, mod_in, meta = parse_spec(a.mod_out), parse_spec(a.mod_in), parse_spec(a.meta)
    # The poller's cold start (service.py, _load_or_init).
    conv = Conversation(ZID, last_updated=1)
    conv.last_updated = 0
    ticks = []
    for i in range(len(cuts) - 1):
        u = i + 1
        batch = votes[cuts[i]:cuts[i + 1]]
        with contextlib.redirect_stdout(sys.stderr):
            if batch:
                last_ts = advance_watermark(conv.last_updated, (v['created'] for v in batch))
                conv = conv.update_votes({'votes': batch, 'lastVoteTimestamp': last_ts},
                                         recompute=False)
            poll = None
            if a.poll_every or u in mod_out or u in mod_in or u in meta:
                poll = {'mod_out_tids': mod_out.get(u, []), 'mod_in_tids': mod_in.get(u, []),
                        'meta_tids': meta.get(u, []), 'mod_out_ptpts': []}
                conv = conv.update_moderation(poll, recompute=False)
            conv = conv.recompute()
            value, encoded = stored_document(conv, np)
        tick = {'tick': u, 'n_votes_so_far': cuts[i + 1], 'poll': poll}
        if value is None:
            tick['refused'] = encoded
        else:
            raw = encoded.encode()
            tick['document'] = ordered(value)
            tick['encoded_sha256'] = hashlib.sha256(raw).hexdigest()
            tick['encoded_bytes'] = len(raw)
        ticks.append(tick)
        print(f'update {u}: votes {cuts[i + 1]} raw {conv.raw_rating_mat.shape} '
              f'bytes {tick.get("encoded_bytes")}', file=sys.stderr)
    doc = {'votes_csv_sha256': csv_sha, 'n_votes': n, 'cuts': cuts[1:], 'zid': ZID,
           'poll_every': bool(a.poll_every), 'mod_out_spec': a.mod_out or '',
           'mod_in_spec': a.mod_in or '', 'meta_spec': a.meta or '',
           'python': sys.version.split()[0], 'numpy': np.__version__,
           'pandas': pandas.__version__, 'scipy': scipy.__version__,
           'sklearn': sklearn.__version__, 'machine': platform.machine(), 'ticks': ticks}
    with open(a.out, 'w') as fh:
        json.dump(doc, fh, separators=(',', ':'))


def set_orders(a):
    """list(set(xs)) and list(deepcopy(set(xs))) for generated id lists."""
    rng = random.Random(424242)
    cases = []
    def add(name, xs):
        s = set(xs)
        cases.append({'name': name, 'inserted': list(xs), 'iterated': list(s),
                      'after_deepcopy': list(copy.deepcopy(s))})
    add('empty', [])
    add('two that share a slot of eight', [5, 13])
    add('the same two inserted the other way', [13, 5])
    add('19 and 5 ascending', [5, 19])
    add('19 and 5 as given', [19, 5])
    add('0 to 9 ascending (a resize)', list(range(10)))
    for size in (3, 5, 6, 12, 40, 200, 1000):
        xs = sorted(rng.sample(range(0, 5 * size + 7), size))
        add(f'{size} ids ascending', xs)
        ys = list(xs)
        rng.shuffle(ys)
        add(f'{size} ids shuffled', ys)
    add('multiples of 8 ascending', [8 * k for k in range(30)])
    add('multiples of 64 ascending', [64 * k for k in range(70)])
    add('large ids', sorted(rng.sample(range(10 ** 6, 10 ** 6 + 10 ** 5), 25)))
    with open(a.out, 'w') as fh:
        json.dump({'python': sys.version.split()[0], 'machine': platform.machine(),
                   'cases': cases}, fh, separators=(',', ':'))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--delphi', required=True)
    ap.add_argument('--votes-csv')
    ap.add_argument('--ticks', type=int)
    ap.add_argument('--cuts')
    ap.add_argument('--poll-every', action='store_true')
    ap.add_argument('--mod-out')
    ap.add_argument('--mod-in')
    ap.add_argument('--meta')
    ap.add_argument('--set-orders', action='store_true')
    ap.add_argument('--out', required=True)
    a = ap.parse_args()
    if a.set_orders:
        set_orders(a)
        return
    if not a.votes_csv:
        sys.exit('give --votes-csv')
    if bool(a.ticks) == bool(a.cuts):
        sys.exit('give exactly one of --ticks and --cuts')
    run(a)


if __name__ == '__main__':
    main()
