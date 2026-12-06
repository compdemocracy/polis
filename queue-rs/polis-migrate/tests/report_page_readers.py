#!/usr/bin/env python3
"""The two page logins inherit exactly the reads used by their Rust stores."""
import subprocess
import unittest

import prove as p

DB = 'report_page_readers_test'
REPORT = 'polis_topic_report_page_reader'
BLOCS = 'polis_blocs_page_reader'
UP = '000060_add_report_page_readers.sql'
DOWN = '000060_remove_report_page_readers.sql'


class ReportPageReaders(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        p.sql('postgres', f'CREATE DATABASE {DB}')
        cls.addClassCleanup(p.sql, 'postgres', f'DROP DATABASE {DB} WITH (FORCE)')
        p.runner(DB, 'deploy')

    def check_login(self, role, functions):
        login = role + '_test'
        p.sql(DB, f'CREATE ROLE {login} LOGIN IN ROLE {role}')
        self.addCleanup(p.sql, DB, f'DROP ROLE {login}')

        # Check effective privileges as the login, including inherited and
        # PUBLIC rights. Scan columns as table ACLs alone miss column grants.
        def read(query):
            result = subprocess.run(
                p.COMPOSE + ['exec', '-T', 'postgres', 'psql', '-XqAt',
                             '-v', 'ON_ERROR_STOP=1', '-v', 'VERBOSITY=verbose',
                             '-U', login, '-d', DB],
                input=query, text=True, capture_output=True, check=False)
            if result.returncode:
                raise AssertionError(result.stderr)
            return result.stdout.splitlines()

        self.assertEqual(read("""
            SELECT roleid::regrole FROM pg_auth_members
            WHERE member=current_user::regrole ORDER BY 1
        """), [role])
        self.assertEqual(read(f"""
            SELECT rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole OR
                   rolreplication OR rolbypassrls OR EXISTS (
                     SELECT FROM pg_auth_members WHERE member=r.oid)
            FROM pg_roles r WHERE rolname='{role}'
        """), ['f'])
        columns = {
            # The runner grants PUBLIC read access to its release receipts.
            'migrations': 'name checksum recorded_by status recorded_at legacy_completed_at compat',
            'reports': 'report_id zid',
            'conversations': 'zid strict_moderation',
            'comments': 'zid tid active velocity mod',
            'votes': 'zid',
            'delphi_result_publications': 'env zid scope_key artifact_id job_id',
            'delphi_result_jobs': 'env job_id conversation_id status job_type job_config',
        }
        if role == REPORT:
            columns['delphi_result_jobs'] += ' created_at'
        self.assertEqual(set(read("""
            SELECT c.relname || '.' || a.attname
            FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid
            WHERE c.relnamespace='public'::regnamespace AND c.relkind IN ('r','p','v','m','f')
              AND a.attnum>0 AND NOT a.attisdropped
              AND has_column_privilege(c.oid,a.attnum,'SELECT')
        """)), {f'{table}.{col}' for table, cols in columns.items() for col in cols.split()})
        self.assertEqual(read("""
            SELECT relname FROM pg_class WHERE relnamespace='public'::regnamespace AND (
              (relkind IN ('r','p','v','m','f') AND (
                has_table_privilege(oid,'INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER,REFERENCES,MAINTAIN')
                OR has_any_column_privilege(oid,'INSERT,UPDATE,REFERENCES')))
              OR (relkind='S' AND has_sequence_privilege(oid,'USAGE,UPDATE')))
        """), [])
        self.assertEqual(read("SELECT has_schema_privilege('public','CREATE')"), ['f'])

        # pd_writer_json is the existing PUBLIC, immutable JSON formatter.
        # Check every queue-owned signature and every public-schema definer.
        self.assertEqual(set(read("""
            SELECT oid::regprocedure FROM pg_proc WHERE pronamespace='public'::regnamespace
              AND (proowner='polis_queue_owner'::regrole OR prosecdef)
              AND has_function_privilege(oid,'EXECUTE')
        """)), {'pd_writer_json(jsonb)', 'pd_result_artifact_wire(text,uuid,text)', *functions})
        for query in ('SELECT vote FROM votes', 'SELECT pid FROM participants',
                      'SELECT txt FROM comments', 'DELETE FROM reports WHERE false'):
            with self.subTest(login=login, query=query):
                with self.assertRaisesRegex(AssertionError, '42501'):
                    read(query)

    def test_report_login(self):
        self.check_login(REPORT, ['pd_topic_report_atom(text,uuid)'])

    def test_blocs_login(self):
        self.check_login(BLOCS, ['pd_blocs_metadata(text,uuid)', 'pd_run_record(text,uuid)'])

    def test_reversal_refusal_and_concurrent_writes(self):
        p.sql(DB, (p.MIG / 'down' / DOWN).read_text())
        self.assertEqual(p.sql(DB, f"SELECT to_regrole('{REPORT}') IS NULL AND to_regrole('{BLOCS}') IS NULL"), 't')
        self.assertEqual(p.sql(DB, f"SELECT compat FROM migrations WHERE name='{UP}'"), 'additive')
        p.sql(DB, f"DELETE FROM migrations WHERE name='{UP}'")

        # The second role collides after the first CREATE. Each refusal must
        # leave the first role absent and the colliding role intact.
        p.sql(DB, f'CREATE ROLE {BLOCS} NOLOGIN')
        try:
            marker = 'created by migration 000060_add_report_page_readers'
            for change in (
                '',
                f"COMMENT ON ROLE {BLOCS} IS '{marker}'; ALTER ROLE {BLOCS} LOGIN",
                f'ALTER ROLE {BLOCS} NOLOGIN; GRANT polis_queue_executor TO {BLOCS}',
            ):
                if change:
                    p.sql(DB, change)
                self.assertIn('SQLSTATE P0001', p.runner(DB, 'apply', ok=False).stderr)
                self.assertEqual(p.sql(DB, f"SELECT to_regrole('{REPORT}') IS NULL AND to_regrole('{BLOCS}') IS NOT NULL"), 't')
        finally:
            p.sql(DB, f'DROP ROLE {BLOCS}')

        # Real DML without storing or modifying any vote value. Keep both
        # RowExclusiveLocks while the complete release runner applies the up.
        cmd = p.COMPOSE + ['exec', '-T', 'postgres', 'psql', '-XqAt', '-v',
                           'ON_ERROR_STOP=1', '-U', 'postgres', '-d', DB]
        with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as writer:
            writer.stdin.write("""BEGIN;
                DELETE FROM votes WHERE false;
                DELETE FROM comments WHERE false;
                SELECT count(*) FROM pg_locks WHERE pid=pg_backend_pid() AND granted
                  AND mode='RowExclusiveLock' AND relation IN ('votes'::regclass,'comments'::regclass);
            """)
            writer.stdin.flush()
            try:
                self.assertEqual(writer.stdout.readline().strip(), '2')
                self.assertIn('applied 1 migration(s)', p.runner(DB, 'apply').stdout)
            finally:
                writer.communicate('ROLLBACK;\n', timeout=10)
        self.assertEqual(writer.returncode, 0)
        p.runner(DB, 'check')
        print('PASS migration committed while votes and comments held RowExclusiveLock', flush=True)


if __name__ == '__main__':
    unittest.main()
