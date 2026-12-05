#!/usr/bin/env python3
"""Release installation, manual reversal and deploy locks on an owned cluster.

Run before other migration tests: the role down intentionally refuses grants
in another database. Uses only generated databases and no vote values.
"""
import os
from pathlib import Path
import subprocess
import time
import unittest

import prove as p

if os.environ.get('CARGO_TARGET_DIR'):
    p.BIN = Path(os.environ['CARGO_TARGET_DIR']) / 'debug/polis-migrate'

NAMES = [
    '000055_add_topic_report_family.sql',
    '000056_store_topic_report_inputs.sql',
    '000057_add_topic_report_reader.sql',
]
DOWNS = [
    '000055_remove_topic_report_family.sql',
    '000056_remove_topic_report_inputs.sql',
    '000057_remove_topic_report_reader.sql',
]
DB = 'topic_report_migration_test'
ROLE = 'polis_topic_report_reader'


class TopicReportMigrations(unittest.TestCase):
    def test_release_reversal_and_participation_locks(self):
        p.sql('postgres', f'CREATE DATABASE {DB}')
        try:
            p.runner(DB, 'deploy')
            p.runner(DB, 'check')
            before = p.sql(DB, 'SELECT row_to_json(m) FROM migrations m ORDER BY name')
            self.assertIn('applied 0 migration(s)', p.runner(DB, 'deploy').stdout)
            self.assertEqual(before, p.sql(DB, 'SELECT row_to_json(m) FROM migrations m ORDER BY name'))
            self.assertEqual(p.sql(DB, "SELECT count(*) FROM migrations WHERE name >= '000055' AND name < '000058' AND status='APPLIED' AND compat='additive'"), '3')
            self.assertEqual(p.sql(DB, f"SELECT rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls FROM pg_roles WHERE rolname='{ROLE}'"), 'f')
            self.assertEqual(p.sql(DB, f"SELECT has_column_privilege('{ROLE}','comments','txt','SELECT') AND NOT has_table_privilege('{ROLE}','comments','UPDATE') AND NOT has_column_privilege('{ROLE}','users','email','SELECT')"), 't')
            self.assertEqual(p.sql(DB, "SELECT has_function_privilege('polis_queue_executor','pd_topic_report_atom(text,uuid)','EXECUTE') AND NOT has_function_privilege('polis_topic_report_reader','pd_topic_report_atom(text,uuid)','EXECUTE')"), 't')
            print('PASS release receipts, unchanged rerun and restricted privileges', flush=True)

            # A second database reuses only the migration-owned role. Its
            # grants make DROP ROLE fail and the entire down must roll back.
            p.sql('postgres', 'CREATE DATABASE topic_report_second')
            try:
                p.runner('topic_report_second', 'deploy')
                with self.assertRaises(AssertionError):
                    p.sql(DB, (p.MIG / 'down' / DOWNS[2]).read_text())
                self.assertEqual(p.sql(DB, f"SELECT has_column_privilege('{ROLE}','comments','txt','SELECT')"), 't')
            finally:
                p.sql('postgres', 'DROP DATABASE topic_report_second WITH (FORCE)')
            print('PASS shared role reuse and atomic down refusal with other database grants', flush=True)

            for name, down in reversed(list(zip(NAMES, DOWNS))):
                p.sql(DB, (p.MIG / 'down' / down).read_text())
                # A successful manual down deliberately leaves its receipt.
                self.assertEqual(p.sql(DB, f"SELECT count(*) FROM migrations WHERE name='{name}'"), '1')
                p.sql(DB, f"DELETE FROM migrations WHERE name='{name}'")
            self.assertEqual(p.sql(DB, f"SELECT count(*) FROM pg_roles WHERE rolname='{ROLE}'"), '0')
            self.assertEqual(p.sql(DB, "SELECT to_regprocedure('pd_topic_report_atom(text,uuid)') IS NULL AND to_regprocedure('pd_topic_report_admit(text,text,uuid,integer,jsonb,text,text)') IS NULL"), 't')
            self.assertEqual(p.sql(DB, "SELECT count(*) FROM delphi_result_catalog WHERE family='Delphi_TopicReport'"), '0')
            print('PASS all three successful downs and unchanged receipts', flush=True)

            # Inspect actual locks with each up held open before COMMIT. These
            # supplemental transactions roll back; only deploy installs SQL.
            for name in NAMES:
                self.check_locks(name)
            p.sql(DB, f'CREATE ROLE {ROLE} NOLOGIN')
            try:
                refused = p.runner(DB, 'apply', ok=False)
                self.assertIn('migration 000057_add_topic_report_reader.sql failed', refused.stderr)
                self.assertIn('SQLSTATE P0001', refused.stderr)
                self.assertEqual(p.sql(DB, "SELECT count(*) FROM migrations WHERE name LIKE '000057_%'"), '0')
            finally:
                p.sql(DB, f'DROP ROLE {ROLE}')
            p.runner(DB, 'apply')
            p.runner(DB, 'check')
            print('PASS unrelated role refusal and release reapply', flush=True)
        finally:
            p.sql('postgres', f'DROP DATABASE {DB} WITH (FORCE)')
            p.sql('postgres', f'DROP ROLE IF EXISTS {ROLE}')

    def check_locks(self, name):
        body = (p.MIG / name).read_text()
        body = body[:body.rindex('COMMIT;')]
        app = 'topic_report_lock_' + name[:6]
        proc = subprocess.Popen(
            p.COMPOSE + ['exec', '-T', 'postgres', 'psql', '-X', '-v',
                         'ON_ERROR_STOP=1', '-U', 'postgres', '-d', DB],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True,
        )
        pid = None
        try:
            proc.stdin.write(f"SET application_name='{app}';\n" + body + '\nSELECT pg_sleep(60);\nROLLBACK;\n')
            proc.stdin.close()
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                pid = p.sql(DB, f"SELECT pid FROM pg_stat_activity WHERE application_name='{app}' AND wait_event='PgSleep'")
                if pid:
                    break
                if proc.poll() is not None:
                    self.fail(proc.stderr.read())
                time.sleep(.05)
            self.assertTrue(pid, 'migration did not reach the held transaction')
            # Same table locks as participation writes, acquired without waiting.
            p.sql(DB, 'BEGIN; LOCK TABLE votes,comments,participants,conversations IN ROW EXCLUSIVE MODE NOWAIT; SELECT 1 FROM comments LIMIT 1; SELECT 1 FROM votes LIMIT 1; ROLLBACK;')
            locks = p.sql(DB, f"SELECT c.relname||':'||l.mode FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE l.pid={pid} AND c.relnamespace='public'::regnamespace ORDER BY 1")
            if name.startswith('000055'):
                self.assertIn('delphi_result_catalog:RowExclusiveLock', locks)
            elif name.startswith('000056'):
                self.assertIn('math_job_inputs:ShareRowExclusiveLock', locks)
            else:
                self.assertEqual(locks, '', 'ACL changes hold no public table lock')
            print(f'PASS {name}: held transaction permits participation locks; {locks!r}', flush=True)
        finally:
            if pid:
                p.sql(DB, f'SELECT pg_cancel_backend({pid})')
            proc.wait(timeout=10)
            proc.stdout.close()
            proc.stderr.close()


if __name__ == '__main__':
    unittest.main()
