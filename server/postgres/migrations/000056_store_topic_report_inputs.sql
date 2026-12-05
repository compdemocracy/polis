-- 000056_store_topic_report_inputs.sql
-- Applied under the migration runner advisory lock; manual down only.
-- The queue's inline frame has a 2 KiB URI limit. Keep report atoms in the
-- existing content-addressed input store, with only their digest in the job.
-- No new table. These functions expose only a report job's own input, not
-- other math inputs. Put and admission commit together or neither does.
-- CREATE TRIGGER briefly locks math_job_inputs (not a participation table).
-- SHARE ROW EXCLUSIVE on math_job_inputs lasts until COMMIT; its writers
-- wait, its readers continue. Function validation can read delphi_jobs and
-- math_job_inputs (ACCESS SHARE). No participation table is locked by this
-- migration. lock_timeout bounds each lock wait at 200 ms, not lock holding
-- time; the runner bounds the transaction and statements at five minutes.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
CREATE FUNCTION public.pd_topic_report_admit(p_env text,p_key text,p_source uuid,p_zid integer,p_spec jsonb,p_wire text,p_code text)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE reply jsonb; digest text;
BEGIN
 digest=encode(sha256(convert_to(p_wire,'UTF8')),'hex');
 IF p_wire IS NULL OR octet_length(p_wire)>524288
 OR p_spec->>'operation' IS DISTINCT FROM 'topic_report_numbers'
 OR p_spec#>>'{atom,schema}' IS DISTINCT FROM 'polis-topic-report.inputs/1'
 OR p_spec#>>'{atom,sha256}' IS DISTINCT FROM digest
 OR p_spec#>'{atom,wire}' IS NOT NULL
 OR left(p_wire,length('{"schema":"polis-topic-report.inputs/1","inputs":')) IS DISTINCT FROM '{"schema":"polis-topic-report.inputs/1","inputs":'
 OR p_wire::jsonb#>>'{inputs,run,job_id}' IS DISTINCT FROM p_source::text
 THEN RAISE EXCEPTION 'invalid topic report atom'; END IF;
 reply=public.pd_derived_admit(p_env,p_key,p_source,p_zid,p_spec,p_code);
 IF reply->>'outcome' IN ('enqueued','existing') THEN
  INSERT INTO public.math_job_inputs(env,zid,digest,body)
   VALUES(p_env,p_zid,digest,convert_to(p_wire,'UTF8')) ON CONFLICT DO NOTHING;
 END IF;
 RETURN reply;
END $$;
CREATE FUNCTION public.pd_topic_report_atom(p_env text,p_job uuid)
RETURNS text LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
 SELECT convert_from(i.body,'UTF8') FROM public.delphi_jobs j
 JOIN public.math_job_inputs i ON i.env=j.env AND i.zid=j.zid
  AND i.digest=j.config_effective#>>'{derived,atom,sha256}'
 WHERE j.env=p_env AND j.job_id=p_job
  AND j.config_effective#>>'{derived,operation}'='topic_report_numbers'
  AND j.config_effective#>>'{derived,atom,schema}'='polis-topic-report.inputs/1'
  AND octet_length(i.body)<=524288
  AND substring(i.body FROM 1 FOR length('{"schema":"polis-topic-report.inputs/1","inputs":'))
   =convert_to('{"schema":"polis-topic-report.inputs/1","inputs":','UTF8')
$$;
CREATE FUNCTION public.pd_topic_report_keep_atom()
RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 -- Report atoms are immutable, even if their jobs are later removed. This
 -- byte prefix is enforced at admission; other kinds' inputs stay unchanged.
 -- No job-table query or caller privilege is needed, and no delete/admit race
 -- can remove a report atom between the reference check and COMMIT.
 IF substring(OLD.body FROM 1 FOR length('{"schema":"polis-topic-report.inputs/1","inputs":'))
   =convert_to('{"schema":"polis-topic-report.inputs/1","inputs":','UTF8') THEN
  RAISE EXCEPTION 'topic report inputs are immutable';
 END IF;
 IF TG_OP='UPDATE' THEN RETURN NEW; END IF;
 RETURN OLD;
END $$;
CREATE TRIGGER topic_report_keep_atom BEFORE UPDATE OR DELETE ON public.math_job_inputs
 FOR EACH ROW EXECUTE FUNCTION public.pd_topic_report_keep_atom();
REVOKE ALL ON FUNCTION public.pd_topic_report_admit(text,text,uuid,integer,jsonb,text,text),
 public.pd_topic_report_atom(text,uuid),public.pd_topic_report_keep_atom() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.pd_topic_report_admit(text,text,uuid,integer,jsonb,text,text),
 public.pd_topic_report_atom(text,uuid) TO polis_queue_executor;
COMMIT;
