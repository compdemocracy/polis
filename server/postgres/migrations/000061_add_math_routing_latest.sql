-- 000061_add_math_routing_latest.sql
-- Smallest direct lookup for routing scores: one row per (env, zid, chain_key)
-- naming the newest finished routing job, written by the Rust worker in the
-- same finishing transaction as math_job_results and read by primary key
-- through public.math_routing_weights_latest by role polis_routing_latest_reader.
-- Applied under the migration runner advisory lock. Manual down only.
-- Zero SQL functions, zero triggers, zero policy in SQL, zero changes to
-- pq_claim or existing public.math_routing_weights (additive with 2.53.6).
-- Locks: CREATE ROLE writes pg_authid (ROW EXCLUSIVE); CREATE TABLE + FK
-- registration briefly takes SHARE ROW EXCLUSIVE on math_job_results and
-- math_job_chains (empty table, no scan, bounded at lock_timeout='200ms').
-- Zero locks on participation tables (votes, comments, participants, conversations).
BEGIN;
SET LOCAL lock_timeout='200ms';
DO $$
DECLARE marker constant text := 'created by migration 000061_add_math_routing_latest';
BEGIN
 IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname='polis_routing_latest_reader') THEN
  CREATE ROLE polis_routing_latest_reader NOLOGIN;
  COMMENT ON ROLE polis_routing_latest_reader IS 'created by migration 000061_add_math_routing_latest';
 ELSIF EXISTS (SELECT FROM pg_roles WHERE rolname='polis_routing_latest_reader' AND
   (rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls
    OR shobj_description(oid,'pg_authid') IS DISTINCT FROM marker))
  OR EXISTS (SELECT FROM pg_auth_members WHERE member='polis_routing_latest_reader'::regrole) THEN
  RAISE EXCEPTION 'polis_routing_latest_reader is not the migration-owned read-only role';
 END IF;
END $$;
GRANT USAGE ON SCHEMA public TO polis_routing_latest_reader;

SET LOCAL ROLE polis_queue_owner;
CREATE TABLE public.math_routing_latest (
  env text NOT NULL CHECK (env <> ''),
  zid integer NOT NULL,
  chain_key text NOT NULL CHECK (chain_key ~ '^[0-9a-f]{64}$'),
  job_id uuid NOT NULL,
  root_job_id uuid NOT NULL,
  order_key bigint NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (env, zid, chain_key),
  FOREIGN KEY (env, job_id) REFERENCES public.math_job_results(env, job_id) ON DELETE RESTRICT,
  FOREIGN KEY (env, root_job_id, zid, chain_key) REFERENCES public.math_job_chains(env, root_job_id, zid, chain_key) ON DELETE RESTRICT
);

CREATE VIEW public.math_routing_weights_latest WITH (security_barrier = true) AS
SELECT l.env, l.zid, l.chain_key, l.root_job_id, l.job_id, l.order_key,
       r.code_digest, r.output, r.output_sha256, r.facts, r.created_at,
       c.state AS chain_state, c.state_reason AS chain_state_reason
FROM public.math_routing_latest l
JOIN public.math_job_results r
  ON r.env = l.env
 AND r.job_id = l.job_id
 AND r.root_job_id = l.root_job_id
 AND r.zid = l.zid
 AND r.chain_key = l.chain_key
 AND r.order_key = l.order_key
JOIN public.math_job_chains c
  ON c.env = r.env
 AND c.root_job_id = r.root_job_id
 AND c.zid = r.zid
 AND c.chain_key = r.chain_key
WHERE c.kind = 'routing_weights';

REVOKE ALL ON public.math_routing_latest, public.math_routing_weights_latest FROM PUBLIC;
GRANT SELECT, INSERT, UPDATE ON public.math_routing_latest TO polis_math_worker;
GRANT SELECT ON public.math_routing_weights_latest TO polis_routing_latest_reader;
RESET ROLE;
COMMIT;
