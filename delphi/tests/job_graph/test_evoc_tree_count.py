"""EVōC's step records the tree count its nearest-neighbour forest was built
with (`n_trees`, beside `fallback`), read from the call EVōC makes, so a
run's record says which forest its layers came from.

EVōC 0.1.3 takes 4 to 8 trees from Numba's thread count; the pipeline runs EVōC
on one Numba thread and passes knn_graph the count the thread count before that
gives (numerical_stages._seed_evoc). The count is no input of the run (four
trees against six change the layers on the same vectors), so the record holds
the count knn_graph was called with, not one inferred from the environment.

The thread test runs EVōC itself in a fresh process configured for twelve Numba
threads, at 1, 4, 6 and 12 threads, and compares the recorded count with the
count EVōC's own forest builder (evoc.knn_graph.make_forest) received. The
other tests stand in for EVōC and need no Numba compilation.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

import numpy as np

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)
from umap_narrative import numerical_stages

THREADS = (1, 4, 6, 12)
# EVōC 0.1.3's rule: max(4, min(8, threads)).
EXPECTED_TREES = {1: 4, 4: 4, 6: 6, 12: 8}


def generated_vectors(n=400, dim=32, seed=20261223):
    """Generated unit vectors in eight separated themes, on which EVōC finds
    layers (it does not fall back)."""
    rng = np.random.default_rng(seed)
    themes = rng.normal(size=(8, dim)) * 4
    vectors = themes[np.arange(n) % 8] + rng.normal(size=(n, dim))
    vectors = vectors.astype(np.float32)
    return vectors / np.linalg.norm(vectors, axis=1, keepdims=True)


def counts_at(thread_counts):
    """In this process: for each thread count, EVōC run as the pipeline runs it
    (numerical_stages._cluster), with the count recorded in its facts, the
    counts its forest builder received, and Numba's thread count after; and,
    at the last count, the evoc step of project_and_cluster as the run's record
    of its steps keeps it."""
    import importlib
    import numba
    from polismath import step_log
    from polismath.delphi_storage import topic_map

    # The module, not the function evoc's package also names knn_graph.
    knn = importlib.import_module('evoc.knn_graph')
    built = []
    make_forest = knn.make_forest

    def noting_forest(data, n_neighbors, n_trees, *args, **kwargs):
        built.append(int(n_trees))
        return make_forest(data, n_neighbors, n_trees, *args, **kwargs)

    vectors = generated_vectors()
    out = {}
    with mock.patch.object(knn, 'make_forest', noting_forest):
        for threads in thread_counts:
            numba.set_num_threads(threads)
            built.clear()
            facts = {}
            numerical_stages._cluster(vectors, 42, facts)
            out[str(threads)] = {'recorded': facts['n_trees'], 'built': list(built),
                                 'fallback': facts['fallback'], 'threads_after': numba.get_num_threads()}
        built.clear()
        step_log.record()
        numerical_stages.project_and_cluster(vectors)
        steps = topic_map.execution_record(step_log.recorded(), None)['steps']
        [evoc_step] = [s for s in steps if s['step'] == 'evoc']
        out['record'] = {'threads': thread_counts[-1], 'n_trees': evoc_step.get('n_trees'),
                         'fallback': evoc_step.get('fallback'), 'built': list(built)}
    return out


class EvocTreeCount(unittest.TestCase):
    def test_the_recorded_count_is_the_one_evocs_forest_was_built_with_at_1_4_6_and_12_threads(self):
        env = dict(os.environ, NUMBA_NUM_THREADS=str(max(THREADS)), PYTHONPATH=os.pathsep.join(
            [str(DELPHI), str(DELPHI / 'umap_narrative'), os.environ.get('PYTHONPATH', '')]))
        env.pop('DELPHI_STEP_LOG', None)
        done = subprocess.run([sys.executable, __file__, '--tree-counts', *map(str, THREADS)], env=env,
                              capture_output=True, text=True, timeout=900)
        self.assertEqual(done.returncode, 0, done.stderr[-4000:])
        got = json.loads(done.stdout.strip().splitlines()[-1])
        for threads in THREADS:
            run = got[str(threads)]
            self.assertFalse(run['fallback'], f'EVōC fell back at {threads} threads: {run}')
            self.assertEqual(run['built'], [EXPECTED_TREES[threads]], f'at {threads} threads: {run}')
            self.assertEqual(run['recorded'], run['built'][0], f'at {threads} threads: {run}')
            self.assertEqual(run['threads_after'], threads, f'at {threads} threads: {run}')
        record = got['record']
        self.assertEqual(record['built'], [EXPECTED_TREES[record['threads']]], record)
        self.assertEqual(record['n_trees'], record['built'][0], record)
        self.assertIs(record['fallback'], False, record)

    def run_with_stand_in(self, builds_forest):
        """numerical_stages._cluster with a stand-in EVōC that raises (so the
        KMeans fallback runs), after calling knn_graph as EVōC does when
        builds_forest. Returns the facts, the counts the stand-in knn_graph
        received, and the thread count _seed_evoc read."""
        import numba
        from evoc import clustering

        received = []

        def knn_graph(data, n_neighbors=30, n_trees=None, **kwargs):
            received.append(n_trees)

        def fit_predict(data):
            if builds_forest:
                clustering.knn_graph(data, n_neighbors=15)
            raise ValueError('attempt to get argmax of an empty sequence')

        stand_in = mock.MagicMock()
        stand_in.return_value.fit_predict.side_effect = fit_predict
        facts = {}
        threads = numba.get_num_threads()
        with mock.patch('evoc.EVoC', stand_in), mock.patch.object(clustering, 'knn_graph', knn_graph):
            numerical_stages._cluster(generated_vectors(n=120, dim=8), 42, facts)
            self.assertIs(clustering.knn_graph, knn_graph, 'knn_graph was not put back')
        self.assertIs(facts['fallback'], True, facts)
        return facts, received, threads

    def test_a_forest_built_before_evoc_raised_is_recorded_beside_the_fallback(self):
        facts, received, threads = self.run_with_stand_in(builds_forest=True)
        self.assertEqual(received, [max(4, min(8, threads))])
        self.assertEqual(facts['n_trees'], received[0], facts)

    def test_no_count_is_recorded_when_evoc_raised_before_building_a_forest(self):
        facts, received, _ = self.run_with_stand_in(builds_forest=False)
        self.assertEqual(received, [])
        self.assertIn('n_trees', facts)
        self.assertIsNone(facts['n_trees'], facts)


if __name__ == '__main__':
    if sys.argv[1:2] == ['--tree-counts']:
        print(json.dumps(counts_at([int(n) for n in sys.argv[2:]])))
    else:
        unittest.main()
