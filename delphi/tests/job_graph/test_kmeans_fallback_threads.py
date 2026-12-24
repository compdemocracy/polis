"""When EVōC finds no layers, the pipeline's KMeans fallback fits with every
OpenMP and BLAS library at one thread, so the same ordered embeddings and seed
give the same fallback clusters on every run in the same numerical environment.

KMeans adds its OpenMP threads' partial sums in the order the threads finish,
and its k-means++ start computes distances with BLAS, whose sums are split
differently at different thread counts (scikit-learn limits BLAS itself only
inside the Lloyd steps). On a generated 5,000-comment input, two fits with the
same seed at twelve OpenMP threads put 99 comments in different clusters; on
generated near-duplicate inputs on x86_64, one BLAS thread against six changed
the k-means++ start and several labels, with OpenMP at one thread.

The tests run the fallback as the pipeline does (numerical_stages._cluster
with EVōC raising) and read the thread counts each OpenMP and BLAS library is
configured with (threadpoolctl.threadpool_info, by library path) when EVōC
raises, inside the KMeans call, inside its k-means++ start, at each
agglomerative (Ward) fit, after the call, and after a forced error inside the
Lloyd steps. Configured counts do not depend on how many CPUs the machine has,
so no test here skips or passes for lack of CPUs. They also compare labels and
centres across runs in one process and across fresh processes run at different
thread counts.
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
from sklearn.cluster import _kmeans
from threadpoolctl import threadpool_info, threadpool_limits

DELPHI = Path(__file__).resolve().parents[2]
for path in (str(DELPHI), str(DELPHI / 'umap_narrative')):
    if path not in sys.path:
        sys.path.insert(0, path)
from umap_narrative import numerical_stages

# More threads than the fallback should use, configured on every OpenMP and
# BLAS library around each run, so that the limit is observable whatever
# OMP_NUM_THREADS, OPENBLAS_NUM_THREADS or CPU count the run has.
OUTER_THREADS = 4
POOLS = ('openmp', 'blas')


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


def near_duplicate_vectors(n=1024, dim=384, seed=10):
    """Generated unit vectors: n near-copies of three themes (noise 1e-7), on
    which the k-means++ start's BLAS distances are near ties."""
    rng = np.random.default_rng(seed)
    themes = rng.normal(size=(3, dim))
    vectors = themes[np.arange(n) % 3] + 1e-7 * rng.normal(size=(n, dim))
    return (vectors / np.linalg.norm(vectors, axis=1, keepdims=True)).astype(np.float32)


def configured():
    """{library path: (pool, configured threads)} for every OpenMP and BLAS
    library loaded now."""
    return {info['filepath']: (info['user_api'], info['num_threads'])
            for info in threadpool_info() if info['user_api'] in POOLS}


class Recorder:
    """The configured counts at each point of one fallback run, by name."""

    def __init__(self):
        self.points = []

    def __call__(self, name):
        self.points.append((name, configured()))

    def at(self, name):
        return [counts for point, counts in self.points if point == name]


class RecordingKMeans(sklearn.cluster.KMeans):
    """scikit-learn's KMeans, recording the configured counts on entering its
    call and what each fit ran with and returned."""
    record = None
    fits = []

    def fit_predict(self, X, y=None, sample_weight=None):
        RecordingKMeans.record('kmeans call')
        labels = super().fit_predict(X, y=y, sample_weight=sample_weight)
        RecordingKMeans.fits.append(dict(
            n_threads=getattr(self, '_n_threads', None),
            labels=np.asarray(labels).copy(),
            centres=np.asarray(self.cluster_centers_).copy(),
        ))
        return labels


class RecordingWard(sklearn.cluster.AgglomerativeClustering):
    """scikit-learn's AgglomerativeClustering (Ward), recording the configured
    counts at each fit."""
    record = None

    def fit_predict(self, X, y=None, **kwargs):
        RecordingWard.record('ward fit')
        return super().fit_predict(X, y, **kwargs)


class LloydFails(RuntimeError):
    pass


def run_fallback(vectors, seed=42, record=None, lloyd_raises=False):
    """numerical_stages._cluster with EVōC raising, as when it finds no layer;
    returns the layers and the recorded KMeans fit. With lloyd_raises, the
    first Lloyd step raises LloydFails after recording."""
    record = record or (lambda name: None)
    RecordingKMeans.record = RecordingWard.record = record
    RecordingKMeans.fits = []

    def evoc_raises(*args, **kwargs):
        record('evoc raises')
        raise ValueError('attempt to get argmax of an empty sequence')

    evoc_fails = mock.MagicMock()
    evoc_fails.return_value.fit_predict.side_effect = evoc_raises
    plusplus = _kmeans._kmeans_plusplus
    lloyd = _kmeans._kmeans_single_lloyd

    def recording_plusplus(*args, **kwargs):
        record('k-means++ start')
        return plusplus(*args, **kwargs)

    def recording_lloyd(*args, **kwargs):
        record('lloyd')
        if lloyd_raises:
            raise LloydFails('raised inside the Lloyd steps')
        return lloyd(*args, **kwargs)

    facts = {}
    with mock.patch('evoc.EVoC', evoc_fails), \
            mock.patch.object(sklearn.cluster, 'KMeans', RecordingKMeans), \
            mock.patch.object(sklearn.cluster, 'AgglomerativeClustering', RecordingWard), \
            mock.patch.object(_kmeans, '_kmeans_plusplus', recording_plusplus), \
            mock.patch.object(_kmeans, '_kmeans_single_lloyd', recording_lloyd):
        layers = numerical_stages._cluster(vectors, seed, facts)
    assert facts['fallback'] is True, facts
    assert len(RecordingKMeans.fits) == 1, RecordingKMeans.fits
    return [np.asarray(layer) for layer in layers], RecordingKMeans.fits[0]


def digest(fit):
    h = hashlib.sha256()
    h.update(np.ascontiguousarray(fit['labels'], dtype=np.int64).tobytes())
    h.update(np.ascontiguousarray(fit['centres'], dtype=np.float64).tobytes())
    return h.hexdigest()


def digests_at(threads):
    """The fallback's digest on each generated input, with every OpenMP and
    BLAS library configured at the given count around the run."""
    out = {}
    with threadpool_limits(limits=threads):
        for name, vectors in (('generated', generated_vectors()),
                              ('near duplicates', near_duplicate_vectors())):
            _, fit = run_fallback(vectors)
            out[name] = digest(fit)
    return out


class KMeansFallbackThreads(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.vectors = generated_vectors()

    def assert_counts(self, counts, expected, where):
        """Every library in expected (path: (pool, threads)) is loaded at this
        point and configured at its expected threads."""
        wrong = [f'{pool} library {path} is not loaded' if path not in counts else
                 f'{pool} library {path} is configured at {counts[path][1]} threads, not {threads}'
                 for path, (pool, threads) in sorted(expected.items(), key=lambda item: (item[1][0], item[0]))
                 if counts.get(path) != (pool, threads)]
        if wrong:
            self.fail(f'{where}: ' + '; '.join(wrong))

    @staticmethod
    def at_threads(libraries, threads):
        return {path: (pool, threads) for path, (pool, _) in libraries.items()}

    def run_recorded(self, lloyd_raises=False):
        """One fallback run with every OpenMP and BLAS library configured at
        OUTER_THREADS around it. Returns the recorder, the counts when EVōC
        raised (path: (pool, threads)), just before the fallback, and the
        layers and fit (None when the Lloyd steps raised).

        A library can be loaded during the run, before the fallback (another
        OpenMP runtime, say): the fallback's limit covers every library loaded
        when it starts, so the counts when EVōC raised are what must be one
        inside the KMeans call and back again after it."""
        record = Recorder()
        with threadpool_limits(limits=OUTER_THREADS):
            record('caller before')
            if lloyd_raises:
                with self.assertRaises(LloydFails):
                    run_fallback(self.vectors, record=record, lloyd_raises=True)
                result = None
            else:
                result = run_fallback(self.vectors, record=record)
            record('caller after')
        [caller_before] = record.at('caller before')
        for pool in POOLS:
            self.assertIn(pool, [p for p, _ in caller_before.values()],
                          f'no {pool} library loaded before the fallback: {caller_before}')
        outer = self.at_threads(caller_before, OUTER_THREADS)
        self.assert_counts(caller_before, outer, 'before the fallback')
        [before] = record.at('evoc raises')
        self.assert_counts(before, outer, 'when EVōC raised, before the KMeans call')
        return record, before, result

    def test_the_kmeans_call_runs_with_both_pools_at_one_thread_and_nothing_else_does(self):
        record, before, (layers, fit) = self.run_recorded()
        one = self.at_threads(before, 1)
        [inside] = record.at('kmeans call')
        self.assert_counts(inside, one, 'inside the KMeans call')
        [start] = record.at('k-means++ start')
        self.assert_counts(start, one, 'inside the k-means++ start')
        for lloyd in record.at('lloyd'):
            self.assert_counts(lloyd, one, 'inside the Lloyd steps')
        self.assertEqual(fit['n_threads'], 1, fit)
        wards = record.at('ward fit')
        self.assertEqual(len(wards), 2, record.points)
        for i, ward in enumerate(wards, 1):
            self.assert_counts(ward, before, f'at Ward fit {i}')
        [after] = record.at('caller after')
        self.assert_counts(after, before, 'after the fallback')
        self.assertEqual(len(layers), 3)
        np.testing.assert_array_equal(layers[0], fit['labels'])
        self.assertEqual(sorted(np.unique(fit['labels']).tolist()), [0, 1, 2, 3, 4])

    def test_the_counts_are_back_after_an_error_inside_the_kmeans_call(self):
        record, before, _ = self.run_recorded(lloyd_raises=True)
        [lloyd] = record.at('lloyd')
        self.assert_counts(lloyd, self.at_threads(before, 1), 'inside the Lloyd steps, before the error')
        self.assertEqual(record.at('ward fit'), [], 'the Ward fits ran after the error')
        [after] = record.at('caller after')
        self.assert_counts(after, before, 'after the error')

    def test_two_runs_in_one_process_give_identical_labels_and_centres(self):
        _, _, (first_layers, first) = self.run_recorded()
        _, _, (second_layers, second) = self.run_recorded()
        np.testing.assert_array_equal(first['labels'], second['labels'])
        self.assertEqual(first['centres'].tobytes(), second['centres'].tobytes())
        for a, b in zip(first_layers, second_layers):
            np.testing.assert_array_equal(a, b)

    def test_fresh_processes_at_one_and_six_threads_give_the_same_labels_and_centres(self):
        here = digests_at(OUTER_THREADS)
        env = dict(os.environ, PYTHONPATH=os.pathsep.join(
            [str(DELPHI), str(DELPHI / 'umap_narrative'), os.environ.get('PYTHONPATH', '')]))
        children = {}
        for threads in (1, 6):
            done = subprocess.run([sys.executable, __file__, '--fallback-digests', str(threads)], env=env,
                                  capture_output=True, text=True, timeout=600)
            self.assertEqual(done.returncode, 0, done.stderr[-4000:])
            children[threads] = json.loads(done.stdout.strip().splitlines()[-1])
        self.assertEqual(children[1], here, 'one thread in a fresh process against four here')
        self.assertEqual(children[6], here, 'six threads in a fresh process against four here')


def stub_evoc():
    """A fresh process needs only the fallback, so it gets a stand-in EVōC
    module instead of importing EVōC (whose Numba compilation is most of a
    fresh process's time); run_fallback makes its EVoC fail as before."""
    import types
    evoc = types.ModuleType('evoc')
    clustering = types.ModuleType('evoc.clustering')
    clustering.knn_graph = lambda *args, **kwargs: None
    knn_graph = types.ModuleType('evoc.knn_graph')
    knn_graph.make_forest = lambda *args, **kwargs: None
    evoc.clustering = clustering
    evoc.EVoC = None
    sys.modules.update({'evoc': evoc, 'evoc.clustering': clustering, 'evoc.knn_graph': knn_graph})


if __name__ == '__main__':
    if sys.argv[1:2] == ['--fallback-digests']:
        stub_evoc()
        print(json.dumps(digests_at(int(sys.argv[2]))))
    else:
        unittest.main()
