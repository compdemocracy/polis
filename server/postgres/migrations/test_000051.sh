#!/usr/bin/env bash
#
# Acceptance test for 000051_add_computed_jobs.sql and its reversal
# down/000051_remove_computed_jobs.sql.
#
# Stands up a throwaway postgres:17 (docker run, removed on exit), applies the
# released chain through 000050 with psql -f into a template database, and
# checks, each printed as "PASS <name>":
#   the structure (stage and class bound, kinds open, one job after a job and
#   one job per root and capture, one active chain, content-addressed inputs,
#   a cycle of chain links never startable), the view's barrier (with a
#   negative control: the same query on a view without it leaks), the grants
#   (who may write, read or delete what; no one updates a result; the worker
#   deletes no chain link directly, changes only a chain record's state, and
#   reads five columns of the queue's jobs), the claim by kind list (only an
#   active chain's job whose previous job succeeded) and the earlier claim
#   unchanged, the exit-proof exemption for this stage only, the delete
#   function (its refusals; retention: the jobs between checkpoints go while
#   the chain runs, the chain spliced; a splice never makes a waiting job
#   claimable; a stopped chain goes root last), two deletes or a delete and a
#   completion in concurrent sessions (no deadlock, no stale splice), the
#   down (refused while computed records exist; afterwards every public
#   function definition and the whole schema dump equal a database migrated
#   to 000050; a role that existed before is kept), and the locks at deploy:
#   while the migration's transaction is held open,
#   statements shaped like the math engine's UPDATE of math_main, like the
#   next-comment reads and like vote and comment writes (their table locks,
#   taken NOWAIT; no vote or comment is written) never wait; and how long the
#   unmodified file holds ACCESS EXCLUSIVE on the queue tables with a
#   realistic number of queue rows.
#
# Shell rather than jest or pytest because the checks need concurrent
# sessions against one isolated cluster. Needs only docker.
#
# Usage:  bash server/postgres/migrations/test_000051.sh
#   CONTAINER (default polis-test-000051), PORT (default 48151),
#   QUEUE_ROWS (default 100000) may be set. Exit 0 iff every check passes.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONTAINER="${CONTAINER:-polis-test-000051}"
PORT="${PORT:-48151}"
QUEUE_ROWS="${QUEUE_ROWS:-100000}"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-000051.XXXXXX")"
cleanup() { docker rm -f "$CONTAINER" >/dev/null 2>&1 || true; }
trap 'cleanup; rm -rf "$WORK"' EXIT
fail() { echo "FAIL $*" >&2; exit 1; }
cleanup
docker run --rm -d --name "$CONTAINER" -e POSTGRES_PASSWORD=t -p "127.0.0.1:$PORT:5432" postgres:17 >/dev/null
for _ in $(seq 1 60); do docker exec "$CONTAINER" pg_isready -U postgres >/dev/null 2>&1 && break; sleep 1; done
sleep 2
docker exec "$CONTAINER" pg_isready -U postgres >/dev/null 2>&1 || fail "postgres did not become ready"
psql_su() { docker exec -i "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres "$@"; }
scalar() { psql_su -d "$1" -At -c "$2"; }

# The released chain through 000050, as the runner executes it: every file in
# release.txt except the three observation-only entries (never executed).
psql_su -d postgres -c "CREATE DATABASE m50" >/dev/null
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000051_*|000052_*|000054_*) continue;; esac
  psql_su -d m50 -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_su -d m50 -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f"; }
done < "$HERE/release.txt"
echo "chain applied through 000050"
newdb() { psql_su -d postgres -c "CREATE DATABASE $1 TEMPLATE m50" >/dev/null; }
up() { psql_su -d "$1" -f - < "$HERE/000051_add_computed_jobs.sql" >/dev/null; }
down() { psql_su -d "$1" -f - < "$HERE/down/000051_remove_computed_jobs.sql"; }
defs() { scalar "$1" "SELECT p.oid::regprocedure::text||E'\t'||md5(pg_get_functiondef(p.oid)) FROM pg_proc p WHERE p.pronamespace='public'::regnamespace AND p.prokind='f' ORDER BY 1"; }

# ---------------------------------------------------------------- behaviour
newdb t; up t
psql_su -d t -f - > "$WORK/behaviour.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/behaviour.txt"; fail behaviour; }
\set ON_ERROR_STOP 1
SET client_min_messages=notice;
CREATE ROLE t_worker NOLOGIN; GRANT polis_queue_executor, polis_math_worker TO t_worker;
CREATE ROLE t_exec NOLOGIN; GRANT polis_queue_executor TO t_exec;
CREATE ROLE t_reader NOLOGIN; GRANT polis_routing_reader TO t_reader;
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
CREATE TABLE public.t_z AS SELECT min(zid) AS z1, max(zid) AS z2 FROM conversations;
GRANT SELECT ON public.t_z TO PUBLIC;
CREATE TABLE public.t_ids(name text PRIMARY KEY, id uuid NOT NULL DEFAULT gen_random_uuid());
GRANT ALL ON public.t_ids TO PUBLIC;
INSERT INTO t_ids(name) SELECT unnest(ARRAY['A','A2','A3','B','K','R2','D','F','X1','X2']);
INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) SELECT min(zid),'test','{}',0 FROM conversations;
-- Admit one computed job as the worker would: the queue admission, then the
-- chain (for a root) and the admission row, in the caller's transaction.
CREATE FUNCTION public.t_admit(p_job text,p_root text,p_prev text,p_source text,p_kind text,p_key text,p_zid integer DEFAULT NULL)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE j uuid=(SELECT id FROM public.t_ids WHERE name=p_job); r uuid=(SELECT id FROM public.t_ids WHERE name=p_root);
 pv uuid=(SELECT id FROM public.t_ids WHERE name=p_prev); z integer=COALESCE(p_zid,(SELECT z1 FROM public.t_z)); o jsonb;
BEGIN
 o=public.pd_enqueue('t',z,'math:'||j,'math',j::text,repeat('a',64),gen_random_uuid(),j,'frame://inline/x',repeat('b',64),repeat('c',64),
  'img',1::smallint,1,'math_compute',NULL,'math:'||j,'{}'::jsonb);
 IF j=r THEN INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) VALUES('t',r,z,p_kind,repeat(p_key,64),'active'); END IF;
 INSERT INTO public.math_job_admissions(env,job_id,zid,root_job_id,source_id,previous_job_id) VALUES('t',j,z,r,p_source,pv);
 RETURN o->>'outcome';
END $$;
CREATE FUNCTION public.t_id(p text) RETURNS uuid LANGUAGE sql AS $$ SELECT id FROM public.t_ids WHERE name=p $$;
CREATE FUNCTION public.t_claim(p_kinds text[]) RETURNS uuid LANGUAGE sql AS $$
 SELECT (public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'math_compute',p_kinds)->>'job_id')::uuid $$;
CREATE FUNCTION public.t_succeed(p text) RETURNS void LANGUAGE sql AS $$
 UPDATE public.polis_queue_jobs SET state='succeeded',owner_id=NULL,attempt_id=NULL,locked_until=NULL WHERE env='t' AND job_id=public.t_id(p);
 UPDATE public.polis_queue_attempts SET outcome='succeeded',ended_at=clock_timestamp() WHERE env='t' AND job_id=public.t_id(p);
 UPDATE public.delphi_jobs SET status='succeeded' WHERE env='t' AND job_id=public.t_id(p) $$;
CREATE FUNCTION public.t_refused(p_sql text,p_state text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN EXECUTE p_sql; RETURN false; EXCEPTION WHEN OTHERS THEN IF SQLSTATE<>p_state THEN RAISE EXCEPTION 'expected % got %: %',p_state,SQLSTATE,SQLERRM; END IF; RETURN true; END $$;
CREATE FUNCTION public.t_job(p text) RETURNS text LANGUAGE sql SECURITY DEFINER AS $$
 SELECT q.stage||'/'||q.worker_class||'/'||d.kind FROM public.polis_queue_jobs q JOIN public.delphi_jobs d USING(env,job_id) WHERE q.job_id=public.t_id(p) $$;
CREATE FUNCTION public.t_pass(p text) RETURNS void LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'PASS %',p; END $$;
DO $$ DECLARE f regprocedure; BEGIN FOR f IN SELECT oid::regprocedure FROM pg_proc WHERE pronamespace='public'::regnamespace AND proname LIKE 't\_%' LOOP
 EXECUTE format('GRANT EXECUTE ON FUNCTION %s TO PUBLIC',f); END LOOP; END $$;

SET ROLE t_worker;
DO $$ BEGIN
 IF public.t_admit('A','A',NULL,'tick:1','routing_weights','1')<>'enqueued' THEN RAISE EXCEPTION 'admit A'; END IF;
 IF public.t_admit('B','B',NULL,'tick:1','math_pca','2')<>'enqueued' THEN RAISE EXCEPTION 'admit B'; END IF;
 IF public.t_job('A')<>'math_compute/math_compute/math_compute' THEN RAISE EXCEPTION 'binding'; END IF;
 PERFORM public.t_pass('stage_math_compute_binds_worker_class_math_compute (admission)');
 IF NOT public.t_refused($q$SELECT public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'math_compute')$q$,'P0001')
 THEN RAISE EXCEPTION 'old claim took computed class'; END IF;
 IF public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'delphi')->>'outcome'<>'none' THEN RAISE EXCEPTION 'delphi saw computed'; END IF;
 IF public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'derived',NULL)->>'outcome'<>'none' THEN RAISE EXCEPTION 'overload delegation'; END IF;
 IF NOT public.t_refused($q$SELECT public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'delphi',ARRAY['x'])$q$,'P0001')
 OR NOT public.t_refused($q$SELECT public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'math_compute',ARRAY[]::text[])$q$,'P0001')
 THEN RAISE EXCEPTION 'kind list validation'; END IF;
 PERFORM public.t_pass('a_daemon_that_passes_no_kinds_claims_no_computed_job');
 END $$;
DO $$ BEGIN
 IF public.t_claim(ARRAY['math_pca']) IS DISTINCT FROM public.t_id('B') THEN RAISE EXCEPTION 'pca claim'; END IF;
 IF public.t_claim(ARRAY['math_kmeans']) IS NOT NULL THEN RAISE EXCEPTION 'kmeans claim saw something'; END IF;
 IF public.t_claim(ARRAY['routing_weights']) IS DISTINCT FROM public.t_id('A') THEN RAISE EXCEPTION 'routing claim'; END IF;
 IF public.t_claim(ARRAY['routing_weights','math_pca']) IS NOT NULL THEN RAISE EXCEPTION 'claimed twice'; END IF;
 PERFORM public.t_pass('claim_by_kind_list_takes_only_those_kinds');
 IF public.t_admit('A2','A','A','tick:2','routing_weights','1')<>'enqueued' THEN RAISE EXCEPTION 'admit A2'; END IF;
END $$;
DO $$ BEGIN
 IF public.t_claim(ARRAY['routing_weights']) IS NOT NULL THEN RAISE EXCEPTION 'claimed a job whose previous is running'; END IF;
END $$;
RESET ROLE; SELECT public.t_succeed('A'); SET ROLE t_worker;
DO $$ BEGIN
 IF public.t_claim(ARRAY['routing_weights']) IS DISTINCT FROM public.t_id('A2') THEN RAISE EXCEPTION 'successor not claimed'; END IF;
 PERFORM public.t_pass('admits_routing_weights_with_succeeded_previous (claimed only once its previous succeeded)');
 IF NOT public.t_refused($q$SELECT public.t_admit('A3','A','A','tick:3','routing_weights','1')$q$,'23505') THEN RAISE EXCEPTION 'second successor'; END IF;
 IF public.t_job('A3') IS NOT NULL THEN RAISE EXCEPTION 'refused admission left a job'; END IF;
 PERFORM public.t_pass('second_successor_of_a_job_is_refused');
 IF NOT public.t_refused($q$SELECT public.t_admit('A3','A','A2','tick:2','routing_weights','1')$q$,'23505') THEN RAISE EXCEPTION 'same capture'; END IF;
 PERFORM public.t_pass('refuses_a_second_job_for_the_same_root_and_capture (and pair_admission_binds_pca_edge_once: the same key on the pca source)');
 IF NOT public.t_refused($q$SELECT public.t_admit('R2','R2',NULL,'tick:1','routing_weights','1')$q$,'23505') THEN RAISE EXCEPTION 'two active'; END IF;
 PERFORM public.t_pass('one_active_chain_per_conversation_kind_and_key');
 UPDATE public.math_job_chains SET state='stopped',state_reason='failed',consecutive_failures=1,last_failure_reason='x',updated_at=clock_timestamp() WHERE root_job_id=public.t_id('A');
 PERFORM public.t_pass('chain_record_state_updates_allowed_results_not (state update)');
 IF public.t_admit('R2','R2',NULL,'tick:1','routing_weights','1')<>'enqueued' THEN RAISE EXCEPTION 'new chain same capture'; END IF;
 IF NOT public.t_refused($q$SELECT public.t_admit('X1','R2','R2','tick:1','routing_weights','1')$q$,'23505') THEN RAISE EXCEPTION 'twice in new chain'; END IF;
 PERFORM public.t_pass('new_chain_admits_the_same_capture_once');
 IF NOT public.t_refused($q$SELECT public.t_admit('X1','R2','A2','tick:9','routing_weights','1')$q$,'23503') THEN RAISE EXCEPTION 'previous from another chain'; END IF;
 IF NOT public.t_refused($q$SELECT public.t_admit('X2','R2','R2','tick:8','routing_weights','1',(SELECT z2 FROM public.t_z))$q$,'23503') THEN RAISE EXCEPTION 'other conversation'; END IF;
 PERFORM public.t_pass('refuses_previous_from_another_conversation (or another chain)');
 IF NOT public.t_refused($q$INSERT INTO public.math_job_admissions(env,job_id,zid,root_job_id,source_id,previous_job_id) SELECT 't',public.t_id('R2'),z1,public.t_id('R2'),'s',public.t_id('R2') FROM public.t_z$q$,'23514') THEN RAISE EXCEPTION 'self'; END IF;
 PERFORM public.t_pass('refuses_an_input_that_is_the_job_itself');
 INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) SELECT 't',public.t_id('A2'),z1,'a_kind_no_migration_names',repeat('9',64),'stopped' FROM public.t_z;
 DELETE FROM public.math_job_chains WHERE root_job_id=public.t_id('A2') AND kind='a_kind_no_migration_names';
 IF NOT public.t_refused($q$INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) SELECT 't',public.t_id('A2'),z1,'Bad Kind',repeat('9',64),'active' FROM public.t_z$q$,'23514') THEN RAISE EXCEPTION 'kind format'; END IF;
 PERFORM public.t_pass('roles_are_checked_in_rust_not_sql (any well-formed kind is admitted; only its form is checked)');
 INSERT INTO public.math_job_inputs(env,zid,digest,body) SELECT 't',z1,encode(sha256('\x01'::bytea),'hex'),'\x01' FROM public.t_z;
 IF NOT public.t_refused($q$INSERT INTO public.math_job_inputs(env,zid,digest,body) SELECT 't',z1,encode(sha256('\x01'::bytea),'hex'),'\x01' FROM public.t_z$q$,'23505')
 OR NOT public.t_refused($q$INSERT INTO public.math_job_inputs(env,zid,digest,body) SELECT 't',z1,repeat('0',64),'\x01' FROM public.t_z$q$,'23514') THEN RAISE EXCEPTION 'inputs'; END IF;
 PERFORM public.t_pass('stored_input_is_written_once_per_digest');
END $$;
DO $$ BEGIN IF public.t_claim(ARRAY['routing_weights']) IS DISTINCT FROM public.t_id('R2') THEN RAISE EXCEPTION 'claim R2'; END IF; END $$;
-- Results: a routing result for A, a k-means chain and result whose facts
-- would name a participant.
RESET ROLE; SELECT public.t_succeed('B'); SET ROLE t_worker;
DO $$ BEGIN
 INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,input_digest,output,output_sha256,facts)
  SELECT 't',public.t_id('A'),z1,public.t_id('A'),repeat('1',64),1,repeat('d',40),encode(sha256('\x01'::bytea),'hex'),'\x02',encode(sha256('\x02'::bytea),'hex'),'{"n":"1"}' FROM public.t_z;
 PERFORM public.t_admit('K','K',NULL,public.t_id('B')::text,'math_kmeans','3');
END $$;
DO $$ BEGIN IF public.t_claim(ARRAY['math_kmeans']) IS DISTINCT FROM public.t_id('K') THEN RAISE EXCEPTION 'claim K'; END IF; END $$;
RESET ROLE; SELECT public.t_succeed('K'); SET ROLE t_worker;
DO $$ BEGIN
 INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,output,output_sha256,facts)
  SELECT 't',public.t_id('K'),z1,public.t_id('K'),repeat('3',64),1,repeat('d',40),'\x03',encode(sha256('\x03'::bytea),'hex'),'{"n":"participant 777"}' FROM public.t_z;
 IF NOT public.t_refused($q$UPDATE public.math_job_results SET order_key=2$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.math_job_inputs SET body=body$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.math_job_admissions SET source_id=source_id$q$,'42501') THEN RAISE EXCEPTION 'update allowed'; END IF;
 BEGIN DELETE FROM public.math_job_results WHERE job_id=public.t_id('K'); RAISE EXCEPTION 'rollback' USING ERRCODE='P0099'; EXCEPTION WHEN SQLSTATE 'P0099' THEN NULL; END;
END $$ ;
RESET ROLE;
-- The negative control for the barrier: the same view without it.
CREATE VIEW public.t_plain_routing AS
 SELECT r.env,r.zid,r.chain_key,r.root_job_id,r.job_id,r.order_key,r.code_digest,r.output,r.output_sha256,r.facts,r.created_at,
  c.state AS chain_state,c.state_reason AS chain_state_reason
 FROM public.math_job_results r JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id
 WHERE c.kind='routing_weights';
GRANT SELECT ON public.t_plain_routing TO t_reader;
SET ROLE t_exec;
DO $$ BEGIN
 IF NOT public.t_refused($q$DELETE FROM public.math_job_results$q$,'42501') OR NOT public.t_refused($q$SELECT * FROM public.math_job_results$q$,'42501')
 OR NOT public.t_refused($q$SELECT public.math_job_delete('t',public.t_id('A'))$q$,'42501') THEN RAISE EXCEPTION 'executor reached computed tables'; END IF;
 PERFORM public.t_pass('result_update_refused_delete_allowed_for_math_worker_only');
END $$;
SET ROLE t_reader;
DO $$ DECLARE n integer; BEGIN
 SELECT count(*) INTO n FROM public.math_routing_weights;
 IF n<>1 OR EXISTS(SELECT 1 FROM public.math_routing_weights WHERE job_id=public.t_id('K')) THEN RAISE EXCEPTION 'view rows %',n; END IF;
 PERFORM public.t_pass('view_exposes_no_kmeans_row');
 -- Any role may choose these: a hash join puts the reader's condition on the
 -- scan of every result row unless the barrier holds it back. (With a nested
 -- loop the planner may check the cheap join equality first and never reach
 -- the k-means row, which would make the control below prove nothing.)
 SET LOCAL enable_nestloop=off; SET LOCAL enable_mergejoin=off;
 SELECT count(*) INTO n FROM public.math_routing_weights WHERE (facts->>'n')::integer>0;
 IF n<>1 THEN RAISE EXCEPTION 'cast filter'; END IF;
 IF NOT (SELECT 'security_barrier=true'=ANY(reloptions) FROM pg_class WHERE oid='public.math_routing_weights'::regclass) THEN RAISE EXCEPTION 'no barrier'; END IF;
 PERFORM public.t_pass('view_refuses_to_leak_a_kmeans_row_through_an_error');
 BEGIN
  SELECT count(*) INTO n FROM public.t_plain_routing WHERE (facts->>'n')::integer>0;
  RAISE EXCEPTION 'the view without the barrier did not leak';
 EXCEPTION WHEN invalid_text_representation THEN
  IF SQLERRM NOT LIKE '%participant 777%' THEN RAISE EXCEPTION 'unexpected error: %',SQLERRM; END IF;
 END;
 PERFORM public.t_pass('the_same_query_on_a_view_without_the_barrier_leaks_the_kmeans_row (negative control)');
 IF NOT public.t_refused($q$SELECT * FROM public.math_job_results$q$,'42501') OR NOT public.t_refused($q$SELECT * FROM public.math_job_chains$q$,'42501')
 OR NOT public.t_refused($q$SELECT * FROM public.math_main$q$,'42501') OR NOT public.t_refused($q$SELECT * FROM public.polis_queue_jobs$q$,'42501') THEN RAISE EXCEPTION 'reader reads more'; END IF;
 PERFORM public.t_pass('web_loader_role_reads_the_view_only');
END $$;
SET ROLE t_worker;
DO $$ BEGIN
 PERFORM count(*) FROM public.math_main; PERFORM count(*) FROM public.votes;
 IF NOT public.t_refused($q$UPDATE public.math_main SET modified=modified$q$,'42501') OR NOT public.t_refused($q$DELETE FROM public.math_main WHERE false$q$,'42501')
 OR NOT public.t_refused($q$DELETE FROM public.votes WHERE false$q$,'42501') OR NOT public.t_refused($q$SELECT * FROM public.comments$q$,'42501') THEN RAISE EXCEPTION 'worker writes math'; END IF;
 PERFORM public.t_pass('math_worker_role_cannot_write_math_main (reads math_main and votes, writes neither)');
END $$;
DO $$ DECLARE plan text=''; l text; BEGIN
 SET LOCAL enable_seqscan=off;
 FOR l IN EXECUTE 'EXPLAIN SELECT job_id FROM public.math_job_results WHERE env=''t'' AND chain_key=repeat(''1'',64) ORDER BY order_key DESC LIMIT 1' LOOP plan=plan||l||' '; END LOOP;
 IF plan NOT LIKE '%math_job_results_newest%' THEN RAISE EXCEPTION 'plan %',plan; END IF;
 PERFORM public.t_pass('newest_result_of_a_chain_is_one_index_read');
END $$;
-- The delete function, and the exit-proof exemption for this stage only.
SET ROLE t_exec;
SELECT 'pipeline admission: '||(public.pd_enqueue('t',(SELECT z1 FROM public.t_z),'pipe','t','pipe-1',repeat('a',64),gen_random_uuid(),public.t_id('D'),'frame://inline/x',repeat('b',64),repeat('c',64),
  'img',1::smallint,3,'delphi_full_pipeline',NULL,'pipeline',jsonb_build_object('k',1))->>'outcome');
DO $$ DECLARE g jsonb; BEGIN
 g=public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'delphi');
 IF g->>'job_id' IS DISTINCT FROM public.t_id('D')::text THEN RAISE EXCEPTION 'delphi claim %',g; END IF;
 IF NOT public.t_refused(format($q$SELECT public.pq_end_attempt('t',%L::uuid,%L::uuid,%L::uuid,%L::bigint,'permanent','x',false)$q$,g->>'job_id',g->>'owner_id',g->>'attempt_id',g->>'lease_epoch'),'P0001')
 THEN RAISE EXCEPTION 'delphi ended without proof %',g; END IF;
 PERFORM public.t_pass('exit_proof_still_required_for_every_other_stage');
END $$;
RESET ROLE;
SELECT public.t_succeed('A2');
SELECT public.t_succeed('R2');
SET ROLE t_worker;
-- F follows R2 in the active chain (chain A was stopped above, and a stopped
-- chain's jobs are never claimed).
SELECT public.t_admit('F','R2','R2','tick:3','routing_weights','1');
DO $$ DECLARE g jsonb; BEGIN
 g=public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'math_compute',ARRAY['routing_weights']);
 IF g->>'job_id' IS DISTINCT FROM public.t_id('F')::text THEN RAISE EXCEPTION 'claim F %',g; END IF;
 IF public.math_job_delete('t',public.t_id('F'))<>'not_finished' THEN RAISE EXCEPTION 'running deleted'; END IF;
 IF public.pq_end_attempt('t',(g->>'job_id')::uuid,(g->>'owner_id')::uuid,(g->>'attempt_id')::uuid,(g->>'lease_epoch')::bigint,'permanent','failed',false)->>'outcome'<>'dead'
 THEN RAISE EXCEPTION 'computed end without proof'; END IF;
 PERFORM public.t_pass('a computed attempt ends without exit proof');
END $$;
-- The delete runs in its own transaction: the queue's deferred binding check
-- runs at commit for every job the transaction changed.
DO $$ BEGIN
 IF public.math_job_delete('t',public.t_id('D'))<>'other_stage' THEN RAISE EXCEPTION 'other stage'; END IF;
 IF public.math_job_delete('t',public.t_id('A'))<>'has_result'
 OR public.math_job_delete('t',public.t_id('B'))<>'named' OR public.math_job_delete('t',public.t_id('R2'))<>'named' THEN RAISE EXCEPTION 'named'; END IF;
 PERFORM public.t_pass('delete_function_refuses_another_stage_and_a_named_job (an active chain''s root)');
 IF public.math_job_delete('t',public.t_id('K'))<>'has_result' THEN RAISE EXCEPTION 'checkpoint'; END IF;
 PERFORM public.t_pass('delete_function_refuses_a_checkpoints_job');
 IF public.math_job_delete('t',public.t_id('F'))<>'deleted' THEN RAISE EXCEPTION 'delete F'; END IF;
 -- The stopped chain A: its tail first, then its root (once its result is
 -- gone), which takes the chain's record with it.
 DELETE FROM public.math_job_results WHERE job_id=public.t_id('A');
 IF public.math_job_delete('t',public.t_id('A'))<>'named' THEN RAISE EXCEPTION 'root with a later job'; END IF;
 IF public.math_job_delete('t',public.t_id('A2'))<>'deleted' THEN RAISE EXCEPTION 'delete A2'; END IF;
 IF public.math_job_delete('t',public.t_id('A'))<>'deleted' THEN RAISE EXCEPTION 'delete A'; END IF;
 IF EXISTS(SELECT 1 FROM public.math_job_chains WHERE root_job_id=public.t_id('A')) THEN RAISE EXCEPTION 'chain record kept'; END IF;
 PERFORM public.t_pass('a_stopped_chain_is_deleted_root_last_with_its_record');
END $$;
RESET ROLE;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM public.polis_queue_jobs WHERE job_id=public.t_id('F')) OR EXISTS(SELECT 1 FROM public.delphi_jobs WHERE job_id=public.t_id('F'))
 OR EXISTS(SELECT 1 FROM public.polis_queue_attempts WHERE job_id=public.t_id('F')) OR EXISTS(SELECT 1 FROM public.math_job_admissions WHERE job_id=public.t_id('F'))
 OR EXISTS(SELECT 1 FROM public.polis_queue_heads WHERE product_key='math:'||public.t_id('F')) OR EXISTS(SELECT 1 FROM public.polis_queue_runs WHERE product_key='math:'||public.t_id('F'))
 OR NOT EXISTS(SELECT 1 FROM public.polis_queue_jobs WHERE job_id=public.t_id('D')) THEN RAISE EXCEPTION 'delete left rows or took others'; END IF;
 PERFORM public.t_pass('delete function removes a finished computed job with no result, and only it');
 IF NOT public.t_refused($q$UPDATE public.polis_queue_jobs SET worker_class='delphi' WHERE job_id=public.t_id('B')$q$,'23514') THEN RAISE EXCEPTION 'class bind'; END IF;
 PERFORM public.t_pass('stage_math_compute_binds_worker_class_math_compute (check)');
END $$;
-- ------------------------------------------------ retention and splicing
INSERT INTO t_ids(name) SELECT unnest(ARRAY['J1','J2','J3','J4','J5','J6','J7','J8','V0','V1','V2','W0','W1','Y0','Z0','P','Q']);
-- Test helpers: a queue admission with no chain row; a job's success, as the
-- superuser (the worker's role cannot write queue rows); a result.
CREATE FUNCTION public.t_enq(p_job text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE j uuid=(SELECT id FROM public.t_ids WHERE name=p_job); z integer=(SELECT z1 FROM public.t_z);
BEGIN RETURN public.pd_enqueue('t',z,'math:'||j,'math',j::text,repeat('a',64),gen_random_uuid(),j,'frame://inline/x',repeat('b',64),repeat('c',64),
  'img',1::smallint,1,'math_compute',NULL,'math:'||j,'{}'::jsonb)->>'outcome'; END $$;
CREATE FUNCTION public.t_done(p text) RETURNS void LANGUAGE sql SECURITY DEFINER AS $$ SELECT public.t_succeed(p) $$;
CREATE FUNCTION public.t_result(p text,p_root text,p_key text,p_order bigint) RETURNS void LANGUAGE sql AS $$
 INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,output,output_sha256)
 SELECT 't',public.t_id(p),z1,public.t_id(p_root),repeat(p_key,64),p_order,repeat('d',40),'\x05',encode(sha256('\x05'::bytea),'hex') FROM public.t_z $$;
CREATE FUNCTION public.t_prev(p text) RETURNS uuid LANGUAGE sql SECURITY DEFINER AS $$
 SELECT previous_job_id FROM public.math_job_admissions WHERE env='t' AND job_id=public.t_id(p) $$;
CREATE FUNCTION public.t_gone(p text) RETURNS boolean LANGUAGE sql SECURITY DEFINER AS $$
 SELECT NOT EXISTS(SELECT 1 FROM public.polis_queue_jobs WHERE job_id=public.t_id(p))
 AND NOT EXISTS(SELECT 1 FROM public.delphi_jobs WHERE job_id=public.t_id(p))
 AND NOT EXISTS(SELECT 1 FROM public.polis_queue_attempts WHERE job_id=public.t_id(p))
 AND NOT EXISTS(SELECT 1 FROM public.math_job_admissions WHERE job_id=public.t_id(p))
 AND NOT EXISTS(SELECT 1 FROM public.polis_queue_runs WHERE product_key='math:'||public.t_id(p))
 AND NOT EXISTS(SELECT 1 FROM public.polis_queue_heads WHERE product_key='math:'||public.t_id(p)) $$;
GRANT EXECUTE ON FUNCTION public.t_enq(text),public.t_done(text),public.t_result(text,text,text,bigint),public.t_prev(text),public.t_gone(text) TO PUBLIC;
-- A claim is its own statement: a job admitted in a statement becomes
-- eligible only to a later one (eligible_at against statement_timestamp()).
CREATE FUNCTION public.t_take(p_kinds text[],p text) RETURNS void LANGUAGE plpgsql AS $$
DECLARE got uuid=public.t_claim(p_kinds); BEGIN
 IF got IS DISTINCT FROM public.t_id(p) THEN RAISE EXCEPTION 'claim expected % got %',COALESCE(p,'none'),got; END IF; END $$;
GRANT EXECUTE ON FUNCTION public.t_take(text[],text) TO PUBLIC;
SET ROLE t_worker;
-- A routing chain J1..J5, each finished with a result; J6 admitted and running.
SELECT public.t_admit('J1','J1',NULL,'tick:1','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J1');
SELECT public.t_done('J1'), public.t_result('J1','J1','5',1), public.t_admit('J2','J1','J1','tick:2','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J2');
SELECT public.t_done('J2'), public.t_result('J2','J1','5',2), public.t_admit('J3','J1','J2','tick:3','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J3');
SELECT public.t_done('J3'), public.t_result('J3','J1','5',3), public.t_admit('J4','J1','J3','tick:4','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J4');
SELECT public.t_done('J4'), public.t_result('J4','J1','5',4), public.t_admit('J5','J1','J4','tick:5','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J5');
SELECT public.t_done('J5'), public.t_result('J5','J1','5',5), public.t_admit('J6','J1','J5','tick:6','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],'J6');
-- A log line on J3's attempt, so the delete is seen to remove log lines.
RESET ROLE;
INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) SELECT 't',attempt_id,0,'stdout','x' FROM polis_queue_attempts WHERE job_id=t_id('J3');
SET ROLE t_worker;
-- Checkpoints: J2 and J4 keep their results. The root's result and those of
-- J3 and J5 (between checkpoints) are deleted by the worker's plain DELETE.
DELETE FROM math_job_results WHERE job_id IN (t_id('J1'),t_id('J3'),t_id('J5'));
DO $$ BEGIN
 IF public.math_job_delete('t',public.t_id('J5'))<>'successor_unfinished' THEN RAISE EXCEPTION 'spliced before the successor finished'; END IF;
 IF public.math_job_delete('t',public.t_id('J1'))<>'named' THEN RAISE EXCEPTION 'active root deleted'; END IF;
END $$;
DO $$ BEGIN PERFORM public.t_done('J6'); PERFORM public.t_result('J6','J1','5',6); END $$;
DO $$ BEGIN
 IF public.math_job_delete('t',public.t_id('J3'))<>'deleted' THEN RAISE EXCEPTION 'delete J3'; END IF;
 IF public.math_job_delete('t',public.t_id('J5'))<>'deleted' THEN RAISE EXCEPTION 'delete J5'; END IF;
END $$;
DO $$ BEGIN
 IF NOT public.t_gone('J3') OR NOT public.t_gone('J5') THEN RAISE EXCEPTION 'a dropped job left rows'; END IF;
 IF public.t_prev('J2') IS DISTINCT FROM public.t_id('J1') OR public.t_prev('J4') IS DISTINCT FROM public.t_id('J2')
 OR public.t_prev('J6') IS DISTINCT FROM public.t_id('J4') THEN RAISE EXCEPTION 'chain not spliced'; END IF;
 IF (SELECT count(*) FROM public.math_job_results WHERE chain_key=repeat('5',64))<>3
 OR EXISTS(SELECT 1 FROM unnest(ARRAY['J1','J2','J4','J6']) n WHERE public.t_gone(n)) THEN RAISE EXCEPTION 'a kept job or result went'; END IF;
 IF public.t_admit('J7','J1','J6','tick:7','routing_weights','5')<>'enqueued' THEN RAISE EXCEPTION 'admit J7'; END IF;
 IF NOT public.t_refused($q$SELECT public.t_admit('J8','J1','J6','tick:8','routing_weights','5')$q$,'23505') THEN RAISE EXCEPTION 'second successor of the tail'; END IF;
END $$;
SELECT public.t_take(ARRAY['routing_weights'],'J7');
SELECT public.t_admit('J8','J1','J7','tick:8','routing_weights','5');
SELECT public.t_take(ARRAY['routing_weights'],NULL);
SELECT public.t_pass('retention_keeps_current_and_checkpoints_and_drops_between');
RESET ROLE;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM polis_queue_logs l JOIN polis_queue_attempts a USING(env,attempt_id) WHERE a.job_id=t_id('J3'))
 OR (SELECT count(*) FROM polis_queue_logs WHERE env='t')<>0 THEN RAISE EXCEPTION 'log lines kept'; END IF;
 PERFORM public.t_pass('a dropped job''s log lines go with it');
END $$;
SET ROLE t_worker;
-- A splice never makes a waiting job claimable: V1 dead, V2 waiting on it.
SELECT public.t_admit('V0','V0',NULL,'tick:1','math_pca','8');
SELECT public.t_take(ARRAY['math_pca'],'V0');
SELECT public.t_done('V0'), public.t_admit('V1','V0','V0','tick:2','math_pca','8');
DO $$ DECLARE g jsonb; BEGIN
 g=public.pq_claim('t',1::smallint,gen_random_uuid(),gen_random_uuid(),30,'math_compute',ARRAY['math_pca']);
 IF g->>'job_id' IS DISTINCT FROM public.t_id('V1')::text THEN RAISE EXCEPTION 'claim V1 %',g; END IF;
 IF public.pq_end_attempt('t',(g->>'job_id')::uuid,(g->>'owner_id')::uuid,(g->>'attempt_id')::uuid,(g->>'lease_epoch')::bigint,'permanent','failed',false)->>'outcome'<>'dead'
 THEN RAISE EXCEPTION 'V1 not dead'; END IF;
 PERFORM public.t_admit('V2','V0','V1','tick:3','math_pca','8');
END $$;
DO $$ BEGIN
 IF public.math_job_delete('t',public.t_id('V1'))<>'successor_unfinished' THEN RAISE EXCEPTION 'spliced a dead job before its waiting successor'; END IF;
 IF public.t_claim(ARRAY['math_pca']) IS NOT NULL THEN RAISE EXCEPTION 'the successor of a dead job was claimed'; END IF;
 PERFORM public.t_pass('a_splice_never_makes_a_waiting_job_claimable');
END $$;
-- A superseded or stopped chain's queued job is never claimed.
SELECT public.t_admit('W0','W0',NULL,'tick:1','routing_weights','6');
SELECT public.t_take(ARRAY['routing_weights'],'W0');
DO $$ BEGIN
 PERFORM public.t_done('W0');
 PERFORM public.t_admit('W1','W0','W0','tick:2','routing_weights','6');
 UPDATE public.math_job_chains SET state='superseded',state_reason='tick reset',updated_at=clock_timestamp() WHERE root_job_id=public.t_id('W0');
 IF public.t_admit('Y0','Y0',NULL,'tick:1','routing_weights','6')<>'enqueued' THEN RAISE EXCEPTION 'admit Y0'; END IF;
END $$;
DO $$ BEGIN
 IF public.t_claim(ARRAY['routing_weights']) IS DISTINCT FROM public.t_id('Y0') THEN RAISE EXCEPTION 'claim Y0'; END IF;
 IF public.t_claim(ARRAY['routing_weights']) IS NOT NULL THEN RAISE EXCEPTION 'a superseded chain''s job was claimed'; END IF;
 UPDATE public.math_job_chains SET state='stopped',state_reason='x',updated_at=clock_timestamp() WHERE root_job_id=public.t_id('W0');
 IF public.t_claim(ARRAY['routing_weights']) IS NOT NULL THEN RAISE EXCEPTION 'a stopped chain''s job was claimed'; END IF;
 PERFORM public.t_pass('a_superseded_or_stopped_chains_queued_job_is_never_claimed');
END $$;
-- Two admissions naming each other, inserted in one statement: the keys
-- allow it at statement end, and neither job is ever claimable.
SELECT public.t_admit('Z0','Z0',NULL,'tick:1','routing_weights','7');
SELECT public.t_take(ARRAY['routing_weights'],'Z0');
DO $$ BEGIN
 PERFORM public.t_done('Z0');
 IF public.t_enq('P')<>'enqueued' OR public.t_enq('Q')<>'enqueued' THEN RAISE EXCEPTION 'enqueue P Q'; END IF;
 INSERT INTO public.math_job_admissions(env,job_id,zid,root_job_id,source_id,previous_job_id)
  SELECT 't',public.t_id('P'),z1,public.t_id('Z0'),'cycle:1',public.t_id('Q') FROM public.t_z
  UNION ALL SELECT 't',public.t_id('Q'),z1,public.t_id('Z0'),'cycle:2',public.t_id('P') FROM public.t_z;
END $$;
DO $$ BEGIN
 IF public.t_claim(ARRAY['routing_weights','math_pca','math_kmeans']) IS NOT NULL THEN RAISE EXCEPTION 'a job of a cycle was claimed'; END IF;
 PERFORM public.t_pass('a_two_row_admission_cycle_inserted_in_one_statement_is_never_claimable');
END $$;
-- What the worker's role may change: no admission directly, no chain's identity.
DO $$ BEGIN
 IF NOT public.t_refused($q$DELETE FROM public.math_job_admissions WHERE job_id=public.t_id('J8')$q$,'42501') THEN RAISE EXCEPTION 'admission deleted directly'; END IF;
 PERFORM public.t_pass('the_math_worker_cannot_delete_an_admission_directly');
 IF NOT public.t_refused($q$UPDATE public.math_job_chains SET kind='routing_weights' WHERE kind='math_kmeans'$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.math_job_chains SET chain_key=repeat('1',64)$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.math_job_chains SET zid=zid$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.math_job_chains SET root_job_id=root_job_id$q$,'42501') THEN RAISE EXCEPTION 'chain identity changed'; END IF;
 PERFORM public.t_pass('a_chain_records_kind_key_conversation_and_root_never_change');
END $$;
-- The worker reads five columns of the queue's jobs, and no others.
DO $$ BEGIN
 PERFORM count(*) FROM (SELECT env,job_id,stage,state,updated_at FROM public.polis_queue_jobs) x;
 IF NOT public.t_refused($q$SELECT * FROM public.polis_queue_jobs$q$,'42501') OR NOT public.t_refused($q$SELECT owner_id FROM public.polis_queue_jobs$q$,'42501')
 OR NOT public.t_refused($q$SELECT run_id FROM public.polis_queue_jobs$q$,'42501')
 OR NOT public.t_refused($q$UPDATE public.polis_queue_jobs SET state=state WHERE false$q$,'42501') THEN RAISE EXCEPTION 'worker reads or writes more of the queue'; END IF;
END $$;
RESET ROLE;
DO $$ BEGIN
 IF (SELECT string_agg(attname,',' ORDER BY attname) FROM pg_attribute WHERE attrelid='public.polis_queue_jobs'::regclass AND attnum>0 AND NOT attisdropped
  AND has_column_privilege('polis_math_worker',attrelid,attnum,'SELECT'))<>'env,job_id,stage,state,updated_at'
 OR has_table_privilege('polis_math_worker','public.polis_queue_jobs','SELECT') THEN RAISE EXCEPTION 'queue columns readable by the worker'; END IF;
 PERFORM public.t_pass('the_math_worker_reads_five_queue_columns_and_no_others');
END $$;
SQL
grep -o "PASS .*" "$WORK/behaviour.txt"
[ "$(grep -c "PASS " "$WORK/behaviour.txt")" = 35 ] || fail "behaviour pass count"

# ------------------------------------------------------- concurrent sessions
# Two sessions at once, each its own psql, on the behaviour database. The
# first session's transaction pauses in pg_sleep at the point that matters;
# the second starts only once the first is seen sleeping in pg_stat_activity.
# Each chain has a kind of its own, so no claim here takes another chain's job.
psql_su -d t -f - > "$WORK/concurrent-setup.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/concurrent-setup.txt"; fail "concurrent setup"; }
\set ON_ERROR_STOP 1
INSERT INTO t_ids(name) SELECT unnest(ARRAY['D1','D2','D3','C1','C2','C3','C4','C5']);
SET ROLE t_worker;
-- A completion's chain: D1 and D2 succeeded with no result, D3 running.
SELECT public.t_admit('D1','D1',NULL,'tick:1','concurrent_completion','c');
SELECT public.t_take(ARRAY['concurrent_completion'],'D1');
SELECT public.t_done('D1'), public.t_admit('D2','D1','D1','tick:2','concurrent_completion','c');
SELECT public.t_take(ARRAY['concurrent_completion'],'D2');
SELECT public.t_done('D2'), public.t_admit('D3','D1','D2','tick:3','concurrent_completion','c');
SELECT public.t_take(ARRAY['concurrent_completion'],'D3');
-- Two deletes' chain: C1..C5, all succeeded, no results.
SELECT public.t_admit('C1','C1',NULL,'tick:1','concurrent_deletes','e');
SELECT public.t_take(ARRAY['concurrent_deletes'],'C1');
SELECT public.t_done('C1'), public.t_admit('C2','C1','C1','tick:2','concurrent_deletes','e');
SELECT public.t_take(ARRAY['concurrent_deletes'],'C2');
SELECT public.t_done('C2'), public.t_admit('C3','C1','C2','tick:3','concurrent_deletes','e');
SELECT public.t_take(ARRAY['concurrent_deletes'],'C3');
SELECT public.t_done('C3'), public.t_admit('C4','C1','C3','tick:4','concurrent_deletes','e');
SELECT public.t_take(ARRAY['concurrent_deletes'],'C4');
SELECT public.t_done('C4'), public.t_admit('C5','C1','C4','tick:5','concurrent_deletes','e');
SELECT public.t_take(ARRAY['concurrent_deletes'],'C5');
SELECT public.t_done('C5');
SQL
# Wait until the session named $1 is in pg_sleep.
sleeping() {
  for _ in $(seq 1 100); do
    [ "$(scalar t "SELECT count(*) FROM pg_stat_activity WHERE application_name='$1' AND query LIKE '%pg_sleep%'")" = 1 ] && return 0; sleep 0.1; done
  return 1
}

# (a) A delete beside a completion. The completion inserts D3's result (its
# key takes a share lock on D3's chain link), pauses, then changes its chain
# record and finishes D3. The delete of D2, run during the pause, holds the
# chain record while it looks at D3: it must answer successor_unfinished
# without waiting on D3's link, and the completion must commit. A delete
# that locked the link would wait on the completion while the completion
# waited on it, and PostgreSQL would abort one of them as a deadlock.
psql_su -d t -At > "$WORK/completion.txt" 2>&1 <<'SQL' &
\set ON_ERROR_STOP 1
SET application_name='t_completion'; SET deadlock_timeout='1s'; SET statement_timeout='20s';
SET ROLE t_worker;
BEGIN;
SELECT public.t_result('D3','D1','c',3);
SELECT pg_sleep(2);
UPDATE public.math_job_chains SET consecutive_failures=0,updated_at=clock_timestamp() WHERE env='t' AND root_job_id=public.t_id('D1');
SELECT public.t_done('D3');
COMMIT;
SELECT 'completion committed';
SQL
COMPLETION=$!
sleeping t_completion || fail "the completion session never reached its pause"
DELETE_OK=0
psql_su -d t -At -c "SET deadlock_timeout='1s'" -c "SET statement_timeout='20s'" -c "SET ROLE t_worker" \
  -c "SELECT 'delete D2: '||public.math_job_delete('t',public.t_id('D2'))" > "$WORK/delete-beside.txt" 2>&1 || DELETE_OK=$?
COMPLETION_OK=0; wait $COMPLETION || COMPLETION_OK=$?
cat "$WORK/delete-beside.txt" "$WORK/completion.txt" | grep -E 'delete D2|committed|ERROR|DETAIL' || true
[ "$DELETE_OK" = 0 ] && [ "$COMPLETION_OK" = 0 ] || fail "a delete beside a completion: a session failed (deadlock?)"
grep -qx 'delete D2: successor_unfinished' "$WORK/delete-beside.txt" || fail "a delete beside a completion did not answer successor_unfinished"
grep -qx 'completion committed' "$WORK/completion.txt" || fail "the completion did not commit"
[ "$(scalar t "SELECT q.state||'/'||(SELECT count(*) FROM math_job_results r WHERE r.job_id=t_id('D3'))||'/'||(t_prev('D3')=t_id('D2'))::text FROM polis_queue_jobs q WHERE q.job_id=t_id('D3')")" = "succeeded/1/true" ] \
  || fail "the completion's job, result or chain link after the delete"
echo "PASS a_delete_beside_a_completion_answers_successor_unfinished_and_never_deadlocks"

# (b) Two deletes of neighbouring jobs in one chain at once. The first
# deletes C2 and holds its transaction open; the second deletes C3 meanwhile.
# The second must read C3's previous only after the first commits (C1, not
# the deleted C2), so both answer deleted and the chain reads C1, C4, C5.
psql_su -d t -At > "$WORK/delete-first.txt" 2>&1 <<'SQL' &
\set ON_ERROR_STOP 1
SET application_name='t_delete_first'; SET statement_timeout='20s';
SET ROLE t_worker;
BEGIN;
SELECT 'delete C2: '||public.math_job_delete('t',public.t_id('C2'));
SELECT pg_sleep(2);
COMMIT;
SQL
FIRST=$!
sleeping t_delete_first || fail "the first delete never reached its pause"
SECOND_OK=0
psql_su -d t -At -c "SET statement_timeout='20s'" -c "SET ROLE t_worker" \
  -c "SELECT 'delete C3: '||public.math_job_delete('t',public.t_id('C3'))" > "$WORK/delete-second.txt" 2>&1 || SECOND_OK=$?
FIRST_OK=0; wait $FIRST || FIRST_OK=$?
cat "$WORK/delete-first.txt" "$WORK/delete-second.txt" | grep -E 'delete C|ERROR|DETAIL' || true
[ "$FIRST_OK" = 0 ] && [ "$SECOND_OK" = 0 ] || fail "two deletes of neighbouring jobs: a session failed"
grep -qx 'delete C2: deleted' "$WORK/delete-first.txt" && grep -qx 'delete C3: deleted' "$WORK/delete-second.txt" \
  || fail "two deletes of neighbouring jobs did not both answer deleted"
[ "$(scalar t "SELECT (t_prev('C4')=t_id('C1'))::text||'/'||(t_prev('C5')=t_id('C4'))::text||'/'||t_gone('C2')::text||'/'||t_gone('C3')::text||'/'||(SELECT count(*) FROM math_job_admissions WHERE root_job_id=t_id('C1'))")" = "true/true/true/true/3" ] \
  || fail "the chain after two neighbouring deletes is not C1, C4, C5"
echo "PASS two_deletes_of_neighbouring_jobs_in_one_chain_both_succeed_and_leave_one_list"

# ------------------------------------------- functions changed, and nothing else
newdb f; up f
diff <(defs m50) <(defs f) | grep '^[<>]' | cut -f1 | sort -u > $WORK/changed.txt || true
EXPECTED="> math_job_delete(text,uuid)
> pd_enqueue(text,integer,text,text,text,text,uuid,uuid,text,text,text,text,smallint,integer,text,text,text,jsonb)
> pd_finalize(text,uuid,uuid,uuid,bigint,text,text)
> pd_queue_binding()
> pd_release_scope(text,text)
> pq_claim(text,smallint,uuid,uuid,integer,text,text[])
> pq_class_depth(text,text)
> pq_end_attempt(text,uuid,uuid,uuid,bigint,text,text,boolean,timestamp with time zone)
> pq_reap(text,uuid,integer,text)
> pq_reap_one(text,uuid)"
GOT=$(grep '^>' $WORK/changed.txt || true)
[ "$GOT" = "$EXPECTED" ] || { echo "$GOT"; fail "changed function set"; }
echo "PASS only the named functions change; the earlier pq_claim(text,smallint,uuid,uuid,integer,text) is byte for byte 000050's"

# ---------------------------------------------------------------------- down
psql_su -d postgres -c "DROP DATABASE t" >/dev/null
for r in t_worker t_exec t_reader; do psql_su -d postgres -c "DROP ROLE $r" >/dev/null; done
psql_su -d f -c "INSERT INTO math_job_inputs(env,zid,digest,body) VALUES('t',1,encode(sha256('\x01'::bytea),'hex'),'\x01')" >/dev/null
if down f >/dev/null 2>$WORK/down.err; then fail "down ran while a computed record exists"; fi
grep -q "computed jobs exist" $WORK/down.err || { cat $WORK/down.err; fail "down refusal reason"; }
[ "$(scalar f "SELECT to_regclass('public.math_job_inputs') IS NOT NULL")" = t ] || fail "refused down changed something"
echo "PASS the down refuses while any computed record exists, and changes nothing"
psql_su -d f -c "DELETE FROM math_job_inputs" >/dev/null
down f >/dev/null
[ "$(defs f)" = "$(defs m50)" ] || fail "function definitions after down"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only f | grep -Ev 'restrict [A-Za-z0-9]+$' > $WORK/f.dump
docker exec "$CONTAINER" pg_dump -U postgres --schema-only m50 | grep -Ev 'restrict [A-Za-z0-9]+$' > $WORK/m50.dump
diff -q $WORK/m50.dump $WORK/f.dump >/dev/null || { diff $WORK/m50.dump $WORK/f.dump | head -20; fail "schema after down"; }
[ "$(scalar f "SELECT count(*) FROM pg_roles WHERE rolname IN ('polis_math_worker','polis_routing_reader')")" = 0 ] || fail "roles after down"
echo "PASS the down restores every public function definition and the whole schema dump of a database migrated to 000050"
up f; down f >/dev/null; [ "$(defs f)" = "$(defs m50)" ] || fail "second round"
echo "PASS up, down, up, down reproduces 000050"
# A role that existed before the up is kept by the down; only a role the up
# created (and marked) is dropped.
psql_su -d postgres -c "CREATE ROLE polis_routing_reader NOLOGIN" >/dev/null
newdb g; up g; down g >/dev/null
[ "$(scalar g "SELECT string_agg(rolname,',' ORDER BY rolname) FROM pg_roles WHERE rolname IN ('polis_math_worker','polis_routing_reader')")" = polis_routing_reader ] || fail "down dropped a role it did not create"
[ "$(defs g)" = "$(defs m50)" ] || fail "function definitions after down with a role kept"
echo "PASS the down drops only the roles the up created; a role that existed before is kept"
psql_su -d postgres -c "DROP DATABASE g" >/dev/null; psql_su -d postgres -c "DROP ROLE polis_routing_reader" >/dev/null
psql_su -d postgres -c "DROP DATABASE f" >/dev/null

# --------------------------------------------------------------------- locks
# Seed queue rows (noop jobs: the queue's own rows, no participant data) and a
# conversation with a math row and a comment.
newdb l
psql_su -d l >/dev/null <<SQL
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) SELECT min(zid),'test','{"comment-priorities":{}}',0 FROM conversations;
INSERT INTO polis_queue_runs(env,run_id,zid,product_key,requested_generation,input_uri,input_sha256,expected_output_uri,expected_output_sha256,config_sha256,code_image_digest,contract_version,state)
 SELECT 'seed',md5(i::text)::uuid,(SELECT min(zid) FROM conversations),'seed',i,'frame://x',repeat('a',64),'frame://x',repeat('a',64),repeat('a',64),'img','polis-queue/1','succeeded' FROM generate_series(1,$QUEUE_ROWS) i;
INSERT INTO polis_queue_jobs(env,job_id,run_id,stage,state,priority,max_attempts) SELECT 'seed',md5('j'||i)::uuid,md5(i::text)::uuid,'noop','succeeded',1,1 FROM generate_series(1,$QUEUE_ROWS) i;
ANALYZE;
SQL
psql_su -d postgres -c "CREATE DATABASE l2 TEMPLATE l" >/dev/null
echo "seeded $QUEUE_ROWS queue jobs"

# (1) The migration's transaction held open after its last statement (COMMIT
# replaced by a 6 s sleep, then COMMIT), while another session takes the
# locks a vote, a comment and a participant write take (NOWAIT: any conflict
# is an error, nothing is written) and runs the math engine's UPDATE of
# math_main and the next-comment reads, each with a 1 s lock_timeout.
sed 's/^COMMIT;$/SELECT pg_sleep(6); COMMIT;/' "$HERE/000051_add_computed_jobs.sql" > "$WORK/held.sql"
docker cp "$WORK/held.sql" "$CONTAINER":/tmp/held.sql
docker exec -e PGAPPNAME=mig51 "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d l -f /tmp/held.sql >/dev/null &
MIG=$!
for _ in $(seq 1 100); do
  [ "$(scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig51' AND query LIKE '%pg_sleep(6)%'")" = 1 ] && break; sleep 0.1; done
psql_su -d l -At <<'SQL' | tee $WORK/held-locks.txt
SELECT 'migration holds: '||string_agg(c.relname||' '||l.mode,', ' ORDER BY c.relname,l.mode)
 FROM pg_locks l JOIN pg_class c ON c.oid=l.relation JOIN pg_stat_activity a ON a.pid=l.pid
 WHERE a.application_name='mig51' AND c.relname IN ('math_main','votes','comments','participants','conversations','polis_queue_jobs','delphi_jobs');
SQL
psql_su -d l -At <<'SQL' | tee $WORK/participation.txt
SET lock_timeout='1s'; SET statement_timeout='2s';
\timing on
BEGIN; LOCK TABLE votes IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE comments IN ROW EXCLUSIVE MODE NOWAIT;
LOCK TABLE participants IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE conversations IN ROW EXCLUSIVE MODE NOWAIT; ROLLBACK;
UPDATE math_main SET data=data,modified=modified WHERE zid=(SELECT min(zid) FROM conversations) AND math_env='test';
SELECT count(*) FROM (SELECT data->'comment-priorities' FROM math_main WHERE zid=(SELECT min(zid) FROM conversations) AND math_env='test') x;
SELECT count(*) FROM comments WHERE zid=(SELECT min(zid) FROM conversations) AND active;
SELECT count(*) FROM votes WHERE zid=(SELECT min(zid) FROM conversations);
SELECT 'participation path answered while the migration was open';
SQL
grep -q "participation path answered" $WORK/participation.txt || fail "a participation statement waited"
if psql_su -d l -c "SET lock_timeout='200ms'; SELECT count(*) FROM polis_queue_jobs" >/dev/null 2>&1; then echo "note: queue read did not wait"; else echo "as stated: a queue read waits while the migration is open"; fi
wait $MIG
echo "PASS grants_take_no_lock_that_holds_up_math_or_votes"

# (2) How long the file holds its locks on the queue tables. A copy of the
# file with three timestamps added and nothing else changed: before the first
# statement that locks delphi_jobs (the first new table's foreign key), before
# the first that locks polis_queue_jobs (its CHECK swap), and after COMMIT.
# Ten runs, each on a fresh copy of the seeded database.
awk '/^CREATE TABLE public.math_job_chains\(/{print "SELECT \x27T_DELPHI \x27||extract(epoch FROM clock_timestamp());"}
     /^ALTER TABLE public.polis_queue_jobs DROP CONSTRAINT polis_queue_jobs_stage_check;/{print "SELECT \x27T_QUEUE \x27||extract(epoch FROM clock_timestamp());"}
     /^COMMIT;$/{print; print "SELECT \x27T_END \x27||extract(epoch FROM clock_timestamp());"; next} {print}' \
  "$HERE/000051_add_computed_jobs.sql" > "$WORK/timed.sql"
[ "$(grep -c "^SELECT 'T_" "$WORK/timed.sql")" = 3 ] || fail "timing markers"
docker cp "$WORK/timed.sql" "$CONTAINER":/tmp/timed.sql
for n in $(seq 1 10); do
  psql_su -d postgres -c "CREATE DATABASE lt$n TEMPLATE l2" >/dev/null
  docker exec "$CONTAINER" psql -X -q -At -v ON_ERROR_STOP=1 -U postgres -d "lt$n" -f /tmp/timed.sql | grep '^T_' | tr '\n' ' '
  echo
  psql_su -d postgres -c "DROP DATABASE lt$n" >/dev/null
done | awk '{ for(i=1;i<=NF;i+=2) t[$i]=$(i+1); q=(t["T_END"]-t["T_QUEUE"])*1000; d=(t["T_END"]-t["T_DELPHI"])*1000;
  printf "run %d: polis_queue_jobs ACCESS EXCLUSIVE held %.1f ms; delphi_jobs locked %.1f ms\n", NR, q, d }' | tee "$WORK/timing.txt"
echo "with $QUEUE_ROWS queue jobs seeded"
echo "ALL CHECKS DONE"
