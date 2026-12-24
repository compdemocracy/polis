"""EVōC's layers repeat for the same vectors and seed in fresh processes, under
each Numba threading layer this image can load.

EVōC 0.1.3 breaks label-propagation ties with Numba's generator inside a
parallel loop (evoc.label_propagation.label_prop_iteration). Numba keeps one
generator per thread. At one Numba thread the OpenMP layer runs that loop on
the calling thread, which the pipeline seeds; the workqueue layer (the one
Numba loads where no system libgomp is installed) runs it on the first thread
of its own pool, which only a parallel loop can reach
(numerical_stages._seed_evoc seeds both).

Each threading layer runs FITS fresh processes; each process fits the same
generated vectors twice with seed 42 (numerical_stages._cluster, EVōC only, no
UMAP) and reports a digest of the layers. Every fit of a layer must give the
same layers, and EVōC's own (no KMeans fallback). Each process is configured
for two Numba threads, so the workqueue pool holds more than one thread.
"""
import hashlib
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys
import unittest

import numpy as np

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)

LAYERS = ('workqueue', 'omp')
FITS = 8
SEED = 42
CONFIGURED_THREADS = 2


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


def fit_twice():
    """In this process: two seeded EVōC fits of the generated vectors."""
    import logging
    import warnings

    import numba
    from umap_narrative import numerical_stages

    logging.disable(logging.CRITICAL)
    warnings.simplefilter('ignore')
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
    return {'threading_layer': numba.threading_layer(), 'threads': numba.get_num_threads(), 'fits': fits}


def loadable(layer):
    """Whether Numba loads this threading layer in this image."""
    code = ('import numba\n@numba.njit(parallel=True)\ndef f(n):\n    s = 0\n'
            '    for i in numba.prange(n):\n        s += i\n    return s\nf(4)\nprint(numba.threading_layer())')
    done = subprocess.run([sys.executable, '-c', code], env=dict(os.environ, NUMBA_THREADING_LAYER=layer),
                          capture_output=True, text=True, timeout=300)
    return done.returncode == 0 and done.stdout.strip().splitlines()[-1:] == [layer]


def fresh_process(layer):
    env = dict(os.environ, NUMBA_THREADING_LAYER=layer, NUMBA_NUM_THREADS=str(CONFIGURED_THREADS),
               PYTHONPATH=os.pathsep.join([str(DELPHI), str(DELPHI / 'umap_narrative'),
                                           os.environ.get('PYTHONPATH', '')]))
    done = subprocess.run([sys.executable, __file__, '--fit-twice'], env=env,
                          capture_output=True, text=True, timeout=900)
    if done.returncode != 0:
        raise AssertionError(f'{layer}: {done.stderr[-4000:]}')
    return json.loads(done.stdout.strip().splitlines()[-1])


class EvocRepeatsInFreshProcesses(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.loadable = {layer: loadable(layer) for layer in LAYERS}
        cls.runs = {}
        jobs = [layer for layer in LAYERS if cls.loadable[layer] for _ in range(FITS)]
        with ThreadPoolExecutor(max_workers=4) as pool:
            for layer, run in zip(jobs, pool.map(fresh_process, jobs)):
                cls.runs.setdefault(layer, []).append(run)

    def check(self, layer):
        if not self.loadable[layer]:
            self.skipTest(f'Numba does not load the {layer} threading layer in this image')
        runs = self.runs[layer]
        self.assertEqual(len(runs), FITS)
        for run in runs:
            self.assertEqual(run['threading_layer'], layer, run)
            self.assertEqual(run['threads'], CONFIGURED_THREADS, run)
            for fit in run['fits']:
                self.assertFalse(fit['fallback'], run)
        fits = [fit for run in runs for fit in run['fits']]
        self.assertGreater(len(fits[0]['topics']), 1, fits[0])
        self.assertEqual({fit['layers'] for fit in fits}, {fits[0]['layers']},
                         f'{layer}: {[fit["topics"] for fit in fits]}')

    def test_workqueue_layers_repeat_in_eight_fresh_processes(self):
        self.assertTrue(self.loadable['workqueue'], 'Numba always builds the workqueue layer')
        self.check('workqueue')

    def test_openmp_layers_repeat_in_eight_fresh_processes(self):
        self.check('omp')


if __name__ == '__main__':
    if sys.argv[1:2] == ['--fit-twice']:
        print(json.dumps(fit_twice()))
    else:
        unittest.main()
