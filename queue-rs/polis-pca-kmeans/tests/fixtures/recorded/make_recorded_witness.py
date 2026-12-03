#!/usr/bin/env python3
"""Recorded witnesses for the Rust math crate's own tests.

Runs the Python engine's OWN functions (Conversation.update_votes,
update_moderation, _compute_pca, _compute_user_vote_counts, _compute_clusters,
calculate_silhouette_sklearn) on ONE public export from delphi/real_data,
split in time order into --ticks equal batches (floor cuts, as
make_kmeans_witness.py), each update warm from the one before, in the service's
order: update_votes(recompute=False), then update_moderation(poll result,
recompute=False), then the computations.

Per-step state is recorded WITHOUT changing the engine: the module attribute
legacy_kmeans.cluster_step (looked up by legacy_kmeans.kmeans at each call) and
conversation.legacy_kmeans (the name _compute_clusters calls) are wrapped by
functions that call the originals unchanged and copy what goes in and out.
For each k-means call: level (base or group), k and the row names (the rows
themselves are the projections of those participants at the base level and the
base clusters' centres at the group level, both already in the update's
record); for each Lloyd step: the clusters going in (id, centre), the
assignment coming out (cluster id per row; the next step's clusters going in,
or the call's result, give the centres coming out), and the two rows whose two nearest
centres are closest together, with both distances as the engine computed them
(_euclidean_col, its own BLAS arithmetic).

Every float is its IEEE-754 bit pattern (an unsigned 64-bit integer).

Moderation (--moderation "2:5,12;3:5;4:"): before the computations of update
2 the poll returns mod_out_tids [5, 12]; update 3 [5]; update 4 [] (and every
other update []). This is what the service passes to update_moderation. The
set the engine then actually holds is recorded as mod_out_effective.

Votes are read by the replay package's sign-aware reader (export: agree = +1,
taken verbatim); no vote is written anywhere. Public fixture data only.

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 python -I make_recorded_witness.py \
      --delphi <tree>/delphi --votes-csv <votes.csv> --ticks N \
      [--moderation SPEC] [--steps] --out <file.json>
  ... --scan 2,3,...  : print the smoother per update for each tick count; no file.
  ... --repness : also record, per update, the engine's representativeness
      and consensus (Conversation._compute_repness, then to_dict()'s
      'repness', 'consensus' and 'repness_full'), every float as
      {"f64": hex of its IEEE-754 bits, "dec": repr}; the consensus
      candidates (the engine's consensus_stats_df, in the order conv_repness
      gives it) with their exact ties; and any line the engine printed.
  ... --cuts 585,1171,... : explicit cumulative vote counts in place of --ticks.
  ... --order production : replay each update's votes as the production
      service hands them to update_votes. The cuts stay the time cuts above;
      each update's batch is then sorted by (tid, pid, created), stably, as
      the service's vote read orders its rows (delphi/polismath/database/
      postgres.py, _vote_rows: ORDER BY zid, tid, pid, created), and its
      lastVoteTimestamp is the batch's largest created (once the batch is
      sorted its last vote is no longer the latest). Each update also
      records the engine's row and column order (raw_rating_mat's index and
      columns) as 'rows' and 'cols', and the file records "order":
      "production". --order time (the default) is the replay every file
      recorded before this option was added used, unchanged.
  ... --restart-at R : with --order production, the production service's
      restart before update R (delphi/polismath/poller/service.py, load-or-
      init): the document the engine wrote at update R - 1 goes through the
      service's own encoding (database/postgres.py, encode_math_blob:
      json.dumps with utils/serialization.py's convert_numpy_types) and
      back, Conversation.from_dict restores it, and update R is the whole
      history up to its cut in (tid, pid, created) order, as the service's
      full-history read gives it (postgres.py, poll_votes(zid, None)). The
      engine's warm state that from_dict does not restore (the per-k group
      clusterings, the smoother, the in-conversation set and the row order)
      starts again from what that read rebuilds. The moderation applied at
      update R is the whole state, as the service's reload reads it: the
      set the latest non-empty --moderation entry up to R gives. Every
      update also records 'document': the fields of the document the engine writes (to_dict,
      through the same encoder) that the math steps' capture reads, as
      plain JSON numbers, exactly as the service stores them; the file
      records "restart_at": R.
  ... --documents : with --order production (and --restart-at R, when given),
      record per update only 'document': what the engine's document holds of
      every field the math steps' capture reads, the representativeness and
      the consensus included (Conversation._compute_repness runs after the
      clusters, as the service's recompute does, then to_dict through the
      service's encoder), as plain JSON numbers; 'pca' as its 'center' and
      'comps' only, as the capture reads it. Beside it 'tick',
      'n_votes_so_far' and 'restarted'. The file records "documents": true.
  ... --pca-only --out <file.json> : per update only the PCA (center, comps,
      components in full, digests of the centre and projections, start vectors,
      row and column order), for the ordered-arithmetic comparison (run on the
      ordered engine tree, delphi/polismath at 2e834d024).
"""
import argparse
import contextlib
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


def hexbits(x):
    return '%016x' % bits(x)


def val(x, np):
    """A value with every float as its exact bits and its repr."""
    if x is None or isinstance(x, (bool, str)):
        return x
    if isinstance(x, np.bool_):
        return bool(x)
    if isinstance(x, (int, np.integer)):
        return int(x)
    if isinstance(x, (float, np.floating)):
        f = float(x)
        return {'f64': hexbits(f), 'dec': repr(f)}
    if isinstance(x, dict):
        return {str(k): val(v, np) for k, v in x.items()}
    if isinstance(x, (list, tuple)):
        return [val(v, np) for v in x]
    raise TypeError(f'cannot record {type(x).__name__}')


def consensus_candidates(conv, np, rep):
    """The rows consensus selects from, as conv_repness orders them, with the
    exact ties among the qualifying rows. Uses the engine's own functions."""
    cons = rep.consensus_stats_df(conv.rating_mat, mod_out=conv.mod_out_tids)
    out = {}
    if cons.empty:
        return {'agree': None, 'disagree': None}
    known = set(cons.index)
    ordered = [t for t in conv.tid_arrival_order if t in known]
    ordered_set = set(ordered)
    ordered += [t for t in cons.index if t not in ordered_set]
    cons = cons.reindex(ordered)
    for side, p, t, metric in (('agree', 'pa', 'pat', 'am'), ('disagree', 'pd', 'pdt', 'dm')):
        m = cons[p] * cons[t]
        keep = (cons[p] > 0.5) & (cons[t] > rep.Z_90)
        rows = [(int(tid), float(m[tid])) for tid in cons.index[keep.values]]
        by_value = {}
        for tid, v in rows:
            by_value.setdefault(bits(v), []).append(tid)
        ranked = sorted(rows, key=lambda r: -r[1])  # stable: ties in row order
        kept = [tid for tid, _ in ranked[:5]]
        ties = [{'tids': tids, 'metric': {'f64': '%016x' % b, 'dec': repr(struct.unpack('<d', struct.pack('<Q', b))[0])},
                 'touches_kept': any(tid in kept for tid in tids),
                 'straddles_cap': any(tid in kept for tid in tids) and not all(tid in kept for tid in tids)}
                for b, tids in by_value.items() if len(tids) > 1]
        out[side] = {'n_qualifying': len(rows),
                     'shape': 'five-or-fewer' if len(rows) <= 5 else 'more-than-five',
                     'rows': [[tid, {'f64': hexbits(v), 'dec': repr(v)}] for tid, v in rows],
                     'ties': ties}
    return out


def record_repness(conv, np, rep):
    import contextlib
    import io
    printed = io.StringIO()
    with contextlib.redirect_stdout(printed):
        conv._compute_repness()
        d = conv.to_dict()
    mat = conv.rating_mat
    cells = [bits(v) for v in np.asarray(mat.values, dtype=float).ravel()]
    r = conv.repness or {}
    return {
        'tid_arrival_order': [int(t) for t in conv.tid_arrival_order],
        'matrix': {'rows': [int(p) for p in mat.index], 'cols': [int(c) for c in mat.columns],
                   'cells_fnv': fnv(cells)},
        'groups_unfolded': [{'id': int(g['id']), 'members': [int(m) for m in g['members']]}
                            for g in conv._unfolded_group_clusters()],
        'mod_out': sorted(int(t) for t in conv.mod_out_tids),
        # Consensus is evaluated only when the per-comment statistics exist:
        # absent on the "votes but no groups" path, empty on the "groups but no
        # clustered vote" path (conv_repness returns its empty result there).
        'consensus_evaluated': bool(r.get('comment_repness')),
        'printed': printed.getvalue().splitlines(),
        'group_order': [str(g) for g in (r.get('group_repness') or {}).keys()],
        'served': {'repness': val(d.get('repness'), np),
                   'consensus': val(d.get('consensus'), np),
                   'repness_full': val(d.get('repness_full'), np)},
        'consensus_candidates': consensus_candidates(conv, np, rep),
    }


def check_candidates(rec):
    """Whether the served consensus equals the rule the port implements:
    descending by the metric, exact ties in row order, the first five."""
    cc = rec['consensus_candidates']
    served = rec['served']['consensus'] or {}
    for side in ('agree', 'disagree'):
        if cc.get(side) is None:
            continue
        rows = sorted(cc[side]['rows'], key=lambda r: -float(r[1]['dec']))
        kept = [tid for tid, _ in rows[:5]]
        got = [e['tid'] for e in served.get(side, [])]
        cc[side]['kept_by_rule'] = kept
        cc[side]['served_matches_rule'] = (kept == got) if rec['consensus_evaluated'] else None


def clusters(cs):
    return [{'id': int(c['id']), 'members': [int(m) for m in c['members']],
             'center': [bits(v) for v in c['center']]} for c in cs]


# The fields of the engine's document the math steps' capture reads
# (queue-rs/src/math/capture.rs, FIELDS) that a seed and the row order use.
DOCUMENT_FIELDS = ('tids', 'in-conv', 'pca', 'base-clusters', 'group-clusters',
                   'mod-out', 'meta-tids')
# With --documents, every field the capture reads.
CAPTURE_FIELDS = DOCUMENT_FIELDS + ('repness', 'consensus')


def served_document(conv, encode):
    """The document the service writes for this state (to_dict through the
    service's encoder), read back as the database gives it."""
    return json.loads(encode(copy.deepcopy(conv).to_dict()))


def parse_moderation(spec):
    out = {}
    if not spec:
        return out
    for part in spec.split(';'):
        tick, tids = part.split(':')
        out[int(tick)] = [int(t) for t in tids.split(',') if t != '']
    return out


class StepRecorder:
    """Wraps the engine's k-means and Lloyd step; calls them unchanged."""

    def __init__(self, lk, conv_mod, np):
        self.calls = []
        self.np = np
        self.lk = lk
        orig_step = lk.cluster_step
        orig_kmeans = conv_mod.legacy_kmeans

        def kmeans_wrapper(data, k, last_clusters=None, weights=None, max_iters=lk.DEFAULT_MAX_ITERS):
            self.calls.append({'level': 'base' if weights is None else 'group', 'k': int(k),
                               'names': [int(n) for n in data.row_names],
                               'steps': []})
            return orig_kmeans(data, k, last_clusters=last_clusters, weights=weights, max_iters=max_iters)

        def step_wrapper(data, cs, weights=None):
            out = orig_step(data, cs, weights)
            if self.calls:
                self.calls[-1]['steps'].append(self.describe(data, cs, out))
            return out

        lk.cluster_step = step_wrapper
        conv_mod.legacy_kmeans = kmeans_wrapper

    def describe(self, data, cs, out):
        np, lk = self.np, self.lk
        m = data.matrix
        where = {}
        for c in out:
            for name in c['members']:
                where[name] = int(c['id'])
        step = {'in': [[int(c['id'])] + [bits(v) for v in c['center']] for c in cs],
                'assign': [where.get(n) for n in data.row_names],
                'closest': []}
        if len(cs) >= 2 and m.shape[0] > 0:
            norms = lk._row_norms(m)
            d = np.stack([lk._euclidean_col(m, np.asarray(c['center'], dtype=float), norms) for c in cs])
            gaps = []
            for r in range(m.shape[0]):
                order = np.argsort(d[:, r], kind='stable')
                i, j = int(order[0]), int(order[1])
                gaps.append((float(d[j, r] - d[i, r]), r, i, j))
            gaps.sort()
            for gap, r, i, j in gaps[:2]:
                step['closest'].append({'row': r, 'ids': [int(cs[i]['id']), int(cs[j]['id'])],
                                        'dist': [bits(d[i, r]), bits(d[j, r])]})
        return step


def run(a):
    sys.path.insert(0, a.delphi)
    import numpy as np
    import sklearn
    from polismath.replay.real_data import read_export_vote_rows
    import polismath.conversation.conversation as conv_mod
    import polismath.pca_kmeans_rep.legacy_kmeans as lk
    from polismath.conversation.conversation import Conversation, _labels_from_id_clusters
    from polismath.pca_kmeans_rep.clusters import calculate_silhouette_sklearn
    import polismath.pca_kmeans_rep.repness as rep
    import pandas
    if a.restart_at or a.documents:
        if a.order != 'production':
            sys.exit('--restart-at and --documents need --order production')
        # The service's encoder (database/postgres.py, encode_math_blob) is
        # json.dumps with this default; that module needs a database driver.
        from polismath.utils.serialization import convert_numpy_types

        def encode_math_blob(data):
            return json.dumps(data, default=convert_numpy_types)

    with open(a.votes_csv, 'rb') as fh:
        csv_sha = hashlib.sha256(fh.read()).hexdigest()
    rows = read_export_vote_rows(a.votes_csv)
    rows.sort(key=lambda r: r[0])
    votes = [{'pid': p, 'tid': t, 'vote': s, 'created': ts} for ts, p, t, s in rows]
    n = len(votes)
    explicit = [int(x) for x in a.cuts.split(',')] if a.cuts else None
    tick_counts = [int(x) for x in a.scan.split(',')] if a.scan else [len(explicit) if explicit else a.ticks]
    moderation = parse_moderation(a.moderation)
    recorder = StepRecorder(lk, conv_mod, np) if a.steps else None
    for ticks_n in tick_counts:
        cuts = [0] + explicit if explicit else [i * n // ticks_n for i in range(ticks_n + 1)]
        conv = Conversation('witness', last_updated=1)
        ticks = []
        chosen = []
        for i in range(ticks_n):
            batch = votes[cuts[i]:cuts[i + 1]]
            if a.order == 'production':
                batch = sorted(batch, key=lambda v: (v['tid'], v['pid'], v['created']))
                last = max(v['created'] for v in batch)
            else:
                last = batch[-1]['created']
            if a.restart_at and i + 1 == a.restart_at:
                # The service's load-or-init: restore the stored document,
                # then rebuild the matrix from the whole history.
                conv = Conversation.from_dict(served_document(conv, encode_math_blob))
                full = sorted(votes[:cuts[i + 1]], key=lambda v: (v['tid'], v['pid'], v['created']))
                conv = conv.update_votes({'votes': full,
                                          'lastVoteTimestamp': max(v['created'] for v in full)},
                                         recompute=False)
            else:
                conv = conv.update_votes({'votes': batch, 'lastVoteTimestamp': last},
                                         recompute=False)
            given = moderation.get(i + 1, [])
            if a.restart_at and i + 1 == a.restart_at:
                # The service's reload applies the whole moderation state
                # (postgres.py, poll_moderation(zid, None)), not one update's
                # poll: the set the latest non-empty poll up to this update
                # gave, as update_moderation keeps it.
                for j in range(1, i + 2):
                    if moderation.get(j):
                        given = moderation[j]
            conv = conv.update_moderation({'mod_out_tids': given}, recompute=False)
            prev_pca = conv.pca
            start = None
            if prev_pca is not None and prev_pca.get('comps') is not None:
                start = [[bits(v) for v in c] for c in np.asarray(prev_pca['comps'])]
            prev_base = getattr(conv, 'base_clusters', []) or []
            prev_gc = getattr(conv, 'group_clusterings', {}) or {}
            prev_sm = getattr(conv, 'group_k_smoother', {}) or {}
            carried = sorted(int(p) for p in (getattr(conv, 'in_conv', None) or set()))
            conv._compute_pca(prev_pca=prev_pca)
            tick = {'tick': i + 1, 'n_votes_so_far': cuts[i + 1],
                    'moderation_given': given,
                    'mod_out_effective': sorted(int(t) for t in conv.mod_out_tids),
                    'proj_pids': [int(p) for p in conv.proj.keys()],
                    'proj': [[bits(v) for v in conv.proj[p]] for p in conv.proj.keys()]}
            if a.pca_only:
                # Components in full (they are what is carried); the centre
                # and the projections by an FNV-1a 64 digest of their bit
                # patterns (little-endian u64s, in order), to keep it small.
                tick['cols'] = [int(c) for c in conv.rating_mat.columns]
                tick['comps'] = [[bits(v) for v in c] for c in np.asarray(conv.pca['comps'])]
                tick['center_fnv'] = fnv([bits(v) for v in np.asarray(conv.pca['center'])])
                tick['proj_fnv'] = fnv([bits(v) for p in conv.proj.keys() for v in conv.proj[p]])
                del tick['proj']
                ticks.append(tick)
                print(f"tick {i+1}: {conv.rating_mat.shape}", file=sys.stderr)
                continue
            vote_counts = conv._compute_user_vote_counts()
            if recorder:
                recorder.calls = []
            conv._compute_clusters(prev_base_clusters=prev_base,
                                   prev_group_clusterings=prev_gc,
                                   prev_group_k_smoother=prev_sm)
            base = conv.base_clusters
            base_ids = [c['id'] for c in base]
            centers = np.array([c['center'] for c in base], dtype=float)
            sil = {str(k): bits(calculate_silhouette_sklearn(centers, _labels_from_id_clusters(base_ids, gc)))
                   for k, gc in sorted(conv.group_clusterings.items())}
            sm = {k: (None if v is None else int(v)) for k, v in conv.group_k_smoother.items()}
            chosen.append(sm.get('smoothed_k'))
            tick.update({
                'vote_counts': [[int(p), int(c)] for p, c in vote_counts.items()],
                'n_comments': int(len(conv.raw_rating_mat.columns)),
                'carried_in_conv': carried,
                'in_conv': sorted(int(p) for p in conv.in_conv),
                'base_clusters': clusters(base),
                'group_clusterings': {str(k): clusters(v) for k, v in sorted(conv.group_clusterings.items())},
                'silhouettes': sil,
                'smoother': sm,
                'group_clusters': clusters(conv.group_clusters),
            })
            if a.order == 'production':
                tick['rows'] = [int(p) for p in conv.raw_rating_mat.index]
                tick['cols'] = [int(c) for c in conv.raw_rating_mat.columns]
            if a.restart_at:
                written = served_document(conv, encode_math_blob)
                tick['document'] = {k: written.get(k) for k in DOCUMENT_FIELDS}
                tick['restarted'] = i + 1 == a.restart_at
            if a.documents:
                with contextlib.redirect_stdout(sys.stderr):
                    conv._compute_repness()
                    written = served_document(conv, encode_math_blob)
                document = {k: written.get(k) for k in CAPTURE_FIELDS}
                document['pca'] = {k: written['pca'][k] for k in ('center', 'comps')}
                ticks.append({'tick': i + 1, 'n_votes_so_far': cuts[i + 1],
                              'restarted': bool(a.restart_at) and i + 1 == a.restart_at,
                              'document': document})
                print(f"tick {i+1}: smoother {sm}", file=sys.stderr)
                continue
            if recorder:
                tick['kmeans_calls'] = recorder.calls
            if a.repness:
                tick['repness'] = record_repness(conv, np, rep)
                check_candidates(tick['repness'])
            ticks.append(tick)
            print(f"ticks {ticks_n} update {i+1}: votes {cuts[i+1]} proj {len(conv.proj)} "
                  f"base {len(base)} mod_out {tick['mod_out_effective']} smoother {sm}", file=sys.stderr)
        if a.scan:
            print(f"ticks {ticks_n}: chosen k per update {chosen}")
            continue
        doc = {'votes_csv_sha256': csv_sha, 'n_votes': n, 'ticks_requested': ticks_n,
               'moderation_spec': a.moderation or '', 'numpy': np.__version__,
               'sklearn': sklearn.__version__, 'ticks': ticks}
        if a.order == 'production':
            doc['order'] = 'production'
        if a.restart_at:
            doc['restart_at'] = a.restart_at
        if a.documents:
            doc['documents'] = True
            doc['machine'] = platform.machine()
        if a.repness:
            doc.update({'pandas': pandas.__version__, 'python': sys.version.split()[0],
                        'machine': platform.machine(), 'cuts': cuts[1:]})
        with open(a.out, 'w') as fh:
            json.dump(doc, fh, separators=(',', ':'), sort_keys=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--delphi', required=True)
    ap.add_argument('--votes-csv', required=True)
    ap.add_argument('--ticks', type=int)
    ap.add_argument('--scan')
    ap.add_argument('--moderation')
    ap.add_argument('--steps', action='store_true')
    ap.add_argument('--pca-only', action='store_true')
    ap.add_argument('--repness', action='store_true')
    ap.add_argument('--documents', action='store_true')
    ap.add_argument('--cuts')
    ap.add_argument('--order', choices=['time', 'production'], default='time')
    ap.add_argument('--restart-at', type=int, default=0)
    ap.add_argument('--out')
    run(ap.parse_args())


if __name__ == '__main__':
    main()
