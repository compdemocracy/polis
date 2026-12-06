-- 000060_add_report_page_readers.sql
-- Applied under the migration runner advisory lock. Manual down only.
-- CREATE ROLE writes pg_authid and pg_auth_members (ROW EXCLUSIVE).
-- COMMENT locks the role object (SHARE UPDATE EXCLUSIVE) and writes
-- pg_shdescription (ROW EXCLUSIVE). GRANT USAGE locks pg_namespace, column
-- SELECT locks pg_class and pg_attribute, and EXECUTE locks pg_proc, all
-- ROW EXCLUSIVE on the catalogs. SET LOCAL changes only session settings.
-- No public relation lock is held to COMMIT. Participation reads and writes
-- continue. Each lock wait is bounded at 200 ms, and the runner bounds
-- statements and the transaction at five minutes.
BEGIN;
SET LOCAL lock_timeout='200ms';
DO $$
DECLARE
 reader text;
 marker constant text := 'created by migration 000060_add_report_page_readers';
BEGIN
 FOREACH reader IN ARRAY ARRAY['polis_topic_report_page_reader','polis_blocs_page_reader'] LOOP
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname=reader) THEN
   EXECUTE format('CREATE ROLE %I NOLOGIN',reader);
   EXECUTE format('COMMENT ON ROLE %I IS %L',reader,marker);
  ELSIF EXISTS (SELECT FROM pg_roles WHERE rolname=reader AND
    (rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls
     OR shobj_description(oid,'pg_authid') IS DISTINCT FROM marker))
   OR EXISTS (SELECT FROM pg_auth_members WHERE member=reader::regrole) THEN
   RAISE EXCEPTION '% is not the migration-owned read-only role',reader;
  END IF;
 END LOOP;
END $$;

GRANT USAGE ON SCHEMA public TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(report_id,zid) ON public.reports TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(zid,strict_moderation) ON public.conversations TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(zid,tid,active,velocity,mod) ON public.comments TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(zid) ON public.votes TO polis_topic_report_page_reader, polis_blocs_page_reader;

SET LOCAL ROLE polis_queue_owner;
GRANT SELECT(env,zid,scope_key,artifact_id,job_id) ON public.delphi_result_publications TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(env,job_id,conversation_id,status,job_type,job_config) ON public.delphi_result_jobs TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT SELECT(created_at) ON public.delphi_result_jobs TO polis_topic_report_page_reader;
GRANT EXECUTE ON FUNCTION public.pd_result_artifact_wire(text,uuid,text) TO polis_topic_report_page_reader, polis_blocs_page_reader;
GRANT EXECUTE ON FUNCTION public.pd_topic_report_atom(text,uuid) TO polis_topic_report_page_reader;
GRANT EXECUTE ON FUNCTION public.pd_blocs_metadata(text,uuid), public.pd_run_record(text,uuid) TO polis_blocs_page_reader;
COMMIT;
