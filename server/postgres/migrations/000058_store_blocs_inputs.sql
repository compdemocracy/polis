-- 000058_store_blocs_inputs.sql
-- Applied under the migration runner advisory lock; manual down only.
-- The queue's inline frame has a 2 KiB URI limit. Keep blocs atoms in the
-- existing content-addressed input store, with only their digest in the job.
-- No new table. These functions expose only a blocs job's own input, not
-- other math inputs. Put and admission commit together or neither does.
-- The catalog INSERT takes ROW EXCLUSIVE until COMMIT.
-- CREATE TRIGGER briefly locks math_job_inputs (not a participation table).
-- SHARE ROW EXCLUSIVE on math_job_inputs lasts until COMMIT; its writers
-- wait, its readers continue. Function validation can read delphi_jobs and
-- math_job_inputs (ACCESS SHARE). No participation table is locked by this
-- migration. lock_timeout bounds each lock wait at 200 ms, not lock holding
-- time; the runner bounds the transaction and statements at five minutes.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
INSERT INTO public.delphi_result_catalog VALUES
 ('Delphi_Blocs','[["conversation_id", "S"], ["part", "S"]]'::jsonb);
CREATE FUNCTION public.pd_blocs_admit(p_env text,p_key text,p_source uuid,p_zid integer,p_spec jsonb,p_wire text,p_code text)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE reply jsonb; digest text;
BEGIN
 digest=encode(sha256(convert_to(p_wire,'UTF8')),'hex');
 IF p_wire IS NULL OR octet_length(p_wire)>8388608
 OR p_spec->>'schema' IS DISTINCT FROM 'polis-derived/1'
 OR p_spec->>'env' IS DISTINCT FROM p_env
 OR p_spec->>'key' IS DISTINCT FROM p_key
 OR p_spec->>'version' IS DISTINCT FROM '1'
 OR p_spec#>>'{source,job_id}' IS DISTINCT FROM p_source::text
 OR p_spec#>>'{source,conversation_id}' IS DISTINCT FROM p_zid::text
 OR p_spec->>'operation' IS DISTINCT FROM 'blocs_numbers'
 OR p_spec#>>'{atom,schema}' IS DISTINCT FROM 'polis-blocs.inputs/1'
 OR p_spec#>>'{atom,sha256}' IS DISTINCT FROM digest
 OR p_spec#>'{atom,wire}' IS NOT NULL
 OR left(p_wire,length('{"schema":"polis-blocs.inputs/1","inputs":')) IS DISTINCT FROM '{"schema":"polis-blocs.inputs/1","inputs":'
 OR p_wire::jsonb#>>'{inputs,run,job_id}' IS DISTINCT FROM p_source::text
 THEN RAISE EXCEPTION 'invalid blocs atom'; END IF;
 reply=public.pd_derived_admit(p_env,p_key,p_source,p_zid,p_spec,p_code);
 IF reply->>'outcome' IN ('enqueued','existing') THEN
  INSERT INTO public.math_job_inputs(env,zid,digest,body)
   VALUES(p_env,p_zid,digest,convert_to(p_wire,'UTF8')) ON CONFLICT DO NOTHING;
 END IF;
 RETURN reply;
END $$;
CREATE FUNCTION public.pd_blocs_atom(p_env text,p_job uuid)
RETURNS text LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
 SELECT convert_from(i.body,'UTF8') FROM public.delphi_jobs j
 JOIN public.math_job_inputs i ON i.env=j.env AND i.zid=j.zid
  AND i.digest=j.config_effective#>>'{derived,atom,sha256}'
 WHERE j.env=p_env AND j.job_id=p_job
  AND j.config_effective#>>'{derived,operation}'='blocs_numbers'
  AND j.config_effective#>>'{derived,atom,schema}'='polis-blocs.inputs/1'
  AND octet_length(i.body)<=8388608
  AND substring(i.body FROM 1 FOR length('{"schema":"polis-blocs.inputs/1","inputs":'))
   =convert_to('{"schema":"polis-blocs.inputs/1","inputs":','UTF8')
$$;
CREATE FUNCTION public.pd_blocs_keep_atom()
RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp AS $$
BEGIN
 -- Blocs atoms are immutable, even if their jobs are later removed. This
 -- byte prefix is enforced at admission; other kinds' inputs stay unchanged.
 -- No job-table query or caller privilege is needed, and no delete/admit race
 -- can remove a blocs atom between the reference check and COMMIT.
 IF substring(OLD.body FROM 1 FOR length('{"schema":"polis-blocs.inputs/1","inputs":'))
   =convert_to('{"schema":"polis-blocs.inputs/1","inputs":','UTF8') THEN
  RAISE EXCEPTION 'blocs inputs are immutable';
 END IF;
 IF TG_OP='UPDATE' THEN RETURN NEW; END IF;
 RETURN OLD;
END $$;
CREATE TRIGGER blocs_keep_atom BEFORE UPDATE OR DELETE ON public.math_job_inputs
 FOR EACH ROW EXECUTE FUNCTION public.pd_blocs_keep_atom();
REVOKE ALL ON FUNCTION public.pd_blocs_admit(text,text,uuid,integer,jsonb,text,text),
 public.pd_blocs_atom(text,uuid),public.pd_blocs_keep_atom() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.pd_blocs_admit(text,text,uuid,integer,jsonb,text,text),
 public.pd_blocs_atom(text,uuid) TO polis_queue_executor;
-- Bounded read-route metadata: never transfer the sparse votes or embeddings.
CREATE FUNCTION public.pd_blocs_metadata(p_env text,p_job uuid)
RETURNS jsonb LANGUAGE sql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
 SELECT CASE WHEN octet_length(metadata::text)<=4096 THEN metadata END FROM (
 SELECT jsonb_build_object('schema','polis-blocs.metadata/1','sha256',i.digest,
  'read_at_ms',a.body#>'{inputs,read_at_ms}',
  'freshness',a.body#>'{inputs,freshness}',
  'math',a.body#>'{inputs,math}',
  'source_job_id',a.body#>'{inputs,run,job_id}') AS metadata
 FROM public.delphi_jobs j JOIN public.math_job_inputs i
  ON i.env=j.env AND i.zid=j.zid AND i.digest=j.config_effective#>>'{derived,atom,sha256}'
 CROSS JOIN LATERAL (SELECT convert_from(i.body,'UTF8')::jsonb AS body) a
 WHERE j.env=p_env AND j.job_id=p_job
  AND j.config_effective#>>'{derived,operation}'='blocs_numbers'
  AND j.config_effective#>>'{derived,atom,schema}'='polis-blocs.inputs/1'
  AND octet_length(i.body)<=8388608
  AND encode(sha256(i.body),'hex')=i.digest
  AND a.body->>'schema'='polis-blocs.inputs/1'
 ) bounded
$$;
REVOKE ALL ON FUNCTION public.pd_blocs_metadata(text,uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.pd_blocs_metadata(text,uuid) TO polis_queue_executor;
COMMIT;
