-- Manual reversal. Run as the migrating login under the runner advisory lock.
-- Other grants or database dependencies prevent DROP ROLE and roll back both
-- revocations. Remove the receipt only after a successful reversal to reapply.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
DO $$
DECLARE reader text;
BEGIN
 FOREACH reader IN ARRAY ARRAY['polis_topic_report_page_reader','polis_blocs_page_reader'] LOOP
  IF shobj_description((SELECT oid FROM pg_roles WHERE rolname=reader),'pg_authid')
   IS DISTINCT FROM 'created by migration 000060_add_report_page_readers' THEN
   RAISE EXCEPTION '% is not owned by this migration',reader;
  END IF;
 END LOOP;
END $$;
REVOKE USAGE ON SCHEMA public FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(report_id,zid) ON public.reports FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(zid,strict_moderation) ON public.conversations FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(zid,tid,active,velocity,mod) ON public.comments FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(zid) ON public.votes FROM polis_topic_report_page_reader, polis_blocs_page_reader;
SET LOCAL ROLE polis_queue_owner;
REVOKE SELECT(env,zid,scope_key,artifact_id,job_id) ON public.delphi_result_publications FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(env,job_id,conversation_id,status,job_type,job_config) ON public.delphi_result_jobs FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE SELECT(created_at) ON public.delphi_result_jobs FROM polis_topic_report_page_reader;
REVOKE EXECUTE ON FUNCTION public.pd_result_artifact_wire(text,uuid,text) FROM polis_topic_report_page_reader, polis_blocs_page_reader;
REVOKE EXECUTE ON FUNCTION public.pd_topic_report_atom(text,uuid) FROM polis_topic_report_page_reader;
REVOKE EXECUTE ON FUNCTION public.pd_blocs_metadata(text,uuid), public.pd_run_record(text,uuid) FROM polis_blocs_page_reader;
RESET ROLE;
DROP ROLE polis_topic_report_page_reader, polis_blocs_page_reader;
COMMIT;
