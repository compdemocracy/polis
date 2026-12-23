"""When EVōC finds no layers, the pipeline's KMeans fallback fits on one OpenMP
thread, so the same embeddings and seed give the same fallback clusters on
every run.

KMeans adds its OpenMP threads' partial sums in the order the threads finish;
on a generated 5,000-comment input, two fits with the same seed at twelve
threads put 99 comments in different clusters. The tests run the fallback as
the pipeline does (numerical_stages._cluster with EVōC failing), read the
thread count KMeans ran with from inside the fit, and compare labels and
centres across runs in one process and across fresh processes.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import unittest
from unittest import mock

import numpy as np
import sklearn.cluster
from sklearn.utils._openmp_helpers import _openmp_effective_n_threads
from threadpoolctl import threadpool_limits

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)
from umap_narrative import numerical_stages

# More threads than the fallback should use, set around each run so that the
# limit inside the fit is observable whatever OMP_NUM_THREADS the run has.
OUTER_THREADS = 4


def generated_vectors(n=2048, dim=384, seed=20261223):
    """Generated unit vectors: five broad themes with overlapping sub-themes,
    enough rows (eight of KMeans' 256-row chunks) for its fit to use several
    threads when allowed."""
    rng = np.random.default_rng(seed)
    themes = rng.normal(size=(5, dim))
    per = n // 15
    rows = []
    for theme in themes:
        for sub in rng.normal(size=(3, dim)):
            rows.append(theme + 0.7 * sub + 0.8 * rng.normal(size=(per, dim)))
    rows.append(rng.normal(size=(n - 15 * per, dim)))
    vectors = np.vstack(rows).astype(np.float32)
    return vectors / np.linalg.norm(vectors, axis=1, keepdims=True)


class RecordingKMeans(sklearn.cluster.KMeans):
    """scikit-learn's KMeans, recording what each fit ran with and returned."""
    fits = []

    def fit_predict(self, X, y=None, sample_weight=None):
        inside = _openmp_effective_n_threads()
        labels = super().fit_predict(X, y=y, sample_weight=sample_weight)
        RecordingKMeans.fits.append(dict(
            openmp_threads=inside,
            n_threads=getattr(self, '_n_threads', None),
            labels=np.asarray(labels).copy(),
            centres=np.asarray(self.cluster_centers_).copy(),
        ))
        return labels


def run_fallback(vectors, seed=42):
    """numerical_stages._cluster with EVōC raising, as when it finds no layer;
    returns the layers and the recorded KMeans fit."""
    RecordingKMeans.fits = []
    evoc_fails = mock.MagicMock()
    evoc_fails.return_value.fit_predict.side_effect = ValueError('attempt to get argmax of an empty sequence')
    facts = {}
    with mock.patch('evoc.EVoC', evoc_fails), mock.patch.object(sklearn.cluster, 'KMeans', RecordingKMeans):
        layers = numerical_stages._cluster(vectors, seed, facts)
    assert facts['fallback'] is True, facts
    assert len(RecordingKMeans.fits) == 1, RecordingKMeans.fits
    return [np.asarray(layer) for layer in layers], RecordingKMeans.fits[0]


def digest(fit):
    h = hashlib.sha256()
    h.update(np.ascontiguousarray(fit['labels'], dtype=np.int64).tobytes())
    h.update(np.ascontiguousarray(fit['centres'], dtype=np.float64).tobytes())
    return h.hexdigest()


class KMeansFallbackThreads(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.vectors = generated_vectors()

    def run_with_outer_threads(self):
        with threadpool_limits(limits=OUTER_THREADS, user_api='openmp'):
            before = _openmp_effective_n_threads()
            layers, fit = run_fallback(self.vectors)
            after = _openmp_effective_n_threads()
        return before, layers, fit, after

    def test_the_fallback_fit_runs_on_one_openmp_thread_and_only_that_fit(self):
        before, layers, fit, after = self.run_with_outer_threads()
        if before < 2:
            self.skipTest(f'only {before} OpenMP thread available here: the limit cannot be observed')
        # Inside the fit: one thread, both as OpenMP reports it and as KMeans
        # took it. Without the limit both are the outer count.
        self.assertEqual(fit['openmp_threads'], 1, fit)
        self.assertEqual(fit['n_threads'], 1, fit)
        # The limit is scoped to the fit: the caller's count is back after it.
        self.assertEqual(after, before)
        self.assertEqual(len(layers), 3)
        np.testing.assert_array_equal(layers[0], fit['labels'])
        self.assertEqual(sorted(np.unique(fit['labels']).tolist()), [0, 1, 2, 3, 4])

    def test_two_runs_in_one_process_give_identical_labels_and_centres(self):
        _, first_layers, first, _ = self.run_with_outer_threads()
        _, second_layers, second, _ = self.run_with_outer_threads()
        np.testing.assert_array_equal(first['labels'], second['labels'])
        self.assertEqual(first['centres'].tobytes(), second['centres'].tobytes())
        for a, b in zip(first_layers, second_layers):
            np.testing.assert_array_equal(a, b)

    def test_two_fresh_processes_give_identical_labels_and_centres(self):
        _, _, here, _ = self.run_with_outer_threads()
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(
            [str(DELPHI), str(DELPHI / 'umap_narrative'), os.environ.get('PYTHONPATH', '')]))
        children = []
        for _ in range(2):
            done = subprocess.run([sys.executable, __file__, '--fallback-digest'], env=env,
                                  capture_output=True, text=True, timeout=600)
            self.assertEqual(done.returncode, 0, done.stderr[-4000:])
            children.append(json.loads(done.stdout.strip().splitlines()[-1]))
        self.assertEqual(children[0], children[1])
        self.assertEqual(children[0]['digest'], digest(here))
        if children[0]['outer_threads'] >= 2:
            self.assertEqual(children[0]['openmp_threads'], 1, children[0])


def stub_evoc():
    """A fresh process needs only the fallback, so it gets a stand-in EVōC
    module instead of importing EVōC (whose Numba compilation is most of a
    fresh process's time); run_fallback makes its EVoC fail as before."""
    import types
    evoc = types.ModuleType('evoc')
    clustering = types.ModuleType('evoc.clustering')
    clustering.knn_graph = lambda *args, **kwargs: None
    evoc.clustering = clustering
    evoc.EVoC = None
    sys.modules.update({'evoc': evoc, 'evoc.clustering': clustering})


def main_digest():
    stub_evoc()
    vectors = generated_vectors()
    with threadpool_limits(limits=OUTER_THREADS, user_api='openmp'):
        outer = _openmp_effective_n_threads()
        _, fit = run_fallback(vectors)
    print(json.dumps(dict(digest=digest(fit), openmp_threads=fit['openmp_threads'], outer_threads=outer)))


if __name__ == '__main__':
    if sys.argv[1:] == ['--fallback-digest']:
        main_digest()
    else:
        unittest.main()
