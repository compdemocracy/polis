"""EVōC's step line says the tree count of the nearest-neighbour forest its
stored layers came from (`n_trees`, beside `fallback`), read from the forest
EVōC's own builder returned, so a run's `delphi_step/1` line says which forest
its layers came from, and says null when there was none. The run's execution
record (stored with its map, and inside the map document's provenance) does not
carry it: that record is what it was without the count.

EVōC 0.1.3 takes 4 to 8 trees from Numba's thread count; the pipeline runs EVōC
on one Numba thread and passes knn_graph the count the thread count before that
gives (numerical_stages._seed_evoc). The count is no input of the run (four
trees against six change the layers on the same vectors), so the record holds
the count the builder (evoc.knn_graph.make_forest) was called with, and only
when that builder returned a forest with leaves and EVōC's layers are the ones
returned. Otherwise it is null: EVōC raised before its forest, EVōC raised
after it (the KMeans layers use no forest), or the builder caught a failure of
its trees and returned an empty forest (the neighbour search then ran without
one, and EVōC's layers are returned).

Every case runs the real EVōC once, in one fresh process configured for twelve
Numba threads (`NUMBA_NUM_THREADS=12`) with the step lines on, so a count
taken from the environment is wrong at 1, 4 and 6 threads. Each case reads the
evoc step twice, as the run stores it: its `delphi_step/1` line, whose count is
compared with the forests the builder actually returned, and its entry in the
run's execution record (topic_map.execution_record), which must hold exactly
the keys it held before the count (EDGE_RECORD_KEYS) and the line's fallback.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

import numpy as np

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)
from umap_narrative import numerical_stages

THREADS = (1, 4, 6, 12)
# EVōC 0.1.3's rule: max(4, min(8, threads)).
EXPECTED_TREES = {1: 4, 4: 4, 6: 6, 12: 8}
# The Numba thread count the process is configured for, above every count run.
CONFIGURED_THREADS = 12
# The thread count the failure cases run at: a guess from the environment
# (twelve threads, eight trees) differs from the six trees built.
PROBE_THREADS = 6
PROBES = ('builder_empty', 'raised_after_forest', 'raised_before_forest', 'evoc_raised', 'builder_raised')
# The keys of the evoc step's entry in the run's execution record, as the run
# wrote them before the count was recorded: the entry, and so the stored
# execution row and map document, gain nothing.
EDGE_RECORD_KEYS = {'step', 'status', 'seconds', 'n_comments', 'fallback', 'layers', 'clusters',
                    'numba_threading_layer'}


def generated_vectors(n=400, dim=32, seed=20261223):
    """Generated unit vectors in eight separated themes, on which EVōC finds
    layers (it does not fall back)."""
    rng = np.random.default_rng(seed)
    themes = rng.normal(size=(8, dim)) * 4
    vectors = themes[np.arange(n) % 8] + rng.normal(size=(n, dim))
    vectors = vectors.astype(np.float32)
    return vectors / np.linalg.norm(vectors, axis=1, keepdims=True)


def stored_steps(thread_counts, probe_threads):
    """In this process: the evoc step of project_and_cluster, as its line and
    as the run's execution record keep it, with the forests EVōC's builder
    returned, at each thread count; then each failure case at probe_threads."""
    import contextlib
    import importlib
    import io
    import logging
    import warnings
    from unittest import mock

    import evoc
    import numba
    from evoc import clustering
    from polismath import step_log
    from polismath.delphi_storage import topic_map

    logging.disable(logging.CRITICAL)
    warnings.simplefilter('ignore')
    # The module, not the function evoc's package also names knn_graph.
    knn = importlib.import_module('evoc.knn_graph')
    vectors = generated_vectors()
    built = []
    make_forest = knn.make_forest

    def noting_forest(*args, **kwargs):
        forest = make_forest(*args, **kwargs)
        built.append([int(args[2]), int(forest.size)])
        return forest

    def step(threads, *patches):
        numba.set_num_threads(threads)
        built.clear()
        step_log.record()
        lines = io.StringIO()
        with contextlib.ExitStack() as stack:
            for patch in patches:
                stack.enter_context(patch)
            with contextlib.redirect_stdout(lines):
                numerical_stages.project_and_cluster(vectors)
        [line] = [json.loads(text.split(' ', 1)[1]) for text in lines.getvalue().splitlines()
                  if text.startswith(step_log.PREFIX + ' ') and '"step":"evoc"' in text]
        [record] = [s for s in topic_map.execution_record(step_log.recorded(), None)['steps'] if s['step'] == 'evoc']
        return {'line': {k: line.get(k, 'absent') for k in ('n_trees', 'fallback')},
                'record': {k: record.get(k, 'absent') for k in ('n_trees', 'fallback')},
                'record_keys': sorted(record),
                'built': list(built), 'threads_after': numba.get_num_threads(),
                'put_back': knn.make_forest is noting_forest and clustering.knn_graph is knn.knn_graph}

    out = {}
    with mock.patch.object(knn, 'make_forest', noting_forest):
        for threads in thread_counts:
            out[str(threads)] = step(threads)
        out['builder_empty'] = step(probe_threads, mock.patch.object(
            knn, 'make_float_forest', side_effect=RecursionError('generated')))
        out['raised_after_forest'] = step(probe_threads, mock.patch.object(
            knn, 'nn_descent', side_effect=MemoryError('generated')))
        out['raised_before_forest'] = step(probe_threads, mock.patch.object(
            knn, 'check_array', side_effect=MemoryError('generated')))
        out['evoc_raised'] = step(probe_threads, mock.patch.object(
            evoc.EVoC, 'fit_predict', side_effect=MemoryError('generated')))
        out['builder_raised'] = step(probe_threads, mock.patch.object(
            knn, 'make_float_forest', side_effect=MemoryError('generated')))
    return out


class EvocTreeCount(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        env = dict(os.environ, NUMBA_NUM_THREADS=str(CONFIGURED_THREADS), DELPHI_STEP_LOG='1',
                   PYTHONPATH=os.pathsep.join([str(DELPHI), str(DELPHI / 'umap_narrative'),
                                               os.environ.get('PYTHONPATH', '')]))
        done = subprocess.run([sys.executable, __file__, '--stored-steps', *map(str, THREADS)], env=env,
                              capture_output=True, text=True, timeout=900)
        if done.returncode != 0:
            raise AssertionError(done.stderr[-4000:])
        cls.got = json.loads(done.stdout.strip().splitlines()[-1])

    def stored(self, case):
        """The case's evoc step as stored: its line carries the count; its
        execution record carries no count, the keys it held before it and the
        line's fallback; and the pipeline put Numba's thread count and EVōC's
        builder back."""
        run = self.got[case]
        self.assertEqual(set(run['record_keys']), EDGE_RECORD_KEYS, f'{case}: {run}')
        self.assertEqual(run['record'], {'n_trees': 'absent', 'fallback': run['line']['fallback']},
                         f'{case}: {run}')
        self.assertTrue(run['put_back'], f'{case}: {run}')
        return run

    def test_the_stored_count_is_the_forest_evoc_built_at_1_4_6_and_12_threads_under_twelve_configured(self):
        for threads in THREADS:
            with self.subTest(threads=threads):
                run = self.stored(str(threads))
                self.assertEqual(run['threads_after'], threads, run)
                self.assertEqual(len(run['built']), 1, run)
                [[n_trees, leaves]] = run['built']
                self.assertEqual(n_trees, EXPECTED_TREES[threads], run)
                self.assertGreater(leaves, 0, run)
                self.assertEqual(run['line'], {'n_trees': n_trees, 'fallback': False},
                                 f'at {threads} threads (NUMBA_NUM_THREADS={CONFIGURED_THREADS}): {run}')

    def test_an_empty_forest_from_the_builder_stores_no_count(self):
        # The builder caught its trees' RecursionError and returned no leaves;
        # the neighbour search ran without a forest and EVōC's layers are
        # returned, so fallback is false (as on edge) and no count is stored.
        run = self.stored('builder_empty')
        self.assertEqual(run['built'], [[EXPECTED_TREES[PROBE_THREADS], 0]], run)
        self.assertEqual(run['line'], {'n_trees': None, 'fallback': False}, run)

    def test_evoc_raising_after_its_forest_stores_no_count_beside_the_fallback(self):
        run = self.stored('raised_after_forest')
        self.assertEqual(len(run['built']), 1, run)
        self.assertEqual(run['built'][0][0], EXPECTED_TREES[PROBE_THREADS], run)
        self.assertGreater(run['built'][0][1], 0, run)
        self.assertEqual(run['line'], {'n_trees': None, 'fallback': True}, run)

    def test_evoc_raising_before_its_forest_stores_no_count_beside_the_fallback(self):
        for case in ('raised_before_forest', 'evoc_raised', 'builder_raised'):
            with self.subTest(case=case):
                run = self.stored(case)
                self.assertEqual(run['built'], [], run)
                self.assertEqual(run['line'], {'n_trees': None, 'fallback': True}, run)

    def test_every_case_ran(self):
        self.assertEqual(set(self.got), {str(t) for t in THREADS} | set(PROBES))
        for case in self.got:
            self.assertEqual(self.got[case]['threads_after'],
                             PROBE_THREADS if case in PROBES else int(case), f'{case}: {self.got[case]}')


if __name__ == '__main__':
    if sys.argv[1:2] == ['--stored-steps']:
        print(json.dumps(stored_steps([int(n) for n in sys.argv[2:]], PROBE_THREADS)))
    else:
        unittest.main()
