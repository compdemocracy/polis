#!/usr/bin/env python3
"""Exercise the real renderer and templates with split and legacy upstreams."""
import itertools
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent


class ParticipationRouting(unittest.TestCase):
    def render(self, routes, upstream=''):
        with tempfile.TemporaryDirectory() as tmp:
            script = Path(tmp) / 'render.sh'
            script.write_text((ROOT / 'render-rust-api.sh').read_text().replace(
                '/etc/nginx/rust-api-templates', str(ROOT / 'rust-api')))
            out = Path(tmp) / 'out'
            env = dict(os.environ, RUST_API_ROUTES=routes, RUST_API_UPSTREAM='general:5100',
                       RUST_API_PARTICIPATION_UPSTREAM=upstream)
            proc = subprocess.run(['sh', str(script), str(out)], env=env,
                                  capture_output=True, text=True, timeout=10)
            return proc, (out / 'upstreams.conf').read_text(), (out / 'locations.conf').read_text()

    def test_all_participation_combinations_preserve_locations_and_split_only_their_maps(self):
        names = ['comments', 'nextComment', 'votesRead', 'postVotes', 'postComments']
        slow = 'pca2,reportComments,delphiTopicMap'
        for selected in itertools.product([False, True], repeat=len(names)):
            routes = slow + ',' + ','.join(n for n, on in zip(names, selected) if on)
            with self.subTest(routes=routes):
                old, before, locations = self.render(routes)
                new, after, split_locations = self.render(routes, 'polis-api-participation:5103')
                self.assertEqual(old.returncode, 0, old.stderr)
                self.assertEqual(new.returncode, 0, new.stderr)
                self.assertEqual(locations, split_locations)
                self.assertEqual(before, after.replace('polis-api-participation:5103', 'general:5100'))
                for path in ['/api/v3/math/pca2', '/api/v3/comments/report', '/api/v3/delphi/topicMap']:
                    self.assertIn(path + ' general:5100;', after)
                for name, path in [('comments', '/api/v3/comments'), ('nextComment', '/api/v3/nextComment'),
                                   ('votesRead', '/api/v3/votes/me'), ('postVotes', '/api/v3/votes'),
                                   ('postComments', '/api/v3/comments')]:
                    if name in routes.split(','):
                        self.assertIn(path + ' polis-api-participation:5103;', after)

    def test_invalid_selector_cannot_alias_general_or_inject_config(self):
        for value in ['polis-api:5100', 'general:5100', 'polis-api-participation:5103; bad', 'typo']:
            with self.subTest(value=value):
                proc, upstreams, locations = self.render('comments,postVotes', value)
                self.assertNotEqual(proc.returncode, 0)
                self.assertEqual(upstreams, '')
                self.assertEqual(locations, '')

    def test_setting_alone_selects_no_routes(self):
        proc, upstreams, locations = self.render('', 'polis-api-participation:5103')
        self.assertEqual(proc.returncode, 0)
        self.assertEqual((upstreams, locations), ('', ''))


if __name__ == '__main__':
    unittest.main()
