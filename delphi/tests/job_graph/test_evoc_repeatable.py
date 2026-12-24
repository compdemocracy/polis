"""EVōC's layers repeat for the same vectors and seed in fresh processes, under
each Numba threading layer this image can load, at one and at two configured
Numba threads, and are the same layers under each threading layer.

EVōC 0.1.3 breaks label-propagation ties with Numba's generator inside a
parallel loop (evoc.label_propagation.label_prop_iteration). Numba keeps one
generator per thread. At one Numba thread the OpenMP layer runs that loop on
the calling thread, which the pipeline seeds; the workqueue layer (the one
Numba loads where no system libgomp is installed) runs it on a thread of its
own pool, which only a parallel loop can reach (numerical_stages._seed_evoc
seeds both). Which pool thread runs it is how the installed Numba schedules,
not a promise of its API, so the tie draws themselves are checked here.

Each threading layer runs FITS fresh processes, half configured for one Numba
thread and half for two. Each process:
- seeds as the stage does (numerical_stages._seed_evoc) for each of TIE_SEEDS
  and calls EVōC's own label_prop_iteration twice on generated rows that each
  hold one two-way tie; every draw must be the one RandomState(seed) gives, so
  a seed that does not reach the thread that draws fails;
- fits the same generated vectors twice with seed 42
  (numerical_stages._cluster, EVōC only, no UMAP) and reports a digest of the
  layers.
Every fit of a layer must give the same layers, EVōC's own (no KMeans
fallback), and where the image loads more than one threading layer the layers
must be the same under each.
"""
import hashlib
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import numpy as np

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)

LAYERS = ('workqueue', 'omp')
FITS = 4
CONFIGURED_THREADS = (1, 2)
SEED = 42
TIE_SEEDS = (42, 7)
TIE_ROWS = 64
TIE_CALLS = 2

# Under pytest-xdist (--dist loadgroup) the five tests share one group, so they
# run in one pytest process and setUpClass launches its fresh processes once.
# The fit processes and plain unittest runs do not import pytest.
if 'pytest' in sys.modules:
    import pytest
    pytestmark = pytest.mark.xdist_group('evoc_repeatable')


def generated_vectors(n=240, dim=384, seed=20261019):
    """Generated unit vectors: four broad themes of three overlapping
    sub-themes each, so EVōC finds more than one layer and label propagation
    meets ties."""
    rng = np.random.default_rng(seed)
    themes = rng.normal(size=(4, dim))
    rows = []
    for theme in themes:
        for sub in rng.normal(size=(3, dim)):
            rows.append(theme + 0.6 * sub + 0.55 * rng.normal(size=(n // 12, dim)))
    vectors = np.vstack(rows).astype(np.float32)
    return vectors / np.linalg.norm(vectors, axis=1, keepdims=True)


def tie_rows(n=TIE_ROWS):
    """A graph whose every row has two edges of equal weight, to nodes 0 and 1
    (labels 0 and 1), and a label of its own: label_prop_iteration counts
    label 0 first, then meets label 1 as a two-way tie and takes it exactly
    when its draw is below 0.5. One draw per row, rows in order."""
    indptr = np.arange(0, 2 * n + 1, 2, dtype=np.int32)
    indices = np.tile(np.array([0, 1], dtype=np.int32), n)
    data = np.full(2 * n, 2.0, dtype=np.float32)
    labels = np.arange(n, dtype=np.int64)
    return indptr, indices, data, labels


def tie_draws(seed):
    """In this process: how many of EVōC's tie draws, seeded as the stage
    seeds a fit, are the draws RandomState(seed) gives (of TIE_ROWS *
    TIE_CALLS), and the Numba thread count they were drawn at."""
    import importlib

    import numba
    from umap_narrative import numerical_stages

    label_propagation = importlib.import_module('evoc.label_propagation')
    indptr, indices, data, labels = tie_rows()
    want = np.random.RandomState(seed).rand(TIE_ROWS * TIE_CALLS) < 0.5
    restore = numerical_stages._seed_evoc(seed)
    try:
        threads = numba.get_num_threads()
        got = np.concatenate([label_propagation.label_prop_iteration(indptr, indices, data, labels) == 1
                              for _ in range(TIE_CALLS)])
    finally:
        restore()
    return {'matched': int(np.sum(got == want)), 'threads': threads}


def fit_twice():
    """In this process: the tie draws for each of TIE_SEEDS, then two seeded
    EVōC fits of the generated vectors."""
    import logging
    import warnings

    import numba
    from umap_narrative import numerical_stages

    logging.disable(logging.CRITICAL)
    warnings.simplefilter('ignore')
    ties = {str(seed): tie_draws(seed) for seed in TIE_SEEDS}
    vectors = generated_vectors()
    fits = []
    for _ in range(2):
        facts = {}
        layers = numerical_stages._cluster(vectors.copy(), SEED, facts)
        digest = hashlib.sha256()
        for layer in layers:
            digest.update(np.asarray(layer, dtype='<i8').tobytes())
            digest.update(b'|')
        fits.append({'layers': digest.hexdigest(), 'fallback': facts['fallback'],
                     'topics': [int(len(np.unique(layer[layer >= 0]))) for layer in layers]})
    return {'threading_layer': numba.threading_layer(), 'threads': numba.get_num_threads(),
            'numba': numba.__version__, 'ties': ties, 'fits': fits}


def loadable(layer):
    """Whether Numba loads this threading layer in this image."""
    code = ('import numba\n@numba.njit(parallel=True)\ndef f(n):\n    s = 0\n'
            '    for i in numba.prange(n):\n        s += i\n    return s\nf(4)\nprint(numba.threading_layer())')
    done = subprocess.run([sys.executable, '-c', code], env=dict(os.environ, NUMBA_THREADING_LAYER=layer),
                          capture_output=True, text=True, timeout=300)
    return done.returncode == 0 and done.stdout.strip().splitlines()[-1:] == [layer]


def fresh_process(job):
    layer, threads = job
    # Each process compiles into a cache of its own, so no two processes write
    # one cache at once.
    with tempfile.TemporaryDirectory() as cache:
        env = dict(os.environ, NUMBA_THREADING_LAYER=layer, NUMBA_NUM_THREADS=str(threads),
                   NUMBA_CACHE_DIR=cache,
                   PYTHONPATH=os.pathsep.join([str(DELPHI), str(DELPHI / 'umap_narrative'),
                                               os.environ.get('PYTHONPATH', '')]))
        done = subprocess.run([sys.executable, __file__, '--fit-twice'], env=env,
                              capture_output=True, text=True, timeout=900)
    if done.returncode != 0:
        raise AssertionError(f'{layer} at {threads} threads: {done.stderr[-4000:]}')
    return dict(json.loads(done.stdout.strip().splitlines()[-1]), configured=threads)


class EvocRepeatsInFreshProcesses(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.loadable = {layer: loadable(layer) for layer in LAYERS}
        cls.runs = {}
        jobs = [(layer, CONFIGURED_THREADS[i % len(CONFIGURED_THREADS)])
                for layer in LAYERS if cls.loadable[layer] for i in range(FITS)]
        with ThreadPoolExecutor(max_workers=4) as pool:
            for (layer, _), run in zip(jobs, pool.map(fresh_process, jobs)):
                cls.runs.setdefault(layer, []).append(run)

    def runs_of(self, layer):
        if not self.loadable[layer]:
            self.skipTest(f'Numba does not load the {layer} threading layer in this image')
        runs = self.runs[layer]
        self.assertEqual(len(runs), FITS)
        self.assertEqual(sorted(run['configured'] for run in runs),
                         sorted(CONFIGURED_THREADS[i % len(CONFIGURED_THREADS)] for i in range(FITS)))
        for run in runs:
            self.assertEqual(run['threading_layer'], layer, run)
            self.assertEqual(run['threads'], run['configured'], run)
        return runs

    def check_ties(self, layer):
        for run in self.runs_of(layer):
            for seed in TIE_SEEDS:
                ties = run['ties'][str(seed)]
                self.assertEqual(ties['threads'], 1, run)
                self.assertEqual(
                    ties['matched'], TIE_ROWS * TIE_CALLS,
                    f'{layer}, {run["configured"]} configured threads, seed {seed}, Numba {run["numba"]}: '
                    f'{ties["matched"]} of {TIE_ROWS * TIE_CALLS} tie draws are RandomState({seed})\'s; '
                    'the seed did not reach the thread that draws the ties')

    def layers_of(self, layer):
        runs = self.runs_of(layer)
        for run in runs:
            for fit in run['fits']:
                self.assertFalse(fit['fallback'], run)
        fits = [fit for run in runs for fit in run['fits']]
        self.assertGreater(len(fits[0]['topics']), 1, fits[0])
        self.assertEqual({fit['layers'] for fit in fits}, {fits[0]['layers']},
                         f'{layer}: {[(run["configured"], fit["topics"]) for run in runs for fit in run["fits"]]}')
        return fits[0]['layers']

    def test_workqueue_tie_draws_follow_the_seed(self):
        self.assertTrue(self.loadable['workqueue'], 'Numba always builds the workqueue layer')
        self.check_ties('workqueue')

    def test_openmp_tie_draws_follow_the_seed(self):
        self.check_ties('omp')

    def test_workqueue_layers_repeat_at_one_and_two_threads(self):
        self.assertTrue(self.loadable['workqueue'], 'Numba always builds the workqueue layer')
        self.layers_of('workqueue')

    def test_openmp_layers_repeat_at_one_and_two_threads(self):
        self.layers_of('omp')

    def test_layers_are_the_same_under_each_threading_layer(self):
        loaded = [layer for layer in LAYERS if self.loadable[layer]]
        if len(loaded) < 2:
            self.skipTest(f'Numba loads only {loaded} in this image')
        digests = {layer: self.layers_of(layer) for layer in loaded}
        self.assertEqual(len(set(digests.values())), 1, digests)


if __name__ == '__main__':
    if sys.argv[1:2] == ['--fit-twice']:
        print(json.dumps(fit_twice()))
    else:
        unittest.main()
