"""Records the Python engine's comment projection and comment extremity
(`pca.comment-projection`, `pca.comment-extremity` of the document it writes)
on a public export, update by update, for tests/comment_geometry.rs.

Run with a checkout of delphi/ (the engine as it is, never changed) and a venv
of the versions delphi/requirements.lock pins, one BLAS thread:

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python -I make_comment_geometry.py \
    --delphi <delphi dir> --votes-csv <public export> --ticks N \
    [--moderation "2:19,5;3:19;4:"] [--values] --out <file.json>

The updates are cut as make_recorded_witness.py cuts them (votes in time
order, stable; N equal batches at floor(i * n / N); each update warm from the
one before; Conversation.update_votes, then update_moderation with the given
moderated-out list, then _compute_pca). After each update the engine's own
to_dict writes its document, which goes through the service's encoder
(json.dumps with convert_numpy_types) and back, as stored. Per update: the
matrix's column order (`cols`), the document's `tids`, an FNV-1a 64 digest
(little-endian u64 bit patterns, in order) of the engine's centre in column
order, of the document's comment projection (component 0's values, then
component 1's) and of its comment extremity; with --values also both as
IEEE-754 bit patterns. No vote is written anywhere.
"""
import argparse
import hashlib
import json
import platform
import struct
import sys


def bits(x):
    return struct.unpack('<Q', struct.pack('<d', float(x)))[0]


def fnv(values):
    h = 0xcbf29ce484222325
    for v in values:
        for byte in struct.pack('<Q', v):
            h = ((h ^ byte) * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return h


def parse_moderation(spec):
    out = {}
    for part in (spec or '').split(';'):
        if not part:
            continue
        tick, _, tids = part.partition(':')
        out[int(tick)] = [int(t) for t in tids.split(',') if t]
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--delphi', required=True)
    ap.add_argument('--votes-csv', required=True)
    ap.add_argument('--ticks', type=int, required=True)
    ap.add_argument('--moderation', default='')
    ap.add_argument('--values', action='store_true')
    ap.add_argument('--out', required=True)
    a = ap.parse_args()
    sys.path.insert(0, a.delphi)
    import numpy as np
    from polismath.replay.real_data import read_export_vote_rows
    from polismath.conversation.conversation import Conversation
    from polismath.utils.serialization import convert_numpy_types

    with open(a.votes_csv, 'rb') as fh:
        csv_sha = hashlib.sha256(fh.read()).hexdigest()
    rows = read_export_vote_rows(a.votes_csv)
    rows.sort(key=lambda r: r[0])
    votes = [{'pid': p, 'tid': t, 'vote': s, 'created': ts} for ts, p, t, s in rows]
    n = len(votes)
    cuts = [i * n // a.ticks for i in range(a.ticks + 1)]
    moderation = parse_moderation(a.moderation)
    conv = Conversation('witness', last_updated=1)
    ticks = []
    for i in range(a.ticks):
        batch = votes[cuts[i]:cuts[i + 1]]
        conv = conv.update_votes({'votes': batch, 'lastVoteTimestamp': batch[-1]['created']},
                                 recompute=False)
        conv = conv.update_moderation({'mod_out_tids': moderation.get(i + 1, [])}, recompute=False)
        conv._compute_pca(prev_pca=conv.pca)
        document = json.loads(json.dumps(conv.to_dict(), default=convert_numpy_types))
        pca = document['pca']
        projection = [[bits(v) for v in row] for row in pca['comment-projection']]
        extremity = [bits(v) for v in pca['comment-extremity']]
        tick = {'tick': i + 1, 'n_votes_so_far': cuts[i + 1],
                'mod_out_effective': sorted(int(t) for t in conv.mod_out_tids),
                'cols': [int(c) for c in conv.rating_mat.columns],
                'tids': [int(t) for t in document['tids']],
                'center_fnv': fnv([bits(v) for v in np.asarray(conv.pca['center'])]),
                'projection_fnv': fnv([v for row in projection for v in row]),
                'extremity_fnv': fnv(extremity)}
        if a.values:
            tick['projection'] = projection
            tick['extremity'] = extremity
        ticks.append(tick)
        print(f"tick {i + 1}: {conv.rating_mat.shape}", file=sys.stderr)
    doc = {'votes_csv_sha256': csv_sha, 'n_votes': n, 'ticks_requested': a.ticks,
           'moderation_spec': a.moderation, 'numpy': np.__version__,
           'python': sys.version.split()[0], 'machine': platform.machine(), 'ticks': ticks}
    with open(a.out, 'w') as fh:
        json.dump(doc, fh, separators=(',', ':'), sort_keys=True)


if __name__ == '__main__':
    main()
