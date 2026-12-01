-- 000051_add_computed_jobs.sql
--
-- A computed job: a job of the math worker on the Delphi box that reads
-- stored math and stored results and writes one result of its own (the first
-- is a conversation's comment routing weights; the main math's PCA and
-- k-means are later kinds). This file adds structure only. No rule,
-- interval, threshold, retention period or checkpoint policy is here: those
-- are data on the jobs and settings read by the worker, and a job's kind is a
-- name the worker checks, so a new kind, a new rule or a changed model needs
-- no migration.
--
--   polis_queue_jobs   stage admits math_compute; worker_class admits
--                      math_compute; pq_stage_math_compute binds the two.
--   delphi_jobs        kind admits math_compute (the queue's own record of
--                      the job; the computed kind itself is on its chain).
--   math_job_chains    NEW. One row per chain: env, conversation, kind (a
--                      name checked by the worker), chain key (a 64-hex
--                      digest the worker makes of the chain's identity), the
--                      root job, its state (active, stopped, superseded) and
--                      the state's reason, the consecutive failures and the
--                      newest failure's reason, and the newest refused input
--                      (its order key, source id and refusal name). At most
--                      one active chain per env, conversation, kind and key.
--   math_job_admissions NEW. One row per computed job: its chain's root, the
--                      source id it was admitted for and the job before it.
--                      Unique on (root, source id) and on (root, previous
--                      job): two workers that see the same update admit one
--                      job, and a job has at most one successor, so a chain
--                      has at most one job in flight. A new chain may admit
--                      the same source again.
--   math_job_inputs    NEW. Stored inputs addressed by content: one row per
--                      env, conversation and SHA-256 of the bytes.
--   math_job_results   NEW. One row per succeeded computed job: its chain key,
--                      root and order key (the source's position in its
--                      chain), the code digest it was built from, the stored
--                      input it read, the output bytes and their SHA-256.
--                      One index serves the newest result of a chain. No
--                      key cascades.
--   math_routing_weights NEW view (security_barrier): routing-weights results
--                      only, their output and identity and their chain's state
--                      and reason. A plain view can let a caller's own
--                      conditions run before its filter, and an error that
--                      quotes a value could then show a hidden row; the
--                      barrier keeps the other kinds in the same table (whose
--                      outputs will name participants) out of reach.
--   math_job_delete    NEW. Deletes one finished computed job with its
--                      attempts, log lines, admission and queue records, and
--                      refuses any other stage's job, an unfinished job, a
--                      job with a result, an active chain's root, a root with
--                      a later job, a job whose later job has not finished,
--                      and a job that an input or a child still names. A
--                      middle job is spliced out (the later job's previous
--                      becomes its previous), so the jobs between checkpoints
--                      can go while the chain lives; a stopped chain's root
--                      goes last, with the chain's record.
--   pq_claim           NEW overload with a list of kinds (the earlier
--                      signature is unchanged and still claims no computed
--                      job). For class math_compute it claims only jobs of
--                      the listed kinds, of an active chain, whose previous
--                      job has succeeded, so
--                      one kind's claims never wait behind another's.
--   pq_reap, pq_class_depth   the class list admits math_compute.
--   pd_enqueue         math_compute -> kind math_compute, class math_compute,
--                      no report.
--   pd_queue_binding   math_compute binds only kind math_compute, class
--                      math_compute, no report.
--   pq_reap_one, pq_end_attempt, pd_release_scope, pd_finalize
--                      A computed attempt needs no proof that its process
--                      exited, exactly as a derived attempt (000050): the
--                      worker starts no process, and its writes are fenced by
--                      owner, attempt, epoch and live lease. Each body is
--                      000050's with math_compute added beside delphi_derived.
--   polis_math_worker  NEW role (no login): writes the four tables through
--                      the grants below (no one may UPDATE a result or an
--                      input; admissions are added by it and removed or
--                      spliced only by math_job_delete; of a chain record
--                      only the state columns change), executes
--                      math_job_delete, reads five columns of
--                      polis_queue_jobs (env, job_id, stage, state,
--                      updated_at), and reads math_main and votes. Its queue
--                      writes go through polis_queue_executor, as every
--                      queue worker's do.
--   polis_routing_reader NEW role (no login): reads the view and nothing else.
--   An operator grants each role to the login that uses it.
--
-- Compatibility: additive. An earlier release never names the new stage,
-- class, kind, tables, view or function; its daemons call the earlier
-- pq_claim, which is unchanged and refuses class math_compute; every replaced
-- function keeps its signature, owner, SECURITY DEFINER, search_path and
-- grants and behaves as before for every existing stage and class.
--
-- Locks at deploy are held until this file's COMMIT.
--   delphi_jobs       SHARE ROW EXCLUSIVE from the new tables' foreign keys,
--                     then ACCESS EXCLUSIVE (DROP/ADD CONSTRAINT).
--   polis_queue_jobs  ACCESS EXCLUSIVE (DROP/ADD CONSTRAINT).
--                     For that time Delphi queue claims, heartbeats,
--                     admissions and job-status reads wait.
--   math_main, votes  the read grants, last, just before COMMIT; they change
--                     no row and take no lock that a reader or writer of
--                     these tables waits on (measured in the pull request).
--   CREATE OR REPLACE FUNCTION changes catalog entries, not table rows.
-- conversations, votes, comments and participants are not otherwise touched
-- or locked; no row, column or index of them or of the math tables changes.
-- lock_timeout is 5 s per lock acquisition. If a conflicting lock is not
-- released within that wait, the transaction rolls back with no history row
-- and the next deploy retries.
--
-- NOT VALID is exact here, as in 000050: each new list is a superset of the
-- list it replaces, and no existing row has stage or class math_compute.
--
-- Way back: down/000051_remove_computed_jobs.sql, run by hand; it refuses
-- while any computed job or any row of the four tables exists.
BEGIN;
SET LOCAL lock_timeout='5s';
-- Roles are created by the migrating login, which needs CREATEROLE only if
-- they do not exist yet (as 000019 provisions the queue's roles).
DO $$ BEGIN
 IF (NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_math_worker') OR NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_routing_reader'))
 AND NOT (SELECT rolcreaterole OR rolsuper FROM pg_roles WHERE rolname=current_user) THEN
  RAISE EXCEPTION 'computed jobs migration requires CREATEROLE to create polis_math_worker and polis_routing_reader';
 END IF;
 -- A role this file creates is marked so, and only a role so marked is
 -- dropped by the down; a role that existed before is left in place.
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_math_worker') THEN
  CREATE ROLE polis_math_worker NOLOGIN;
  COMMENT ON ROLE polis_math_worker IS 'created by migration 000051_add_computed_jobs';
 END IF;
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_routing_reader') THEN
  CREATE ROLE polis_routing_reader NOLOGIN;
  COMMENT ON ROLE polis_routing_reader IS 'created by migration 000051_add_computed_jobs';
 END IF;
END $$;
SET LOCAL ROLE polis_queue_owner;
SET LOCAL search_path=pg_catalog,pg_temp;
-- The bodies below are 000050's, each with the computed stage or class
-- added to one condition or list and nothing else changed.
CREATE OR REPLACE FUNCTION public.pq_reap_one(p_env text,p_job uuid)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp SET TimeZone='UTC' AS $$
DECLARE j public.polis_queue_jobs; s text;
BEGIN
 j=public.pq_lock(p_env,p_job,true,false); IF j.job_id IS NULL THEN RETURN NULL; END IF;
 IF j.stage NOT IN ('noop','delphi_derived','math_compute') AND j.state='running' AND j.locked_until<=clock_timestamp() THEN
  j=public.pq_terminate_attempt(j,'parked','expired','exit_unconfirmed');
  UPDATE public.polis_queue_jobs SET parked_attempt_count=parked_attempt_count-1 WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
  RETURN public.pq_result('parked',j);
 END IF;
 IF j.stage<>'noop' AND (
 (j.stage NOT IN ('delphi_derived','math_compute') AND EXISTS(SELECT 1 FROM public.polis_queue_attempts WHERE env=p_env AND job_id=p_job AND process_exit_confirmed_at IS NULL))
 OR EXISTS(SELECT 1 FROM public.delphi_provider_requests WHERE env=p_env AND job_id=p_job AND state IN ('intent','submission_unknown')))
 THEN RETURN NULL; END IF;
 IF j.state='running' AND j.locked_until<=clock_timestamp() THEN
  s=CASE WHEN j.attempt_count-j.parked_attempt_count>=j.max_attempts THEN 'dead' ELSE 'retry_wait' END;
  j=public.pq_terminate_attempt(j,s,'expired','lease_expired');
 ELSIF j.state='parked' AND j.eligible_at<=clock_timestamp() THEN
  s=CASE WHEN j.attempt_count-j.parked_attempt_count>=j.max_attempts THEN 'dead' ELSE 'queued' END;
  UPDATE public.polis_queue_jobs SET state=s,version=version+1,mgmt_version=mgmt_version+1,updated_at=clock_timestamp() WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 ELSIF j.state IN ('queued','retry_wait') AND j.attempt_count-j.parked_attempt_count>=j.max_attempts THEN
  s='dead';
  UPDATE public.polis_queue_jobs SET state=s,version=version+1,mgmt_version=mgmt_version+1,last_error_code='attempt_budget_exhausted',updated_at=clock_timestamp() WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 ELSE RETURN NULL;
 END IF;
 IF s='dead' THEN UPDATE public.polis_queue_runs SET state='dead' WHERE env=p_env AND run_id=j.run_id; END IF;
 RETURN public.pq_result(s,j);
END $$;
CREATE OR REPLACE FUNCTION public.pq_end_attempt(p_env text,p_job uuid,p_owner uuid,p_attempt uuid,p_epoch bigint,
 p_action text,p_error text,p_process_exit_confirmed boolean,p_eligible_at timestamptz DEFAULT NULL)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp SET TimeZone='UTC' AS $$
DECLARE j public.polis_queue_jobs; a public.polis_queue_attempts; s text;
BEGIN
 j=public.pd_lock(p_env,p_job,false,false);
 IF j.job_id IS NULL OR j.stage='noop' THEN RETURN public.pq_result('fenced',j); END IF;
 SELECT * INTO a FROM public.polis_queue_attempts WHERE env=p_env AND job_id=p_job AND attempt_id=p_attempt;
 IF a.attempt_id IS NULL OR a.owner_id IS DISTINCT FROM p_owner OR a.lease_epoch IS DISTINCT FROM p_epoch
 THEN RETURN public.pq_result('fenced',j); END IF;
 IF p_action IS NULL OR p_action NOT IN ('confirm_exit','retry','permanent','release','park')
 OR (p_process_exit_confirmed IS DISTINCT FROM true AND (j.stage NOT IN ('delphi_derived','math_compute') OR p_action='confirm_exit')) THEN RAISE EXCEPTION 'process exit proof required'; END IF;
 UPDATE public.polis_queue_attempts SET process_exit_confirmed_at=COALESCE(process_exit_confirmed_at,clock_timestamp())
 WHERE env=p_env AND attempt_id=p_attempt AND p_process_exit_confirmed;
 IF p_action='confirm_exit' THEN RETURN public.pq_result('exit_confirmed',j); END IF;
 IF NOT public.pq_owns(j,p_owner,p_attempt,p_epoch) THEN RETURN public.pq_result('fenced',j); END IF;
 s=CASE WHEN p_action='park' THEN 'parked' WHEN p_action='permanent' OR j.attempt_count-j.parked_attempt_count>=j.max_attempts THEN 'dead' ELSE 'retry_wait' END;
 IF EXISTS(SELECT 1 FROM public.delphi_provider_requests WHERE env=p_env AND job_id=p_job AND state IN ('intent','submission_unknown'))
 THEN s='parked'; p_error='provider_unresolved'; END IF;
 j=public.pq_terminate_attempt(j,s,s,p_error,p_action='release');
 IF s='parked' AND p_action<>'park' THEN
  UPDATE public.polis_queue_jobs SET parked_attempt_count=parked_attempt_count-1 WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 END IF;
 IF s='parked' AND p_eligible_at IS NOT NULL THEN
  UPDATE public.polis_queue_jobs SET eligible_at=p_eligible_at WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 END IF;
 RETURN public.pq_result(s,j);
END $$;
CREATE OR REPLACE FUNCTION public.pd_release_scope(p_env text,p_scope text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE g public.delphi_job_guards; ids uuid[];
BEGIN
 -- Match admission lock order when release and enqueue share a transaction.
 PERFORM pg_advisory_xact_lock(hashtextextended(jsonb_build_array('pd:scope',p_env,p_scope)::text,0));
 SELECT * INTO g FROM public.delphi_job_guards WHERE env=p_env AND scope_key=p_scope FOR UPDATE;
 IF NOT FOUND THEN RETURN false; END IF;
 WITH RECURSIVE descendants(id) AS (SELECT g.root_job_id UNION SELECT j.job_id FROM public.delphi_jobs j JOIN descendants d ON j.parent_job_id=d.id)
 SELECT array_agg(id) INTO ids FROM descendants;
 IF EXISTS(SELECT 1 FROM public.delphi_jobs WHERE job_id=ANY(ids) AND status NOT IN ('succeeded','dead','cancelled'))
 OR EXISTS(SELECT 1 FROM public.polis_queue_attempts a WHERE a.env=p_env AND a.job_id=ANY(ids) AND a.process_exit_confirmed_at IS NULL
  AND NOT EXISTS(SELECT 1 FROM public.polis_queue_jobs q WHERE q.env=a.env AND q.job_id=a.job_id AND q.stage IN ('delphi_derived','math_compute')))
 OR EXISTS(SELECT 1 FROM public.delphi_provider_requests WHERE env=p_env AND job_id=ANY(ids) AND state IN ('intent','submission_unknown','submitted')) THEN RETURN false; END IF;
 DELETE FROM public.delphi_job_guards WHERE env=p_env AND scope_key=p_scope;
 RETURN true;
END $$;
CREATE OR REPLACE FUNCTION public.pd_finalize(p_env text,p_job uuid,p_owner uuid,p_attempt uuid,p_epoch bigint,p_uri text,p_sha text)
RETURNS jsonb LANGUAGE plpgsql SET search_path=pg_catalog,pg_temp SET TimeZone='UTC' AS $$
DECLARE j public.polis_queue_jobs; a public.polis_queue_attempts; r public.polis_queue_runs; raw text; m jsonb;
BEGIN
 j=public.pd_lock(p_env,p_job);
 IF j.stage LIKE 'graph_%' THEN RAISE EXCEPTION 'graph manifest required'; END IF;
 SELECT * INTO a FROM public.polis_queue_attempts WHERE env=p_env AND job_id=p_job AND attempt_id=p_attempt;
 SELECT * INTO r FROM public.polis_queue_runs WHERE env=p_env AND run_id=j.run_id;
 IF j.state='succeeded' AND j.terminal_attempt_id=p_attempt AND a.owner_id=p_owner AND a.lease_epoch=p_epoch THEN
  RETURN public.pq_result(CASE WHEN a.output_sha256=p_sha AND r.expected_output_uri=p_uri THEN 'already_succeeded' ELSE 'invalid_output' END,j);
 END IF;
 IF NOT public.pq_owns(j,p_owner,p_attempt,p_epoch) THEN RETURN public.pq_result('fenced',j); END IF;
 IF a.process_exit_confirmed_at IS NULL AND j.stage NOT IN ('delphi_derived','math_compute') THEN RAISE EXCEPTION 'process exit proof required'; END IF;
 IF p_uri IS NULL OR p_uri !~ '^file://.+' OR length(p_uri)>2048 OR p_sha IS NULL OR p_sha !~ '^[0-9a-f]{64}$'
 THEN RETURN public.pq_result('invalid_output',j); END IF;
 SELECT line INTO raw FROM public.polis_queue_logs WHERE env=p_env AND attempt_id=p_attempt AND stream='manifest'
 AND encode(sha256(convert_to(line,'UTF8')),'hex')=p_sha ORDER BY seq DESC LIMIT 1;
 IF raw IS NULL THEN RETURN public.pq_result('invalid_output',j); END IF;
 BEGIN m=raw::jsonb; EXCEPTION WHEN invalid_text_representation THEN RETURN public.pq_result('invalid_output',j); END;
 IF (m->>'schema' IS DISTINCT FROM 'polis-jobs.output-manifest/1' AND m->>'schema' IS DISTINCT FROM 'polis-jobs.output-manifest/2')
 OR m->>'job_id' IS DISTINCT FROM p_job::text OR m->>'attempt_id' IS DISTINCT FROM p_attempt::text
 OR m->>'stage' IS DISTINCT FROM j.stage OR m->>'outcome' IS DISTINCT FROM 'succeeded'
 OR COALESCE(m->>'phase','') NOT IN ('submit','recheck','run')
 OR jsonb_typeof(m->'outputs') IS DISTINCT FROM 'array'
 OR jsonb_typeof(m->'inputs') IS DISTINCT FROM 'object'
 OR jsonb_typeof(m->'models') IS DISTINCT FROM 'object'
 OR jsonb_typeof(m->'cost') IS DISTINCT FROM 'object'
 OR (m ? 'artifacts' AND m->'artifacts'<>'[]'::jsonb)
 THEN RETURN public.pq_result('invalid_output',j); END IF;
 IF EXISTS(SELECT 1 FROM jsonb_array_elements(m->'outputs') o WHERE o->>'store' IS DISTINCT FROM CASE WHEN m->>'schema'='polis-jobs.output-manifest/2' THEN 'postgres' ELSE 'dynamodb' END
 OR COALESCE(o->>'table','')='' OR NOT (o ? 'keys' OR o ? 'key_prefix') OR COALESCE(o->>'rows','') !~ '^[0-9]+$')
 THEN RETURN public.pq_result('invalid_output',j); END IF;
 IF EXISTS(SELECT 1 FROM public.delphi_provider_requests WHERE env=p_env AND job_id=p_job AND state IN ('intent','submission_unknown','submitted'))
 THEN RAISE EXCEPTION 'provider request unresolved'; END IF;
 IF EXISTS(SELECT 1 FROM public.delphi_writer_runs WHERE env=p_env AND job_id=p_job) THEN
  IF m->>'schema' IS DISTINCT FROM 'polis-jobs.output-manifest/2' OR NOT (m ? 'results') OR m ? 'family_spool'
  THEN RETURN public.pq_result('invalid_output',j); END IF;
  PERFORM public.pd_writer_publish(p_env,p_job,p_attempt,m->'results');
 ELSIF m->>'schema'<>'polis-jobs.output-manifest/1' THEN RETURN public.pq_result('invalid_output',j);
 END IF;
 UPDATE public.polis_queue_attempts SET outcome='succeeded',ended_at=clock_timestamp(),output_sha256=p_sha WHERE env=p_env AND attempt_id=p_attempt;
 UPDATE public.polis_queue_jobs SET state='succeeded',terminal_attempt_id=p_attempt,owner_id=NULL,attempt_id=NULL,locked_until=NULL,
 output_sha256=p_sha,version=version+1,mgmt_version=mgmt_version+1,updated_at=clock_timestamp() WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 UPDATE public.delphi_jobs SET output_manifest_digest=decode(p_sha,'hex') WHERE env=p_env AND job_id=p_job;
 UPDATE public.polis_queue_runs SET state='succeeded',expected_output_uri=p_uri,expected_output_sha256=p_sha,output_sha256=p_sha WHERE env=p_env AND run_id=j.run_id;
 RETURN public.pq_result('succeeded',j,false);
END $$;
CREATE OR REPLACE FUNCTION public.pq_reap(p_env text,p_after_job uuid,p_limit integer,p_worker_class text)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE id uuid; reply jsonb; last_id uuid; scanned integer=0; results jsonb='[]'::jsonb;
BEGIN
 IF p_worker_class IS NULL OR p_worker_class NOT IN ('delphi','large','derived','math_compute') OR p_limit IS NULL OR p_limit NOT BETWEEN 1 AND 100
 THEN RAISE EXCEPTION 'invalid reap bound or worker class'; END IF;
 FOR id IN SELECT q.job_id FROM public.polis_queue_jobs q
 WHERE q.env=p_env AND q.worker_class=p_worker_class AND (p_after_job IS NULL OR q.job_id>p_after_job)
 AND ((q.state='running' AND q.locked_until<=statement_timestamp()) OR
 (q.state='parked' AND q.eligible_at<=statement_timestamp()) OR
 (q.state IN ('queued','retry_wait') AND q.attempt_count-q.parked_attempt_count>=q.max_attempts))
 ORDER BY q.job_id LIMIT p_limit LOOP
  last_id=id; scanned=scanned+1;
  reply=public.pq_reap_one(p_env,id);
  IF reply IS NOT NULL THEN results=results||jsonb_build_array(reply); END IF;
 END LOOP;
 RETURN jsonb_build_object('schema_version',CASE p_worker_class WHEN 'large' THEN 'polis-queue/3' ELSE 'polis-queue/2' END,'outcome','reap_page',
 'next_after_job_id',CASE WHEN scanned<p_limit THEN NULL ELSE last_id END,'transitions',results);
END $$;
CREATE OR REPLACE FUNCTION public.pq_class_depth(p_env text,p_worker_class text)
RETURNS jsonb LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path=pg_catalog,pg_temp SET TimeZone='UTC' AS $$
DECLARE c record;
BEGIN
 IF p_env IS NULL OR p_env='' OR p_worker_class IS NULL OR p_worker_class NOT IN ('delphi','large','derived','math_compute')
 THEN RAISE EXCEPTION 'invalid class depth read'; END IF;
 SELECT count(*) FILTER (WHERE q.state IN ('queued','retry_wait') AND (q.stage NOT LIKE 'graph_%' OR (q.eligible_at<=statement_timestamp() AND q.attempt_count-q.parked_attempt_count<q.max_attempts AND public.pd_graph_readiness(q.env,q.job_id)->'blockers'='[]'::jsonb AND NOT EXISTS(SELECT 1 FROM public.polis_queue_attempts a WHERE a.env=q.env AND a.job_id=q.job_id AND a.process_exit_confirmed_at IS NULL) AND NOT EXISTS(SELECT 1 FROM public.delphi_provider_requests pr WHERE pr.env=q.env AND pr.job_id=q.job_id AND pr.state IN ('intent','submission_unknown','submitted'))))) AS queued,
  count(*) FILTER (WHERE q.state='running') AS leased,
  count(*) FILTER (WHERE q.state='parked') AS parked,
  count(*) FILTER (WHERE q.state='dead') AS dead,
  min(q.created_at) FILTER (WHERE q.state NOT IN ('succeeded','dead','cancelled')) AS oldest
 INTO c FROM public.polis_queue_jobs q WHERE q.env=p_env AND q.worker_class=p_worker_class;
 RETURN jsonb_build_object('schema_version','polis-queue/3','outcome','class_depth','env',p_env,'worker_class',p_worker_class,
  'queued',c.queued,'leased',c.leased,'parked',c.parked,'dead',c.dead,'oldest_unresolved_created_at',c.oldest);
END $$;
CREATE OR REPLACE FUNCTION public.pd_enqueue(p_env text,p_zid integer,p_product text,p_actor text,p_key text,p_request_sha text,
 p_run uuid,p_job uuid,p_input_uri text,p_input_sha text,p_config_sha text,p_image text,p_priority smallint,p_max_attempts integer,
 p_stage text,p_report text,p_scope text,p_config jsonb)
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp SET TimeZone='UTC' AS $$
DECLARE g public.delphi_job_guards; j public.polis_queue_jobs; alias public.polis_queue_requests; reply jsonb; v_kind text; v_class text; v_contract text; v_dead integer;
BEGIN
 IF p_stage IS NULL OR p_stage NOT IN ('delphi_full_pipeline','delphi_narrative','math_rebuild','delphi_derived','math_compute') OR p_scope IS NULL OR p_scope=''
 OR p_config IS NULL OR jsonb_typeof(p_config)<>'object' OR (p_stage='delphi_narrative' AND COALESCE(p_report,'')='')
 OR (p_stage='math_rebuild' AND p_report IS NOT NULL) OR (p_stage='delphi_derived' AND p_report IS NOT NULL) OR (p_stage='math_compute' AND p_report IS NOT NULL)
 THEN RAISE EXCEPTION 'invalid admission'; END IF;
 v_kind=CASE p_stage WHEN 'delphi_narrative' THEN 'narrative' WHEN 'math_rebuild' THEN 'math_rebuild' WHEN 'delphi_derived' THEN 'derived' WHEN 'math_compute' THEN 'math_compute' ELSE 'full_pipeline' END;
 v_class=CASE p_stage WHEN 'math_rebuild' THEN 'large' WHEN 'delphi_derived' THEN 'derived' WHEN 'math_compute' THEN 'math_compute' ELSE 'delphi' END;
 v_contract=CASE p_stage WHEN 'math_rebuild' THEN 'polis-queue/3' ELSE 'polis-queue/2' END;
 -- Parent FK/existence lock only; participant-count updates remain compatible.
 PERFORM 1 FROM public.conversations WHERE zid=p_zid FOR KEY SHARE;
 IF NOT FOUND THEN RAISE EXCEPTION 'unknown conversation'; END IF;
 -- Serialize an empty or occupied scope, including competing first admissions.
 PERFORM pg_advisory_xact_lock(hashtextextended(jsonb_build_array('pd:scope',p_env,p_scope)::text,0));
 SELECT * INTO alias FROM public.polis_queue_requests WHERE env=p_env AND actor_scope=p_actor AND product_key=p_product AND request_key=p_key FOR UPDATE;
 IF FOUND THEN
  IF alias.binding_expires_at IS NULL THEN RAISE EXCEPTION 'legacy request binding'; END IF;
  IF alias.binding_expires_at>clock_timestamp() THEN
   SELECT * INTO j FROM public.polis_queue_jobs WHERE env=p_env AND job_id=alias.job_id;
   RETURN public.pq_result(CASE WHEN alias.request_sha256=p_request_sha THEN 'existing' ELSE 'conflict' END,j);
  END IF;
  DELETE FROM public.polis_queue_requests WHERE env=p_env AND actor_scope=p_actor AND product_key=p_product AND request_key=p_key;
 END IF;
 SELECT * INTO g FROM public.delphi_job_guards WHERE env=p_env AND scope_key=p_scope FOR UPDATE;
 IF FOUND THEN
  SELECT * INTO j FROM public.polis_queue_jobs WHERE env=p_env AND job_id=g.root_job_id;
  IF g.zid<>p_zid OR NOT EXISTS(SELECT 1 FROM public.delphi_jobs d WHERE d.job_id=g.root_job_id
   AND d.report_id IS NOT DISTINCT FROM p_report AND d.kind=v_kind)
   OR NOT EXISTS(SELECT 1 FROM public.polis_queue_runs r WHERE r.env=p_env AND r.run_id=j.run_id AND r.product_key=p_product)
   THEN RAISE EXCEPTION 'scope binding mismatch'; END IF;
  IF g.request_sha256<>p_request_sha THEN RETURN public.pq_result('conflict',j); END IF;
  INSERT INTO public.polis_queue_requests(env,actor_scope,product_key,request_key,request_sha256,run_id,job_id,binding_expires_at)
   VALUES(p_env,p_actor,p_product,p_key,p_request_sha,j.run_id,j.job_id,clock_timestamp()+interval '24 hours');
  RETURN public.pq_result('existing',j);
 END IF;
 -- The poison latch (no scope is held): the scope's last three jobs all dead
 -- under the image being admitted now means no fresh job; the reply names the
 -- latest dead job. A new image, or any succeeded or cancelled job among the
 -- last three, admits again. The runs' (env,zid,created_at) index serves it.
 SELECT count(*) FILTER (WHERE t.state='dead' AND t.image=p_image) INTO v_dead FROM (
  SELECT q.state,r.code_image_digest AS image FROM public.polis_queue_runs r
  JOIN public.polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id
  WHERE r.env=p_env AND r.zid=p_zid AND r.product_key=p_product
  ORDER BY r.created_at DESC,r.run_id DESC LIMIT 3) t;
 IF v_dead>=3 THEN
  SELECT q.* INTO j FROM public.polis_queue_runs r JOIN public.polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id
  WHERE r.env=p_env AND r.zid=p_zid AND r.product_key=p_product ORDER BY r.created_at DESC,r.run_id DESC LIMIT 1;
  RETURN public.pq_result('poisoned',j);
 END IF;
 reply=public.pq_enqueue(p_env,p_zid,p_product,p_actor,p_key,p_request_sha,p_run,p_job,p_input_uri,p_input_sha,p_config_sha,p_image,p_priority,p_max_attempts);
 IF reply->>'outcome'<>'enqueued' THEN RAISE EXCEPTION 'unexpected admission conflict'; END IF;
 UPDATE public.polis_queue_runs SET contract_version=v_contract WHERE env=p_env AND run_id=p_run;
 INSERT INTO public.delphi_jobs(job_id,env,zid,report_id,kind,run_id,origin,status,config_effective,code_version)
 VALUES(p_job,p_env,p_zid,p_report,v_kind,p_run,'queued','queued',p_config,p_image);
 UPDATE public.polis_queue_jobs SET stage=p_stage,worker_class=v_class WHERE env=p_env AND job_id=p_job RETURNING * INTO j;
 INSERT INTO public.delphi_job_guards VALUES(p_env,p_scope,p_zid,p_job,p_request_sha);
 UPDATE public.polis_queue_requests SET binding_expires_at=clock_timestamp()+interval '24 hours'
 WHERE env=p_env AND actor_scope=p_actor AND product_key=p_product AND request_key=p_key;
 RETURN public.pq_result('enqueued',j);
END $$;
CREATE OR REPLACE FUNCTION public.pd_queue_binding() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
#variable_conflict use_column
DECLARE q public.polis_queue_jobs; j public.delphi_jobs; r public.polis_queue_runs;
BEGIN
 SELECT * INTO q FROM public.polis_queue_jobs WHERE env=NEW.env AND job_id=NEW.job_id;
 IF EXISTS(SELECT 1 FROM public.delphi_graph_nodes gn WHERE gn.env=q.env AND gn.run_id=q.run_id) AND (SELECT count(*) FROM public.polis_queue_jobs jq WHERE jq.env=q.env AND jq.run_id=q.run_id)<>1 THEN RAISE EXCEPTION 'one computational job per run'; END IF;
 IF q.stage LIKE 'graph_%' THEN
  IF NOT EXISTS(SELECT 1 FROM public.delphi_graph_nodes n JOIN public.polis_queue_runs r USING(env,run_id) JOIN public.delphi_jobs d ON d.env=n.env AND d.job_id=n.job_id WHERE n.env=q.env AND n.job_id=q.job_id AND n.run_id=q.run_id AND r.contract_version='polis-queue/5' AND d.run_id=q.run_id AND d.zid=r.zid AND d.kind=substring(q.stage from 7)) THEN RAISE EXCEPTION 'invalid graph execution binding'; END IF;
  RETURN NULL;
 END IF;
 IF q.stage='noop' THEN RETURN NULL; END IF;
 SELECT * INTO j FROM public.delphi_jobs WHERE env=q.env AND job_id=q.job_id;
 SELECT * INTO r FROM public.polis_queue_runs WHERE env=q.env AND run_id=q.run_id;
 IF j.job_id IS NULL OR j.zid<>r.zid OR j.origin<>'queued' OR j.run_id IS DISTINCT FROM q.run_id
 OR r.contract_version<>(CASE WHEN q.stage='math_rebuild' THEN 'polis-queue/3' ELSE 'polis-queue/2' END)
 OR (q.stage='delphi_full_pipeline' AND j.kind<>'full_pipeline')
 OR (q.stage='delphi_narrative' AND j.kind<>'narrative')
 OR (q.stage='math_rebuild' AND (j.kind<>'math_rebuild' OR q.worker_class<>'large' OR j.report_id IS NOT NULL))
 OR (q.stage='delphi_derived' AND (j.kind<>'derived' OR q.worker_class<>'derived' OR j.report_id IS NOT NULL))
 OR (q.stage='math_compute' AND (j.kind<>'math_compute' OR q.worker_class<>'math_compute' OR j.report_id IS NOT NULL))
 THEN RAISE EXCEPTION 'invalid logical execution binding'; END IF;
 RETURN NULL;
END $$;
CREATE FUNCTION public.pq_claim(p_env text,p_priority smallint,p_owner uuid,p_attempt uuid,p_lease_seconds integer,p_worker_class text,p_kinds text[])
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
#variable_conflict use_column
DECLARE j public.polis_queue_jobs;
BEGIN
 -- Every other class: the earlier claim, unchanged, and no kind list.
 IF p_worker_class IS DISTINCT FROM 'math_compute' THEN
  IF p_kinds IS NOT NULL THEN RAISE EXCEPTION 'invalid claim'; END IF;
  RETURN public.pq_claim(p_env,p_priority,p_owner,p_attempt,p_lease_seconds,p_worker_class);
 END IF;
 IF p_owner IS NULL OR p_attempt IS NULL OR p_lease_seconds IS NULL OR p_lease_seconds NOT BETWEEN 10 AND 900
 OR p_kinds IS NULL OR cardinality(p_kinds) NOT BETWEEN 1 AND 64 OR array_position(p_kinds,NULL) IS NOT NULL
 OR EXISTS(SELECT 1 FROM unnest(p_kinds) k WHERE k='') THEN RAISE EXCEPTION 'invalid claim'; END IF;
 WITH candidate AS (
  SELECT q.env,q.job_id FROM public.polis_queue_jobs q JOIN public.delphi_jobs d ON d.env=q.env AND d.job_id=q.job_id
  JOIN public.math_job_admissions m ON m.env=q.env AND m.job_id=q.job_id
  JOIN public.math_job_chains c ON c.env=m.env AND c.root_job_id=m.root_job_id
  WHERE q.env=p_env AND q.priority=p_priority AND q.worker_class='math_compute' AND q.stage='math_compute'
  AND c.kind=ANY(p_kinds)
  -- A job of a chain that is no longer active is never started, so a
  -- superseded chain's queued job cannot run beside its successor's root.
  AND c.state='active'
  AND q.state IN ('queued','retry_wait') AND q.eligible_at<=statement_timestamp()
  AND q.attempt_count-q.parked_attempt_count<q.max_attempts
  -- The job before it in its chain has succeeded.
  AND (m.previous_job_id IS NULL OR EXISTS(SELECT 1 FROM public.polis_queue_jobs p
   WHERE p.env=m.env AND p.job_id=m.previous_job_id AND p.state='succeeded'))
  AND NOT EXISTS(SELECT 1 FROM public.delphi_job_inputs i JOIN public.delphi_jobs p ON p.job_id=i.producer_job_id
   WHERE i.consumer_job_id=q.job_id AND (p.status<>'succeeded' OR p.output_manifest_digest IS DISTINCT FROM i.producer_output_digest))
  -- A computed attempt needs no proof that an earlier process exited: the
  -- worker starts no process and its writes are fenced.
  AND NOT EXISTS(SELECT 1 FROM public.delphi_provider_requests pr WHERE pr.env=q.env AND pr.job_id=q.job_id AND pr.state IN ('intent','submission_unknown'))
  ORDER BY q.eligible_at,q.created_at,q.job_id FOR UPDATE OF q SKIP LOCKED LIMIT 1
 ) UPDATE public.polis_queue_jobs q SET state='running',owner_id=p_owner,attempt_id=p_attempt,
 locked_until=clock_timestamp()+make_interval(secs=>p_lease_seconds),lease_epoch=q.lease_epoch+1,
 version=q.version+1,mgmt_version=q.mgmt_version+1,attempt_count=q.attempt_count+1,updated_at=clock_timestamp()
 FROM candidate c WHERE q.env=c.env AND q.job_id=c.job_id RETURNING q.* INTO j;
 IF NOT FOUND THEN RETURN jsonb_build_object('schema_version','polis-queue/2','outcome','none'); END IF;
 INSERT INTO public.polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome)
 VALUES(j.env,j.attempt_id,j.job_id,j.owner_id,j.lease_epoch,'running');
 RETURN public.pq_result('owned',j);
END $$;
-- Deletes one finished computed job and its queue records. The caller decides
-- which jobs go; this function only refuses what must never be deleted.
-- A job in the middle of a chain may go once the job after it has finished:
-- the chain is spliced, so the later job's previous becomes the deleted job's
-- previous (the later job's own output records which job it read). A chain's
-- root goes last, and never while its chain is active.
CREATE FUNCTION public.math_job_delete(p_env text,p_job uuid) RETURNS text
LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog,pg_temp AS $$
DECLARE q public.polis_queue_jobs; r public.polis_queue_runs; h public.polis_queue_heads;
 a_job uuid; a_root uuid; a_prev uuid; s_job uuid; s_state text;
BEGIN
 IF p_env IS NULL OR p_env='' OR p_job IS NULL THEN RAISE EXCEPTION 'invalid computed job delete'; END IF;
 SELECT * INTO q FROM public.polis_queue_jobs WHERE env=p_env AND job_id=p_job FOR UPDATE;
 IF NOT FOUND THEN RETURN 'missing'; END IF;
 IF q.stage<>'math_compute' OR q.worker_class<>'math_compute' THEN RETURN 'other_stage'; END IF;
 IF q.state NOT IN ('succeeded','dead','cancelled') THEN RETURN 'not_finished'; END IF;
 IF EXISTS(SELECT 1 FROM public.math_job_results WHERE env=p_env AND job_id=p_job) THEN RETURN 'has_result'; END IF;
 SELECT job_id,root_job_id INTO a_job,a_root FROM public.math_job_admissions WHERE env=p_env AND job_id=p_job;
 -- One delete at a time per chain, so two deletes of neighbouring jobs never
 -- splice from a stale view of each other. Admissions are not held up: this
 -- lock does not conflict with the key share their foreign key takes.
 IF a_job IS NOT NULL THEN
  PERFORM 1 FROM public.math_job_chains WHERE env=p_env AND root_job_id=a_root FOR NO KEY UPDATE;
  -- Read after the lock: a delete of the job before this one, committed
  -- while this call waited for the lock, has changed this job's previous.
  SELECT previous_job_id INTO a_prev FROM public.math_job_admissions WHERE env=p_env AND job_id=p_job;
 END IF;
 -- Not locked here: the later job's admission is changed only by the splice
 -- below, after its job is seen finished, so this call never waits on the
 -- transaction that is completing that job while holding the chain's lock.
 SELECT job_id INTO s_job FROM public.math_job_admissions WHERE env=p_env AND previous_job_id=p_job;
 IF EXISTS(SELECT 1 FROM public.math_job_chains WHERE env=p_env AND root_job_id=p_job AND state='active')
 OR (s_job IS NOT NULL AND a_job=a_root)
 OR EXISTS(SELECT 1 FROM public.delphi_job_inputs i JOIN public.delphi_jobs d ON d.zid=i.zid AND d.job_id=i.producer_job_id
  WHERE d.env=p_env AND i.producer_job_id=p_job)
 OR EXISTS(SELECT 1 FROM public.delphi_jobs WHERE env=p_env AND parent_job_id=p_job)
 THEN RETURN 'named'; END IF;
 -- The job after it must have finished: its claim read this job's state, and
 -- a splice must never make a waiting job claimable.
 IF s_job IS NOT NULL THEN
  SELECT state INTO s_state FROM public.polis_queue_jobs WHERE env=p_env AND job_id=s_job;
  IF s_state IS NULL OR s_state NOT IN ('succeeded','dead','cancelled') THEN RETURN 'successor_unfinished'; END IF;
 END IF;
 IF EXISTS(SELECT 1 FROM public.delphi_provider_requests WHERE env=p_env AND job_id=p_job) THEN RETURN 'other_records'; END IF;
 SELECT * INTO r FROM public.polis_queue_runs WHERE env=p_env AND run_id=q.run_id FOR UPDATE;
 IF EXISTS(SELECT 1 FROM public.polis_queue_jobs WHERE env=p_env AND run_id=q.run_id AND job_id<>p_job) THEN RETURN 'shared_run'; END IF;
 SELECT * INTO h FROM public.polis_queue_heads WHERE env=p_env AND product_key=r.product_key FOR UPDATE;
 IF h.published_run_id IS NOT DISTINCT FROM r.run_id THEN RETURN 'published'; END IF;
 IF s_job IS NOT NULL THEN
  -- The splice: the admission goes, then the later job names this job's
  -- previous. The key from a job to its previous is checked again at once.
  SET CONSTRAINTS public.math_job_admissions_previous_fkey DEFERRED;
  DELETE FROM public.math_job_admissions WHERE env=p_env AND job_id=p_job;
  UPDATE public.math_job_admissions SET previous_job_id=a_prev WHERE env=p_env AND job_id=s_job;
  SET CONSTRAINTS public.math_job_admissions_previous_fkey IMMEDIATE;
 ELSE
  DELETE FROM public.math_job_admissions WHERE env=p_env AND job_id=p_job;
 END IF;
 -- A root is reached only after every later job of its chain is gone, so its
 -- chain record goes with it (an active chain's root was refused above).
 DELETE FROM public.math_job_chains WHERE env=p_env AND root_job_id=p_job;
 DELETE FROM public.polis_queue_logs l USING public.polis_queue_attempts a
  WHERE a.env=p_env AND a.job_id=p_job AND l.env=a.env AND l.attempt_id=a.attempt_id;
 DELETE FROM public.polis_queue_attempts WHERE env=p_env AND job_id=p_job;
 DELETE FROM public.polis_queue_requests WHERE env=p_env AND (job_id=p_job OR run_id=r.run_id);
 DELETE FROM public.delphi_job_guards WHERE env=p_env AND root_job_id=p_job;
 DELETE FROM public.delphi_jobs WHERE env=p_env AND job_id=p_job;
 DELETE FROM public.polis_queue_jobs WHERE env=p_env AND job_id=p_job;
 IF h.desired_run_id IS NOT DISTINCT FROM r.run_id THEN
  IF EXISTS(SELECT 1 FROM public.polis_queue_runs WHERE env=p_env AND product_key=r.product_key AND run_id<>r.run_id) THEN
   UPDATE public.polis_queue_heads SET desired_run_id=NULL,version=version+1 WHERE env=p_env AND product_key=r.product_key;
  ELSE
   DELETE FROM public.polis_queue_heads WHERE env=p_env AND product_key=r.product_key;
  END IF;
 END IF;
 DELETE FROM public.polis_queue_runs WHERE env=p_env AND run_id=r.run_id;
 RETURN 'deleted';
END $$;
CREATE TABLE public.math_job_chains(
 env text NOT NULL CHECK(env<>''), root_job_id uuid NOT NULL, zid integer NOT NULL,
 kind text NOT NULL CHECK(kind ~ '^[a-z][a-z0-9_]{0,62}$'),
 chain_key text NOT NULL CHECK(chain_key ~ '^[0-9a-f]{64}$'),
 state text NOT NULL CHECK(state IN ('active','stopped','superseded')),
 state_reason text CHECK(length(state_reason) BETWEEN 1 AND 256),
 consecutive_failures integer NOT NULL DEFAULT 0 CHECK(consecutive_failures>=0),
 last_failure_reason text CHECK(length(last_failure_reason) BETWEEN 1 AND 256),
 refused_order_key bigint, refused_source_id text CHECK(length(refused_source_id) BETWEEN 1 AND 256),
 refused_reason text CHECK(length(refused_reason) BETWEEN 1 AND 256),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(), updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(env,root_job_id), UNIQUE(env,root_job_id,zid), UNIQUE(env,root_job_id,zid,chain_key),
 FOREIGN KEY(env,zid,root_job_id) REFERENCES public.delphi_jobs(env,zid,job_id),
 CHECK((refused_order_key IS NULL)=(refused_source_id IS NULL) AND (refused_source_id IS NULL)=(refused_reason IS NULL))
);
CREATE UNIQUE INDEX math_job_chains_one_active ON public.math_job_chains(env,zid,kind,chain_key) WHERE state='active';
CREATE TABLE public.math_job_admissions(
 env text NOT NULL, job_id uuid NOT NULL, zid integer NOT NULL, root_job_id uuid NOT NULL,
 source_id text NOT NULL CHECK(length(source_id) BETWEEN 1 AND 256), previous_job_id uuid,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(env,job_id), UNIQUE(env,root_job_id,job_id),
 UNIQUE(env,root_job_id,source_id), UNIQUE(env,root_job_id,previous_job_id),
 FOREIGN KEY(env,zid,job_id) REFERENCES public.delphi_jobs(env,zid,job_id),
 FOREIGN KEY(env,root_job_id,zid) REFERENCES public.math_job_chains(env,root_job_id,zid),
 -- Deferrable only so that math_job_delete can splice a chain inside one
 -- call; it is checked at the end of every statement otherwise, and at
 -- COMMIT if any caller defers it.
 CONSTRAINT math_job_admissions_previous_fkey FOREIGN KEY(env,root_job_id,previous_job_id)
  REFERENCES public.math_job_admissions(env,root_job_id,job_id) DEFERRABLE INITIALLY IMMEDIATE,
 CHECK(previous_job_id IS DISTINCT FROM job_id),
 CHECK((previous_job_id IS NULL)=(job_id=root_job_id))
);
CREATE INDEX math_job_admissions_previous ON public.math_job_admissions(env,previous_job_id);
CREATE TABLE public.math_job_inputs(
 env text NOT NULL CHECK(env<>''), zid integer NOT NULL,
 digest text NOT NULL CHECK(digest ~ '^[0-9a-f]{64}$'), body bytea NOT NULL,
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(env,zid,digest), CHECK(encode(sha256(body),'hex')=digest)
);
CREATE TABLE public.math_job_results(
 env text NOT NULL, job_id uuid NOT NULL, zid integer NOT NULL, root_job_id uuid NOT NULL,
 chain_key text NOT NULL, order_key bigint NOT NULL,
 code_digest text NOT NULL CHECK(code_digest ~ '^[0-9a-f]{40,64}$'),
 input_digest text,
 output bytea NOT NULL, output_sha256 text NOT NULL CHECK(encode(sha256(output),'hex')=output_sha256),
 facts jsonb NOT NULL DEFAULT '{}' CHECK(jsonb_typeof(facts)='object'),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 PRIMARY KEY(env,job_id),
 FOREIGN KEY(env,root_job_id,job_id) REFERENCES public.math_job_admissions(env,root_job_id,job_id),
 FOREIGN KEY(env,root_job_id,zid,chain_key) REFERENCES public.math_job_chains(env,root_job_id,zid,chain_key),
 FOREIGN KEY(env,zid,input_digest) REFERENCES public.math_job_inputs(env,zid,digest)
);
CREATE INDEX math_job_results_newest ON public.math_job_results(env,chain_key,order_key DESC,job_id);
CREATE INDEX math_job_results_input ON public.math_job_results(env,zid,input_digest);
CREATE VIEW public.math_routing_weights WITH (security_barrier=true) AS
 SELECT r.env,r.zid,r.chain_key,r.root_job_id,r.job_id,r.order_key,r.code_digest,r.output,r.output_sha256,r.facts,r.created_at,
  c.state AS chain_state,c.state_reason AS chain_state_reason
 FROM public.math_job_results r JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id
 WHERE c.kind='routing_weights';
ALTER TABLE public.polis_queue_jobs DROP CONSTRAINT polis_queue_jobs_stage_check;
ALTER TABLE public.polis_queue_jobs ADD CONSTRAINT polis_queue_jobs_stage_check CHECK(stage IN ('noop','delphi_full_pipeline','delphi_narrative','math_rebuild','graph_embed','graph_cluster','graph_topics','graph_narrative','delphi_derived','math_compute')) NOT VALID;
ALTER TABLE public.polis_queue_jobs DROP CONSTRAINT polis_queue_jobs_worker_class_check;
ALTER TABLE public.polis_queue_jobs ADD CONSTRAINT polis_queue_jobs_worker_class_check CHECK(worker_class IN ('noop','delphi','large','derived','math_compute')) NOT VALID;
ALTER TABLE public.polis_queue_jobs ADD CONSTRAINT pq_stage_math_compute CHECK((stage='math_compute')=(worker_class='math_compute')) NOT VALID;
ALTER TABLE public.delphi_jobs DROP CONSTRAINT delphi_jobs_kind_check;
ALTER TABLE public.delphi_jobs ADD CONSTRAINT delphi_jobs_kind_check CHECK(kind IN ('full_pipeline','embed','snapshot','umap','cluster','keywords','topics','topic_name','narrative','collective_statement','visualize','math_rebuild','legacy_import','legacy_queue_record','derived','math_compute')) NOT VALID;
-- Grants last, just before COMMIT.
REVOKE ALL ON public.math_job_chains,public.math_job_admissions,public.math_job_inputs,public.math_job_results,public.math_routing_weights FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO polis_math_worker,polis_routing_reader;
-- Admissions are deleted only by math_job_delete, which refuses an unfinished
-- job, so no admission of a job in flight can be removed to free its slot.
GRANT SELECT,INSERT,DELETE ON public.math_job_inputs,public.math_job_results TO polis_math_worker;
GRANT SELECT,INSERT ON public.math_job_admissions TO polis_math_worker;
-- A chain's identity (env, root, zid, kind, chain_key) never changes; only its
-- state record does.
GRANT SELECT,INSERT,DELETE ON public.math_job_chains TO polis_math_worker;
GRANT UPDATE(state,state_reason,consecutive_failures,last_failure_reason,refused_order_key,refused_source_id,refused_reason,updated_at)
 ON public.math_job_chains TO polis_math_worker;
GRANT SELECT ON public.math_routing_weights TO polis_routing_reader;
REVOKE ALL ON FUNCTION public.math_job_delete(text,uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.math_job_delete(text,uuid) TO polis_math_worker;
REVOKE ALL ON FUNCTION public.pq_claim(text,smallint,uuid,uuid,integer,text,text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.pq_claim(text,smallint,uuid,uuid,integer,text,text[]) TO polis_queue_executor;
-- Read only: which queue jobs exist and in what state, so the worker can see
-- in one query that a chain's job was reaped after its process died. No
-- conversation, owner, lease or payload column. This file already holds
-- ACCESS EXCLUSIVE on the table, so the grant adds no lock.
GRANT SELECT(env,job_id,stage,state,updated_at) ON public.polis_queue_jobs TO polis_math_worker;
-- Read only, on two tables the voting path uses; no row changes.
RESET ROLE;
GRANT SELECT ON public.math_main,public.votes TO polis_math_worker;
COMMIT;
