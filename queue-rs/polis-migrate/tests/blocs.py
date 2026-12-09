#!/usr/bin/env python3
"""Blocs release migration, restricted access, immutable inputs and down path."""
import unittest
import topic_report as t
import prove as p

NAME = '000058_store_blocs_inputs.sql'
DOWN = '000058_remove_blocs_inputs.sql'
DB = t.DB


class BlocsMigration(t.TopicReportMigrations):
    def test_release_reversal_and_participation_locks(self):
        p.sql('postgres', f'CREATE DATABASE {DB}')
        try:
            p.runner(DB, 'deploy')
            p.runner(DB, 'check')
            unchanged_functions = p.sql(DB, "SELECT oid::regprocedure::text||':'||pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace='public'::regnamespace AND prokind='f' AND proname NOT LIKE 'pd_blocs_%' ORDER BY oid::regprocedure::text")
            history = p.sql(DB, 'SELECT row_to_json(m) FROM migrations m ORDER BY name')
            self.assertIn('applied 0 migration(s)', p.runner(DB, 'deploy').stdout)
            self.assertEqual(history, p.sql(DB, 'SELECT row_to_json(m) FROM migrations m ORDER BY name'))
            self.assertEqual(p.sql(DB, f"SELECT compat FROM migrations WHERE name='{NAME}' AND status='APPLIED'"), 'additive')
            signatures = [
                'pd_blocs_admit(text,text,uuid,integer,jsonb,text,text)',
                'pd_blocs_atom(text,uuid)', 'pd_blocs_metadata(text,uuid)',
            ]
            for signature in signatures:
                self.assertEqual(p.sql(DB, f"SELECT proowner::regrole::text||':'||prosecdef::text||':'||array_to_string(proconfig,',') FROM pg_proc WHERE oid='{signature}'::regprocedure"), 'polis_queue_owner:true:search_path=pg_catalog, pg_temp')
                self.assertEqual(p.sql(DB, f"SELECT has_function_privilege('polis_queue_executor','{signature}','EXECUTE') AND NOT has_function_privilege('polis_topic_report_reader','{signature}','EXECUTE') AND NOT EXISTS(SELECT FROM pg_proc p,LATERAL aclexplode(p.proacl) a WHERE p.oid='{signature}'::regprocedure AND a.grantee=0)"), 't')
            self.assertEqual(p.sql(DB, "SELECT has_table_privilege('polis_queue_executor','math_job_inputs','SELECT') OR has_table_privilege('polis_queue_executor','math_job_inputs','INSERT')"), 'f')
            self.assertEqual(p.sql(DB, "SELECT count(*) FROM delphi_result_catalog WHERE family='Delphi_Blocs' AND key_spec='[[\"conversation_id\",\"S\"],[\"part\",\"S\"]]'::jsonb"), '1')
            print('PASS release receipts, exact ownership/search path/EXECUTE scope and no table access', flush=True)
            # Prefix protection does not require an existing job and applies to
            # every role with input DELETE/UPDATE rights. Other atoms still work.
            p.sql(DB, "SET ROLE polis_queue_owner; INSERT INTO math_job_inputs(env,zid,digest,body) SELECT 'test',7,encode(sha256(body),'hex'),body FROM (SELECT convert_to('{\"schema\":\"polis-blocs.inputs/1\",\"inputs\":{}}','UTF8') AS body) atom; RESET ROLE;")
            for query in ["DELETE FROM math_job_inputs", "UPDATE math_job_inputs SET body=convert_to('other','UTF8')"]:
                with self.assertRaises(AssertionError):
                    p.sql(DB, query)
            self.assertEqual(p.sql(DB, 'SELECT count(*) FROM math_job_inputs'), '1')
            p.sql(DB, (p.MIG / 'down' / DOWN).read_text())
            self.assertEqual(p.sql(DB, 'SELECT count(*) FROM math_job_inputs'), '1', 'down retains private bytes')
            self.assertEqual(p.sql(DB, "SELECT to_regprocedure('pd_blocs_atom(text,uuid)') IS NULL AND NOT EXISTS(SELECT FROM delphi_result_catalog WHERE family='Delphi_Blocs')"), 't')
            self.assertEqual(unchanged_functions, p.sql(DB, "SELECT oid::regprocedure::text||':'||pg_get_functiondef(oid) FROM pg_proc WHERE pronamespace='public'::regnamespace AND prokind='f' AND proname NOT LIKE 'pd_blocs_%' ORDER BY oid::regprocedure::text"))
            p.sql(DB, f"DELETE FROM migrations WHERE name='{NAME}'")
            # Reuse the held-transaction check, including actual NOWAIT locks.
            self.check_locks(NAME)
            p.runner(DB, 'apply')
            p.runner(DB, 'check')
            with self.assertRaises(AssertionError):
                p.sql(DB, 'DELETE FROM math_job_inputs')
            print('PASS up/down/up, retained immutable bytes and held-transaction participation checks', flush=True)
        finally:
            p.sql('postgres', f'DROP DATABASE {DB} WITH (FORCE)')

    def check_locks(self, name):
        # Parent helper's expected lock branch recognizes the input migration.
        # Keep a local wrapper path for that branch without modifying SQL files.
        import subprocess
        import time
        body = (p.MIG / name).read_text()
        body = body[:body.rindex('COMMIT;')]
        proc = subprocess.Popen(p.COMPOSE + ['exec', '-T', 'postgres', 'psql', '-X', '-v', 'ON_ERROR_STOP=1', '-U', 'postgres', '-d', DB], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        pid = None
        try:
            proc.stdin.write("SET application_name='blocs_migration_lock';\n" + body + '\nSELECT pg_sleep(60);\nROLLBACK;\n')
            proc.stdin.close()
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                pid = p.sql(DB, "SELECT pid FROM pg_stat_activity WHERE application_name='blocs_migration_lock' AND wait_event='PgSleep'")
                if pid:
                    break
                if proc.poll() is not None:
                    self.fail(proc.stderr.read())
                time.sleep(.05)
            self.assertTrue(pid)
            p.sql(DB, 'BEGIN; LOCK TABLE votes,comments,participants,conversations IN ROW EXCLUSIVE MODE NOWAIT; SELECT 1 FROM comments LIMIT 1; SELECT 1 FROM votes LIMIT 1; ROLLBACK;')
            locks = p.sql(DB, f"SELECT c.relname||':'||l.mode FROM pg_locks l JOIN pg_class c ON c.oid=l.relation WHERE l.pid={pid} AND c.relnamespace='public'::regnamespace ORDER BY 1")
            self.assertIn('math_job_inputs:ShareRowExclusiveLock', locks)
            self.assertIn('delphi_result_catalog:RowExclusiveLock', locks)
            print(f'PASS held transaction locks: {locks!r}', flush=True)
        finally:
            if pid:
                p.sql(DB, f'SELECT pg_cancel_backend({pid})')
            proc.wait(timeout=10)
            proc.stdout.close()
            proc.stderr.close()


if __name__ == '__main__':
    unittest.main()
