#!/usr/bin/env python3
"""Python's whole math_main document, update by update, for
queue-rs/tests/math_document_observation.rs.

Runs the Python engine's OWN functions, unchanged, on ONE public export from
delphi/real_data, in the order the poller runs them
(delphi/polismath/poller/service.py):

  the first update (cold, _load_or_init): Conversation(zid, last_updated=1)
    floored to 0; update_votes (recompute=False) with every row the database
    holds for the conversation, in the vote read's order (database/postgres.py,
    _vote_rows: tid, pid, created), and the watermark advance_watermark gives;
    update_moderation (recompute=False) with the whole moderation state
    (poll_moderation(zid, None)); recompute().
  a votes update (warm, _compute_and_publish): update_votes (recompute=False)
    with the rows committed since the last votes update, in the same order;
    recompute().
  a moderation update (warm): update_moderation (recompute=False) with the
    whole moderation state of the database at that moment, as the service
    re-reads it for every moderation batch; recompute().

Then the document exactly as MathWriter.write_conv_updates makes it
(poller/math_writer.py): to_dict() on the conversation itself, through the
service's encoder (encode_math_blob) and json.loads back: the value the
service sends to Postgres. A document json.dumps cannot write without NaN or
Infinity stops the recording.

What the database holds, and when. The export's rows in time order (a stable
sort), each given the created --epoch-ms + its position, are committed in
steps of --step rows. With a step's rows, the comments that had arrived by
each row's time, and any comment a row votes on, are committed too, each with
the moderation the comments export records for it (the export says where a
comment's moderation ended, not when). The poller has two loops, one for
votes and one for moderation; after a step each publishes an update of its
own (the moderation loop only when the step brought comments), in either
order. --schedule gives the order: one line per update,

  <update> <v|m> <rows of the batch> <cells> <comments> <participants>

where the last three are the engine's own counts after the update (the vote
matrix's cells holding a vote, its columns and its rows). A v is the next
step's rows; an m is the comments of the next step that brought any (its
batch is their number). The recorder stops if a batch or a count is not the
schedule's.

Per update the recording says what the database holds at that moment
(db_rows, db_comments), what the engine has read (py_rows), T (the
last_vote_timestamp the writer stores) and the document. The header holds
every comment's [tid, mod] and the versions of what ran.

Votes are read by the replay package's sign-aware reader (export convention:
agree = +1, taken verbatim); nothing is written anywhere but --out. Public
fixture data only.

  OPENBLAS_NUM_THREADS=1 OMP_NUM_THREADS=1 MKL_NUM_THREADS=1 python -I \
      make_whole_document_recording.py --delphi <tree>/delphi \
      --votes-csv <votes.csv> --comments-csv <comments.csv> --name <name> \
      --step N [--rows M] --schedule <file> --out <file.jsonl>
"""
import argparse
import contextlib
import csv
import hashlib
import json
import platform
import sys

FORM = 'polis-math-whole-document-recording/1'


def sha256_of(path):
    with open(path, 'rb') as fh:
        return hashlib.sha256(fh.read()).hexdigest()


def read_comments(path):
    """tid -> (time in milliseconds, moderation), from the comments export.
    The export's times are seconds; the vote reader widens a row's to
    milliseconds, so a comment's is widened the same way."""
    out = {}
    with open(path, newline='', encoding='utf-8') as fh:
        for row in csv.DictReader(fh):
            out[int(row['comment-id'])] = (int(row['timestamp']) * 1000, int(row['moderated']))
    return out


def read_schedule(path):
    out = []
    with open(path, encoding='utf-8') as fh:
        for line in fh:
            line = line.split('#')[0].split()
            if not line:
                continue
            tick, kind, batch, cells, comments, participants = line
            if kind not in ('v', 'm'):
                sys.exit(f'schedule: {kind!r} is neither v nor m')
            out.append((int(tick), kind, int(batch), int(cells), int(comments), int(participants)))
    for i, entry in enumerate(out):
        if entry[0] != i:
            sys.exit(f'schedule: update {entry[0]} is at position {i}')
    return out


def blas_of(np):
    try:
        from threadpoolctl import threadpool_info
        return [{k: lib.get(k) for k in ('user_api', 'internal_api', 'version',
                                         'num_threads', 'architecture')}
                for lib in threadpool_info()]
    except Exception:  # noqa: BLE001 - provenance only
        return None


def run(a):
    sys.path.insert(0, a.delphi)
    import numpy as np
    import pandas
    import scipy
    import sklearn
    from polismath.conversation.conversation import Conversation
    from polismath.database.postgres import encode_math_blob
    from polismath.poller.service import advance_watermark
    from polismath.replay.real_data import read_export_vote_rows
    from polismath.utils.serialization import convert_numpy_types

    rows = read_export_vote_rows(a.votes_csv)
    rows.sort(key=lambda r: r[0])
    if a.rows:
        rows = rows[:a.rows]
    votes = [{'pid': p, 'tid': t, 'vote': s, 'created': a.epoch_ms + i}
             for i, (_, p, t, s) in enumerate(rows)]
    times = [r[0] for r in rows]
    comments = read_comments(a.comments_csv)
    schedule = read_schedule(a.schedule)

    # The steps, and the comments the database holds after each.
    steps = [(k, min(k + a.step, len(votes))) for k in range(0, len(votes), a.step)]
    known_after = [0]
    next_tid = 0
    for lo, hi in steps:
        for i in range(lo, hi):
            while next_tid in comments and comments[next_tid][0] <= times[i]:
                next_tid += 1
            if votes[i]['tid'] >= next_tid:
                next_tid = votes[i]['tid'] + 1
        known_after.append(next_tid)
    for tid in range(next_tid):
        if tid not in comments:
            sys.exit(f'comment {tid} is voted on and is not in the comments export')

    def moderation(n):
        """poll_moderation(zid, None) of a database holding comments 0..n-1."""
        return {'mod_out_tids': [t for t in range(n) if comments[t][1] == -1],
                'mod_in_tids': [t for t in range(n) if comments[t][1] == 1],
                'meta_tids': [], 'mod_out_ptpts': []}

    def in_read_order(batch):
        return sorted(batch, key=lambda v: (v['tid'], v['pid'], v['created']))

    out = open(a.out, 'w', encoding='utf-8')
    header = {
        'form': FORM, 'name': a.name, 'zid': a.zid, 'epoch_ms': a.epoch_ms,
        'step': a.step, 'rows': len(votes), 'updates': len(schedule),
        'votes_csv_sha256': sha256_of(a.votes_csv),
        'comments_csv_sha256': sha256_of(a.comments_csv),
        'schedule_sha256': sha256_of(a.schedule),
        'comments': [[t, comments[t][1]] for t in range(next_tid)],
        'python': sys.version.split()[0], 'numpy': np.__version__,
        'pandas': pandas.__version__, 'scipy': scipy.__version__,
        'sklearn': sklearn.__version__, 'machine': platform.machine(),
        'system': platform.system(), 'libc': ' '.join(platform.libc_ver()),
        'blas': blas_of(np),
    }
    out.write(json.dumps(header, separators=(',', ':')) + '\n')

    conv = Conversation(a.zid, last_updated=1)
    conv.last_updated = 0
    py_steps = db_steps = delivered = 0
    for tick, kind, batch, cells, n_comments, n_participants in schedule:
        with contextlib.redirect_stdout(sys.stderr):
            if kind == 'v':
                if py_steps >= len(steps):
                    sys.exit(f'update {tick}: no step is left')
                lo, hi = steps[py_steps]
                py_steps += 1
                db_steps = max(db_steps, py_steps)
                if hi - lo != batch:
                    sys.exit(f'update {tick}: the step has {hi - lo} rows, the schedule {batch}')
                read = in_read_order(votes[lo:hi])
                last_ts = advance_watermark(conv.last_updated, (v['created'] for v in read))
                conv = conv.update_votes({'votes': read, 'lastVoteTimestamp': last_ts},
                                         recompute=False)
                if tick == 0:
                    conv = conv.update_moderation(moderation(known_after[db_steps]),
                                                  recompute=False)
            else:
                s = delivered + 1
                while s < len(known_after) and known_after[s] == known_after[s - 1]:
                    s += 1
                if s >= len(known_after):
                    sys.exit(f'update {tick}: no step brings a comment')
                if known_after[s] - known_after[s - 1] != batch:
                    sys.exit(f'update {tick}: step {s} brings '
                             f'{known_after[s] - known_after[s - 1]} comments, the schedule {batch}')
                delivered = s
                db_steps = max(db_steps, s)
                conv = conv.update_moderation(moderation(known_after[db_steps]),
                                              recompute=False)
            conv = conv.recompute()
            data = conv.to_dict()
        got = (conv.vote_stats.get('n_votes'), conv.comment_count, conv.participant_count)
        if not a.no_check and got != (cells, n_comments, n_participants):
            sys.exit(f'update {tick}: the engine counts cells, comments, participants '
                     f'{got}, the schedule {(cells, n_comments, n_participants)}')
        try:
            json.dumps(data, default=convert_numpy_types, allow_nan=False)
        except ValueError as e:
            sys.exit(f'update {tick}: the service could not store this document: {e}')
        last_vote_timestamp = data.get('lastVoteTimestamp')
        if last_vote_timestamp is None:
            last_vote_timestamp = conv.last_updated
        document = json.loads(encode_math_blob(data))
        update = {'update': tick, 'kind': kind, 'batch': batch,
                  'db_rows': steps[db_steps - 1][1], 'db_comments': known_after[db_steps],
                  'py_rows': steps[py_steps - 1][1] if py_steps else 0,
                  't': int(last_vote_timestamp), 'document': document}
        out.write(json.dumps(update, separators=(',', ':')) + '\n')
        print(f'update {tick} {kind}{batch}: db rows {update["db_rows"]} comments '
              f'{update["db_comments"]}; engine {got}', file=sys.stderr)
    out.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--delphi', required=True)
    ap.add_argument('--votes-csv', required=True)
    ap.add_argument('--comments-csv', required=True)
    ap.add_argument('--name', required=True)
    ap.add_argument('--schedule', required=True)
    ap.add_argument('--step', type=int, required=True)
    ap.add_argument('--rows', type=int, default=0)
    ap.add_argument('--zid', type=int, default=1)
    ap.add_argument('--epoch-ms', type=int, default=1_700_000_000_000)
    ap.add_argument('--no-check', action='store_true')
    ap.add_argument('--out', required=True)
    run(ap.parse_args())


if __name__ == '__main__':
    main()
