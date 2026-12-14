"""The Delphi shard combine reads the latest run attempt of each shard.

A re-run of a failed shard on hosted CI uploads a second artifact for that
shard; GitHub keeps both, and the download returns them in no useful order
(artifact ids do not grow with time). These tests lay out two attempts' result
directories and run ci/local/delphi_python_results.py the way
ci/local/delphi-python.sh combine does: `latest`, then `combine` on what it kept.
Standard library only: `python3 ci/tests/test_delphi_python_results.py`.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'local' / 'delphi_python_results.py'
SHARDS = 3


def shard_dir(root, name, index, counts, attempt=None, job_id=None):
    """One downloaded shard artifact: manifest, pytest counts, results and,
    on hosted CI, attempt.json."""
    d = Path(root) / name
    d.mkdir(parents=True)
    tests = [f't{index}_{k}' for k in range(4)]
    collected = [f't{i}_{k}' for i in range(1, SHARDS + 1) for k in range(4)]
    (d / 'manifest.json').write_text(json.dumps({
        'shard': f'{index}/{SHARDS}', 'collected': collected, 'selected': tests,
        'units': {t: f'u{index}' for t in tests}, 'serial': []}))
    (d / 'results-parallel.jsonl.counts.json').write_text(json.dumps(counts))
    (d / 'results-parallel.jsonl').write_text(
        ''.join(json.dumps({'nodeid': t, 'duration': 1.0}) + '\n' for t in tests))
    if attempt is not None:
        (d / 'attempt.json').write_text(json.dumps({
            'shard': f'{index}/{SHARDS}', 'run_id': '39203156719',
            'run_attempt': attempt, 'job_id': job_id}))
    return str(d)


def run(*args, env=None):
    return subprocess.run([sys.executable, str(SCRIPT), *args], capture_output=True,
                          text=True, env={**os.environ, **(env or {})})


class LatestAttempt(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        passed = {'passed': 4}
        self.s1 = shard_dir(self.root, 'delphi-shard-1-attempt-1', 1, passed, 1, '101')
        self.s2 = shard_dir(self.root, 'delphi-shard-2-attempt-1', 2, passed, 1, '102')
        # Shard 3 failed two tests on attempt 1 and passed when re-run (attempt 2).
        self.stale = shard_dir(self.root, 'delphi-shard-3-attempt-1', 3,
                               {'passed': 2, 'failed': 2}, 1, '103')
        self.fresh = shard_dir(self.root, 'delphi-shard-3-attempt-2', 3, passed, 2, '203')

    def tearDown(self):
        self.tmp.cleanup()

    def latest(self, *dirs):
        r = run('latest', *dirs)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.splitlines(), r.stderr

    def test_keeps_the_rerun_whatever_order_the_download_gives(self):
        for order in ([self.s1, self.s2, self.stale, self.fresh],
                      [self.fresh, self.stale, self.s2, self.s1]):
            kept, notes = self.latest(*order)
            self.assertEqual(sorted(kept), sorted([self.s1, self.s2, self.fresh]))
            self.assertIn('shard 3/3: attempt 2 (job 203) replaces attempt 1 (job 103)', notes)

    def test_combine_of_the_kept_directories_passes_and_names_attempt_and_job(self):
        kept, _ = self.latest(self.s1, self.s2, self.stale, self.fresh)
        summary = Path(self.root) / 'step-summary.md'
        r = run('combine', '--out', str(Path(self.root) / 'combined'), *kept,
                env={'GITHUB_STEP_SUMMARY': str(summary)})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn('shard 3/3 (attempt 2, job 203): 4 tests; 4 passed, 0 failed', r.stdout)
        self.assertIn('shard 1/3 (attempt 1, job 101): 4 tests', r.stdout)
        self.assertIn('all shards: 12 of 12 collected tests; 12 passed, 0 failed', r.stdout)
        table = summary.read_text()
        self.assertIn('| 3/3 | 2 | 203 | 4 passed, 0 failed', table)
        self.assertIn('| 1/3 | 1 | 101 |', table)

    def test_the_stale_attempt_alone_still_fails_the_combine(self):
        r = run('combine', '--out', str(Path(self.root) / 'combined'),
                self.s1, self.s2, self.stale)
        self.assertEqual(r.returncode, 1)
        self.assertIn('2 failed and 0 errors across the shards', r.stderr)

    def test_local_directories_without_attempt_json_are_kept_as_they_are(self):
        local = [shard_dir(self.root, f'local-{i}', i, {'passed': 4}) for i in (1, 2, 3)]
        kept, notes = self.latest(*local)
        self.assertEqual(kept, local)
        self.assertEqual(notes, '')
        r = run('combine', '--out', str(Path(self.root) / 'combined'), *kept)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn('shard 2/3: 4 tests; 4 passed', r.stdout)

    def test_two_directories_for_one_shard_and_attempt_are_an_error(self):
        twin = shard_dir(self.root, 'twin', 3, {'passed': 4}, 2, '204')
        r = run('latest', self.s1, self.s2, self.fresh, twin)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn('shard 3/3: attempt 2 has more than one result directory', r.stderr)
        self.assertEqual(r.stdout, '')

    def test_attempt_json_naming_a_different_shard_than_the_manifest_is_an_error(self):
        Path(self.fresh, 'attempt.json').write_text(json.dumps(
            {'shard': '2/3', 'run_id': '1', 'run_attempt': 2, 'job_id': '203'}))
        r = run('combine', '--out', str(Path(self.root) / 'combined'), self.s1, self.s2, self.fresh)
        self.assertEqual(r.returncode, 1)
        self.assertIn('attempt.json names shard 2/3 but its manifest is shard 3/3', r.stderr)



class PartitionBalance(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        import importlib.util
        part_path = Path(__file__).resolve().parents[2] / 'delphi' / 'tests' / 'ci_partition.py'
        spec = importlib.util.spec_from_file_location('delphi_ci_partition', part_path)
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        cls.cp = mod

    def test_partition_covers_every_unit_deterministically(self):
        units = {f'file:tests/test_{i:02d}.py': (i % 7) + 1 for i in range(24)}
        durations = {u: (float((i * 11) % 50), 0.0, float((i * 3) % 10))
                     for i, u in enumerate(sorted(units))}
        for count in (1, 2, 3, 6):
            plan_a = self.cp.assign_shards(units, durations, count)
            plan_b = self.cp.assign_shards(dict(reversed(list(units.items()))), durations, count)
            self.assertEqual(plan_a, plan_b)
            self.assertEqual(set(plan_a), set(units))
            self.assertTrue(all(1 <= s <= count for s in plan_a.values()))
            self.assertEqual(set(plan_a.values()), set(range(1, count + 1)))

    def test_group_unit_uses_full_parallel_sum_as_single_worker_floor(self):
        self.assertEqual(self.cp.unit_floor('group:dataset-sample', 60.0, 5.0), 60.0)
        self.assertEqual(self.cp.unit_floor('file:tests/test_sample.py', 60.0, 5.0), 5.0)

    def test_unlisted_units_spread_across_distinct_shards(self):
        known = {f'file:tests/known_{i}.py': 10 for i in range(6)}
        unknown = {f'file:tests/new_{i}.py': 4 for i in range(6)}
        units = {**known, **unknown}
        durations = {u: (40.0, 0.0, 5.0) for u in known}
        plan = self.cp.assign_shards(units, durations, 6)
        unknown_shards = [plan[u] for u in unknown]
        self.assertEqual(sorted(unknown_shards), [1, 2, 3, 4, 5, 6])

    def test_tiny_serial_units_colocate_with_existing_serial_pass(self):
        units = {
            'file:tests/big_par_1.py': 20,
            'file:tests/big_par_2.py': 20,
            'file:tests/big_ser.py': 10,
            'file:tests/tiny_ser.py': 1,
        }
        durations = {
            'file:tests/big_par_1.py': (200.0, 0.0, 10.0),
            'file:tests/big_par_2.py': (200.0, 0.0, 10.0),
            'file:tests/big_ser.py': (0.0, 35.0, 0.0),
            'file:tests/tiny_ser.py': (0.0, 0.1, 0.0),
        }
        plan = self.cp.assign_shards(
            units,
            durations,
            3,
            serial_counts={'file:tests/big_ser.py': 10, 'file:tests/tiny_ser.py': 1},
        )
        self.assertEqual(plan['file:tests/tiny_ser.py'], plan['file:tests/big_ser.py'])

    def test_shard_overhead_keeps_shard_one_light_and_non_empty(self):
        units = {f'file:tests/u_{i}.py': 5 for i in range(12)}
        durations = {u: (80.0, 0.0, 5.0) for u in units}
        plan = self.cp.assign_shards(units, durations, 6, shard_overhead={1: 75.0})
        shard_counts = {s: sum(1 for v in plan.values() if v == s) for s in range(1, 7)}
        self.assertGreaterEqual(shard_counts[1], 1)
        self.assertLess(shard_counts[1], max(shard_counts.values()))

    def test_shared_worker_groups_keep_heavy_multi_run_file_ungrouped(self):
        self.assertEqual(
            self.cp.shared_worker_group_of('tests/test_embedding_reuse.py::test_a'),
            'run-pipeline',
        )
        self.assertEqual(
            self.cp.shared_worker_group_of('tests/test_shadow_comment_rules.py::test_a'),
            'run-pipeline',
        )
        self.assertEqual(
            self.cp.shared_worker_group_of('tests/job_graph/test_cluster_seed.py::ClusterSeed::test_a'),
            'cluster-seed',
        )
        self.assertEqual(
            self.cp.shared_worker_group_of('tests/test_named_runs_of_one_conversation.py::test_a'),
            '',
        )

    def test_checked_in_durations_file_loads_and_balances_six_shards(self):
        dur_path = Path(__file__).resolve().parents[1] / 'local' / 'delphi-test-durations.json'
        durations, overhead = self.cp.load_duration_table(dur_path)
        self.assertGreater(len(durations), 150)
        self.assertIn('group:run-pipeline', durations)
        self.assertIn('group:cluster-seed', durations)
        units = {u: 1 for u in durations}
        plan = self.cp.assign_shards(units, durations, 6, shard_overhead=overhead)
        self.assertEqual(set(plan), set(units))
        self.assertEqual(set(plan.values()), {1, 2, 3, 4, 5, 6})

if __name__ == '__main__':
    unittest.main()
