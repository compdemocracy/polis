#!/usr/bin/env python3
"""The tallies recordings, for tests/tallies_witness.rs.

Runs the Python engine's OWN functions, unchanged, on ONE public export from
delphi/real_data, exactly as ../recorded/make_recorded_witness.py does on its
default path (votes in time order, a stable sort; cut into --ticks equal
batches at floor(i * n / N), or at the cumulative counts --cuts gives; each
update warm from the one before; per update, in the service's order:
Conversation.update_votes(recompute=False), update_moderation with the
moderation poll's list (recompute=False), _compute_pca, _compute_user_vote_counts,
_compute_clusters, _compute_repness). Then, per update, it records what the
engine's to_dict() writes for 'group-votes', 'group-aware-consensus',
'votes-base' and 'user-vote-counts', and the second copy of the group votes
the comment priorities read (Conversation._compute_group_votes()), each in
the engine's own key order, with the inputs that made them: the raw matrix's
rows and columns and an FNV-1a 64 digest of every raw cell's bits
(row-major, NaN for no vote), the moderated-out set the engine held, the base
clusters and the chosen group clusters (ids and members), and the groups
unfolded to participants.

Votes are read by the replay package's sign-aware reader (export convention:
agree = +1, taken verbatim); nothing is written anywhere but --out. Public
fixture data only. Every float is {"f64": its 16 hex digits of IEEE-754 bits,
"dec": its repr}; integers are integers.

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python -I make_tallies_witness.py \
      --delphi <tree>/delphi --votes-csv <votes.csv> (--ticks N | --cuts a,b,...) \
      [--moderation "2:5,19;3:19;4:"] [--companions] [--document]
      [--priorities [--meta "2:3,7;4:3"]] --out <file.json>

With --companions, each update records instead the two companion documents
the poller's writer derives (polismath/poller/math_writer.py, unchanged):
derive_bidtopid and derive_ptptstats, called as MathWriter.write_conv_updates
calls them (on the conversation after to_dict(), with to_dict()'s
user-vote-counts), with their inputs: the projections the engine held
(conv.proj, in its order), the base and chosen group clusters, the raw
matrix's rows, the moderated-out set and the user vote counts.

  python -I make_tallies_witness.py --delphi <tree>/delphi --generated-companions --out <file.json>

runs the same two functions on generated inputs (no export, no conversation:
the lightweight stand-in objects the writer's own tests use), for the cases
no public conversation reaches: more than eight groups (the Clojure hash-map
order), a member with no projection, a participant with no vote count, a
group whose centre is the global centre, empty inputs.

A cut may repeat the one before it, and the first may be 0: that update hands
update_votes no votes (the zero-vote conversation). --document also records,
per update, what the engine's document (to_dict, through the service's
encoder) holds of the empty contract's fields and of the fields beside them
('document'), and the contract's own digest
(polismath.empty_output.contract_sha256) once ('empty_contract_sha256').

With --priorities, each update also runs the engine's
_compute_comment_priorities where recompute runs it (after _compute_repness),
given the group votes the engine held before the update's steps, and records
it (record_priorities). Without it the output is byte for byte what it was.
"""
import argparse
import copy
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


def flt(x):
    f = float(x)
    return {'f64': '%016x' % bits(f), 'dec': repr(f)}


def parse_moderation(spec):
    out = {}
    if not spec:
        return out
    for part in spec.split(';'):
        tick, tids = part.split(':')
        out[int(tick)] = [int(t) for t in tids.split(',') if t != '']
    return out


def exact_int(x):
    """An integer the engine wrote, refused if it is not one."""
    if isinstance(x, bool) or not isinstance(x, int):
        raise TypeError(f'not an int: {type(x).__name__}')
    return x


def ads_list(votes):
    """{tid: {'A','D','S'}} as [[tid, A, D, S], ...] in the dict's order."""
    return [[int(t), exact_int(v['A']), exact_int(v['D']), exact_int(v['S'])]
            for t, v in votes.items()]


def group_votes_list(gv):
    """{gid: {'n-members', 'votes'}} as [[gid, n-members, votes], ...] in order."""
    return [[str(g), exact_int(e['n-members']), ads_list(e['votes'])] for g, e in gv.items()]


def record(conv, np):
    written = copy.deepcopy(conv).to_dict()
    priorities_copy = copy.deepcopy(conv)._compute_group_votes()
    raw = conv.raw_rating_mat
    cells = [bits(v) for v in np.asarray(raw.values, dtype=float).ravel()]
    for key in ('group-votes', 'group-aware-consensus', 'votes-base', 'user-vote-counts'):
        if not isinstance(written[key], dict):
            raise TypeError(f'{key} is not a dict')
    return {
        'raw': {'rows': [int(p) for p in raw.index], 'cols': [int(c) for c in raw.columns],
                'cells_fnv': fnv(cells)},
        'rating_rows': [int(p) for p in conv.rating_mat.index],
        'rating_cols': [int(c) for c in conv.rating_mat.columns],
        'mod_out_effective': sorted(int(t) for t in conv.mod_out_tids),
        'base_clusters': [{'id': int(c['id']), 'members': [int(m) for m in c['members']]}
                          for c in (conv.base_clusters or [])],
        'group_clusters': [{'id': int(c['id']), 'members': [int(m) for m in c['members']]}
                           for c in (conv.group_clusters or [])],
        'groups_unfolded': [{'id': int(g['id']), 'members': [int(m) for m in g['members']]}
                            for g in conv._unfolded_group_clusters()],
        'group_votes': group_votes_list(written['group-votes']),
        'group_votes_priorities': group_votes_list(priorities_copy),
        'group_aware_consensus': [[int(t), flt(v)] for t, v in written['group-aware-consensus'].items()],
        'votes_base': [[int(t), [exact_int(x) for x in e['A']], [exact_int(x) for x in e['D']],
                        [exact_int(x) for x in e['S']]] for t, e in written['votes-base'].items()],
        'user_vote_counts': [[int(p), exact_int(n)] for p, n in written['user-vote-counts'].items()],
    }


def flt_or_none(x):
    return None if x is None else flt(x)


def ptptstats_record(stats):
    """The columnar ptptstats, its keys in the engine's order, every float as
    its bits, n-votes an integer or None."""
    cols = stats['ptptstats']
    out = {'keys': list(cols.keys())}
    for key, values in cols.items():
        if key in ('pid', 'gid'):
            out[key] = [exact_int(int(v)) if not isinstance(v, int) else exact_int(v) for v in values]
        elif key == 'n-votes':
            out[key] = [None if v is None else exact_int(v) for v in values]
        else:
            out[key] = [flt(v) for v in values]
    return out


def record_companions(conv, np):
    from polismath.poller.math_writer import derive_bidtopid, derive_ptptstats
    c = copy.deepcopy(conv)
    data = c.to_dict()
    bid = derive_bidtopid(c, 0)
    stats = derive_ptptstats(c, 0, data.get('user-vote-counts', {}))
    counts = data.get('user-vote-counts', {})
    return {
        'raw_rows': [int(p) for p in conv.raw_rating_mat.index],
        'mod_out_effective': sorted(int(t) for t in conv.mod_out_tids),
        'proj': [[int(p), flt(xy[0]), flt(xy[1])] for p, xy in (c.proj or {}).items()],
        'base_clusters': [{'id': int(b['id']), 'members': [int(m) for m in b['members']]}
                          for b in (c.base_clusters or [])],
        'group_clusters': [{'id': int(g['id']), 'members': [int(m) for m in g['members']]}
                           for g in (c.group_clusters or [])],
        'user_vote_counts': [[int(p), exact_int(n)] for p, n in counts.items()],
        'user_vote_count_key_types': sorted({type(p).__name__ for p in counts}),
        'bidtopid': [[exact_int(m) for m in ms] for ms in bid['bidToPid']],
        'ptptstats': ptptstats_record(stats),
    }


def generated_companions(a):
    """derive_bidtopid and derive_ptptstats on generated stand-ins."""
    sys.path.insert(0, a.delphi)
    from types import SimpleNamespace
    import numpy as np
    from polismath.poller.math_writer import derive_bidtopid, derive_ptptstats
    from polismath.utils.clj_hash import clojure_hash_map_key_order
    rng = np.random.default_rng(0)

    def case(name, base, groups, proj_pids, counts, proj=None):
        if proj is None:
            proj = {p: rng.normal(size=2) for p in proj_pids}
        conv = SimpleNamespace(base_clusters=base, group_clusters=groups, proj=proj, last_updated=1)
        stats = derive_ptptstats(conv, 0, counts)
        return {
            'name': name,
            'proj': [[int(p), flt(xy[0]), flt(xy[1])] for p, xy in proj.items()],
            'base_clusters': base, 'group_clusters': groups,
            'user_vote_counts': [[p, n] for p, n in counts.items()],
            'group_order': clojure_hash_map_key_order([g['id'] for g in groups]) if len(groups) > 8 else None,
            'bidtopid': derive_bidtopid(conv, 0)['bidToPid'],
            'ptptstats': ptptstats_record(stats),
        }

    def one_base_per_group(ids, per=2, start=0):
        base, groups, pid = [], [], start
        for i, gid in enumerate(ids):
            members = list(range(pid, pid + per + (i % 2)))
            pid += len(members)
            base.append({'id': 100 + i, 'members': members})
            groups.append({'id': gid, 'members': [100 + i]})
        return base, groups, pid

    cases = []
    base, groups, n = one_base_per_group(list(range(9)))
    cases.append(case('nine groups, ids 0 to 8', base, groups, range(n), {p: p + 1 for p in range(n)}))
    ids = [3, 17, 32, 33, 100, 1024, 7, 8, 9, 41, 2, 65]
    base, groups, n = one_base_per_group(ids)
    cases.append(case('twelve groups, ids given out of order', base, groups, range(n), {p: 2 * p for p in range(n)}))
    ids = [40, 3, 17, 5, 22, 1, 9, 30]
    base, groups, n = one_base_per_group(ids)
    cases.append(case('eight groups, ids given out of order (insertion order)', base, groups, range(n),
                      {p: 3 for p in range(n)}))
    base = [{'id': 7, 'members': [5, 6, 7]}, {'id': 2, 'members': [0, 1, 2]},
            {'id': 4, 'members': [3, 4]}, {'id': 9, 'members': []}, {'id': 11, 'members': [20, 21]}]
    groups = [{'id': 0, 'members': [2, 4]}, {'id': 1, 'members': [7, 9]}, {'id': 2, 'members': [11]}]
    cases.append(case('a member with no projection, a group with none, a participant in no group, '
                      'a participant with no vote count, base clusters out of id order',
                      base, groups, [0, 1, 2, 3, 5, 6, 7, 30], {0: 4, 1: 5, 2: 6, 5: 7, 6: 8, 7: 9, 30: 1}))
    base = [{'id': 0, 'members': [0, 1, 2, 3]}]
    groups = [{'id': 0, 'members': [0]}]
    cases.append(case('one group of everyone: its centre is the global centre', base, groups,
                      [0, 1, 2, 3], {0: 1, 1: 2, 2: 3, 3: 4}))
    cases.append(case('one group of everyone, two members at one point', base, groups, [],
                      {}, proj={0: np.array([0.25, -0.5]), 1: np.array([0.25, -0.5]),
                                2: np.array([-0.125, 0.75]), 3: np.array([1.5, 2.0])}))
    cases.append(case('no groups', base, [], [0, 1, 2, 3], {0: 1}))
    cases.append(case('no projections', base, groups, [], {0: 1}))
    cases.append(case('nothing', [], [], [], {}))
    doc = {'python': sys.version.split()[0], 'numpy': np.__version__, 'machine': platform.machine(),
           'cases': cases}
    with open(a.out, 'w') as fh:
        json.dump(doc, fh, separators=(',', ':'), sort_keys=True)


# The document's fields the engine's empty contract names
# (delphi/polismath/empty_output.py), and the ones beside them a reader of a
# zero-vote document also meets.
DOCUMENT_FIELDS = ('n', 'n-cmts', 'tids', 'in-conv', 'consensus', 'group-aware-consensus',
                   'group-clusters', 'base-clusters', 'group-votes', 'user-vote-counts',
                   'votes-base', 'repness', 'lastVoteTimestamp', 'mod-in', 'mod-out')
PCA_FIELDS = ('center', 'comps', 'comment-projection', 'comment-extremity')


def record_document(conv):
    """What the engine's document holds of those fields, through the
    service's encoder (json.dumps with convert_numpy_types) and back, as
    plain JSON values, as the service stores them. A field the document
    does not write is recorded as absent."""
    from polismath.utils.serialization import convert_numpy_types
    written = json.loads(json.dumps(copy.deepcopy(conv).to_dict(), default=convert_numpy_types))
    out = {k: written[k] for k in DOCUMENT_FIELDS if k in written}
    pca = written.get('pca') or {}
    out['pca'] = {k: pca[k] for k in PCA_FIELDS if k in pca}
    out['absent'] = [k for k in DOCUMENT_FIELDS if k not in written] + \
        ['pca.' + k for k in PCA_FIELDS if k not in pca]
    return out


def record_priorities(conv, prev_gv, cm, np):
    """The comment priorities of one update (--priorities), with what made them.

    The engine's _compute_comment_priorities has run (after _compute_repness,
    as recompute runs it) with prev_gv, the group votes the engine held before
    this update's steps (recompute's prev_group_votes). Recorded: that
    previous copy, the extremity the function computes from the update's PCA
    (the engine's own pca_project_cmnts and compute_comment_extremity, in
    rating_mat's column order), the meta set, the priorities the engine wrote
    (in its dict order), and per comment the seen count S summed over the
    previous groups as the function sums it, Python's 2 ** (-S / 5), and the
    value the function squares (META_PRIORITY for a meta comment, else
    importance_metric(A, P, S, E) * (1 + 8 * 2 ** (-S / 5))), each checked
    here to square to the engine's priority with Python's ** and to equal
    priority_metric's.
    """
    cols = list(conv.rating_mat.columns)
    center = np.asarray(conv.pca.get('center'))
    comps = np.asarray(conv.pca.get('comps'))
    extremity = cm.compute_comment_extremity(cm.pca_project_cmnts(center, comps))
    written = conv.comment_priorities
    terms = []
    if written:
        if len(extremity) != len(cols):
            raise ValueError('priorities written with an extremity of another length')
        for tid, e in zip(cols, extremity):
            a = d = s = 0
            for g in prev_gv.values():
                v = g.get('votes', {}).get(tid, {'A': 0, 'D': 0, 'S': 0})
                a += v.get('A', 0)
                d += v.get('D', 0)
                s += v.get('S', 0)
            p = s - (a + d)
            e = float(e)
            is_meta = tid in conv.meta_tids
            two_pow = 2 ** (-s / 5)
            if is_meta:
                inner = cm.META_PRIORITY
            else:
                inner = cm.importance_metric(a, p, s, e) * (1 + 8 * two_pow)
            engine = written[int(tid)]
            if float(inner ** 2) != engine or float(cm.priority_metric(is_meta, a, p, s, e)) != engine:
                raise ValueError(f'comment {tid}: the recorded terms do not give the engine priority')
            terms.append([int(tid), exact_int(s), flt(two_pow), flt(inner)])
    return {
        'meta_tids': sorted(int(t) for t in conv.meta_tids),
        'priorities_prev_group_votes': group_votes_list(prev_gv),
        'priorities_extremity': [flt(e) for e in extremity],
        'comment_priorities': [[int(t), flt(v)] for t, v in written.items()],
        'priorities_terms': terms,
    }


def run(a):
    sys.path.insert(0, a.delphi)
    import contextlib
    import numpy as np
    import pandas
    import scipy
    import sklearn
    from polismath.replay.real_data import read_export_vote_rows
    from polismath.conversation.conversation import Conversation
    from polismath.conversation import conversation as cm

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
    moderation = parse_moderation(a.moderation)
    meta = parse_moderation(a.meta)
    conv = Conversation('witness', last_updated=1)
    ticks = []
    for i in range(len(cuts) - 1):
        batch = votes[cuts[i]:cuts[i + 1]]
        # A cut equal to the one before (or a first cut of 0) is an update
        # with no new votes: update_votes returns before reading the
        # timestamp, so 0 is passed.
        conv = conv.update_votes({'votes': batch,
                                  'lastVoteTimestamp': batch[-1]['created'] if batch else 0},
                                 recompute=False)
        given = moderation.get(i + 1, [])
        meta_given = meta.get(i + 1, [])
        conv = conv.update_moderation({'mod_out_tids': given, 'meta_tids': meta_given},
                                      recompute=False)
        # recompute's prev_group_votes: what the engine held before the steps.
        prev_gv = copy.deepcopy(getattr(conv, 'group_votes', {}))
        prev_pca = conv.pca
        prev_base = getattr(conv, 'base_clusters', []) or []
        prev_gc = getattr(conv, 'group_clusterings', {}) or {}
        prev_sm = getattr(conv, 'group_k_smoother', {}) or {}
        with contextlib.redirect_stdout(sys.stderr):
            conv._compute_pca(prev_pca=prev_pca)
            conv._compute_user_vote_counts()
            conv._compute_clusters(prev_base_clusters=prev_base,
                                   prev_group_clusterings=prev_gc,
                                   prev_group_k_smoother=prev_sm)
            conv._compute_repness()
            if a.priorities:
                conv._compute_comment_priorities(prev_group_votes=prev_gv)
            tick = {'tick': i + 1, 'n_votes_so_far': cuts[i + 1], 'moderation_given': given}
            tick.update(record_companions(conv, np) if a.companions else record(conv, np))
            if a.document:
                tick['document'] = record_document(conv)
            if a.priorities:
                tick['meta_given'] = meta_given
                tick.update(record_priorities(conv, prev_gv, cm, np))
        ticks.append(tick)
        print(f"update {i + 1}: votes {cuts[i + 1]} raw {conv.raw_rating_mat.shape} "
              f"groups {len(tick['group_clusters'])} mod_out {tick['mod_out_effective']}",
              file=sys.stderr)
    extra = {'meta_spec': a.meta or '', 'priorities': True} if a.priorities else {}
    doc = {'votes_csv_sha256': csv_sha, 'n_votes': n, 'cuts': cuts[1:],
           'moderation_spec': a.moderation or '', **extra, 'python': sys.version.split()[0],
           'numpy': np.__version__, 'pandas': pandas.__version__, 'scipy': scipy.__version__,
           'sklearn': sklearn.__version__, 'machine': platform.machine(), 'ticks': ticks}
    if a.document:
        from polismath.empty_output import contract_sha256
        doc['empty_contract_sha256'] = contract_sha256()
    with open(a.out, 'w') as fh:
        json.dump(doc, fh, separators=(',', ':'), sort_keys=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--delphi', required=True)
    ap.add_argument('--votes-csv')
    ap.add_argument('--ticks', type=int)
    ap.add_argument('--cuts')
    ap.add_argument('--moderation')
    ap.add_argument('--companions', action='store_true')
    ap.add_argument('--generated-companions', action='store_true')
    # A site-packages folder appended to the END of sys.path, so that the
    # writer module's database import (sqlalchemy, which the two derive
    # functions never call) resolves while every package the math uses still
    # comes from the pinned environment first.
    ap.add_argument('--extra-site')
    ap.add_argument('--document', action='store_true')
    ap.add_argument('--meta', help='meta comments given per update, as --moderation (with --priorities)')
    ap.add_argument('--priorities', action='store_true',
                    help='also run _compute_comment_priorities and record it (record_priorities)')
    ap.add_argument('--out', required=True)
    a = ap.parse_args()
    if a.extra_site:
        sys.path.append(a.extra_site)
    if a.generated_companions:
        generated_companions(a)
        return
    if not a.votes_csv:
        sys.exit('give --votes-csv')
    if bool(a.ticks) == bool(a.cuts):
        sys.exit('give exactly one of --ticks and --cuts')
    if a.meta and not a.priorities:
        sys.exit('--meta is given with --priorities')
    run(a)


if __name__ == '__main__':
    main()
