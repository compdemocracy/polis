-- 000061_add_math_routing_heads.sql
-- Adds one 7-column publication pointer and build-fence table
-- (`public.math_routing_heads`), one plain read-only source metadata view
-- (`public.math_routing_source`), a replacement `public.math_routing_weights`
-- security-barrier view backed by the pointer, a SECURITY INVOKER write-fence
-- trigger on `math_job_chains`/`math_job_admissions`/`math_job_results`, a
-- routing refusal in 7-argument `public.pq_claim`, and four queue-owner
-- SECURITY DEFINER routines (`routing_admit`, `routing_claim`,
-- `routing_settle`, `routing_publish`).
--
-- Zero business policy in SQL: Rust decides cadence, error classification,
-- retry delay, stop/supersede transitions, build handover, and queue settings.
-- SQL owns locking, compare-and-swap observation checks, build/lease fencing,
-- and atomic pointer publication.
--
-- Breaking migration (`compat.txt: breaking`): stop and prevent restart of
-- every legacy routing producer, drain all non-terminal routing_weights jobs
-- and unsettled active tails, and apply under polis-migrate. Manual reversal
-- lives in `down/000061_remove_math_routing_heads.sql`.

BEGIN;

SET LOCAL standard_conforming_strings = on;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '5min';
SET LOCAL transaction_timeout = '5min';
SET LOCAL idle_in_transaction_session_timeout = '30s';

-- 1. Preflight authority and create plain read-only source metadata view as
--    the base/migration principal BEFORE switching to polis_queue_owner.
--    Zero GRANT or REVOKE on public.math_main.
DO $$
BEGIN
  IF pg_catalog.to_regclass('public.math_main') IS NULL THEN
    RAISE EXCEPTION 'preflight failed: public.math_main does not exist';
  END IF;
  IF pg_catalog.to_regclass('public.math_routing_weights') IS NULL THEN
    RAISE EXCEPTION 'preflight failed: public.math_routing_weights does not exist';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'polis_queue_owner')
     OR NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'polis_math_worker')
     OR NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'polis_queue_executor')
     OR NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'polis_routing_reader')
  THEN
    RAISE EXCEPTION 'preflight failed: required routing/queue roles missing';
  END IF;
  IF NOT EXISTS (
    SELECT FROM pg_catalog.pg_class
    WHERE oid = 'public.math_routing_weights'::regclass AND relkind = 'v'
      AND relowner = 'polis_queue_owner'::regrole
      AND reloptions = ARRAY['security_barrier=true']
  ) THEN
    RAISE EXCEPTION 'incompatible routing reader owner or view options';
  END IF;
END $$;

CREATE VIEW public.math_routing_source AS
SELECT zid, math_env, math_tick, modified, last_vote_timestamp
FROM public.math_main;

-- Verify migration principal actually has source authority on math_main, then
-- strip ALL direct grants (including any from ALTER DEFAULT PRIVILEGES) and
-- grant SELECT solely to polis_queue_owner.
DO $$
DECLARE
  v_grantee regrole;
BEGIN
  PERFORM 1 FROM public.math_routing_source LIMIT 1;
  REVOKE ALL ON public.math_routing_source FROM PUBLIC;
  FOR v_grantee IN
    SELECT DISTINCT a.grantee::regrole
    FROM pg_catalog.pg_class c
    CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(c.relacl, ARRAY[]::aclitem[])) a
    WHERE c.oid = 'public.math_routing_source'::regclass
      AND a.grantee <> 0
      AND a.grantee <> c.relowner
  LOOP
    EXECUTE format('REVOKE ALL ON public.math_routing_source FROM %s', v_grantee);
  END LOOP;
END $$;
GRANT SELECT ON public.math_routing_source TO polis_queue_owner;

-- 2. Switch to queue owner and acquire writer exclusion on all three math
--    tables in fixed order NOWAIT BEFORE the first drain or winner check.
--    Zero DDL locks on votes, votes_latest_unique, participants, comments,
--    conversations, zinvites, or math_main data.
SET LOCAL ROLE polis_queue_owner;

-- Confirm queue owner can actually read public.math_routing_source.
DO $$
BEGIN
  PERFORM 1 FROM public.math_routing_source LIMIT 1;
END $$;

LOCK TABLE public.math_job_chains, public.math_job_admissions, public.math_job_results
  IN SHARE ROW EXCLUSIVE MODE NOWAIT;

-- 3. Authoritative drain and structural integrity check (left joins across
--    every routing_weights chain including ended chains and 0-result roots).
DO $$
DECLARE
  v_in_flight integer;
  v_broken_links integer;
  v_bad_active_tails integer;
  v_scope_count integer;
BEGIN
  SELECT count(*) INTO v_in_flight
  FROM public.math_job_chains c
  LEFT JOIN public.math_job_admissions a
    ON a.env = c.env AND a.root_job_id = c.root_job_id
  LEFT JOIN public.polis_queue_jobs q
    ON q.env = a.env AND q.job_id = a.job_id
  WHERE c.kind = 'routing_weights'
    AND q.state IN ('queued', 'retry_wait', 'running', 'parked');

  IF v_in_flight > 0 THEN
    RAISE EXCEPTION 'cannot apply 000061: % non-terminal routing_weights job(s) remain (drain queued/retry_wait/running/parked jobs before migrating)', v_in_flight;
  END IF;

  SELECT count(*) INTO v_broken_links
  FROM public.math_job_chains c
  JOIN public.math_job_admissions a
    ON a.env = c.env AND a.root_job_id = c.root_job_id
  LEFT JOIN public.polis_queue_jobs q
    ON q.env = a.env AND q.job_id = a.job_id
  LEFT JOIN public.delphi_jobs d
    ON d.env = a.env AND d.job_id = a.job_id
  WHERE c.kind = 'routing_weights'
    AND (q.job_id IS NULL OR d.job_id IS NULL);

  IF v_broken_links > 0 THEN
    RAISE EXCEPTION 'cannot apply 000061: % routing_weights admission(s) have missing queue or job bindings', v_broken_links;
  END IF;

  -- Every active routing chain must have exactly one tail, and that tail must
  -- not be an unsettled dead or cancelled job.
  WITH active_chains AS (
    SELECT c.env, c.root_job_id
    FROM public.math_job_chains c
    WHERE c.kind = 'routing_weights' AND c.state = 'active'
  ),
  tails AS (
    SELECT
      ac.env,
      ac.root_job_id,
      a.job_id,
      q.state AS job_state
    FROM active_chains ac
    LEFT JOIN public.math_job_admissions a
      ON a.env = ac.env AND a.root_job_id = ac.root_job_id
     AND NOT EXISTS (
       SELECT 1 FROM public.math_job_admissions b
       WHERE b.env = a.env AND b.root_job_id = a.root_job_id
         AND b.previous_job_id = a.job_id
     )
    LEFT JOIN public.polis_queue_jobs q
      ON q.env = a.env AND q.job_id = a.job_id
  ),
  per_chain AS (
    SELECT
      env,
      root_job_id,
      count(job_id) AS tail_count,
      bool_or(job_state IN ('dead', 'cancelled')) AS has_unsettled_tail
    FROM tails
    GROUP BY env, root_job_id
  )
  SELECT count(*) INTO v_bad_active_tails
  FROM per_chain
  WHERE tail_count <> 1 OR COALESCE(has_unsettled_tail, false);

  IF v_bad_active_tails > 0 THEN
    RAISE EXCEPTION 'cannot apply 000061: % active routing_weights chain(s) have missing, ambiguous, or unsettled dead/cancelled tails (run worker repair first)', v_bad_active_tails;
  END IF;

  SELECT count(*) INTO v_scope_count
  FROM (
    SELECT DISTINCT c.env, c.zid, c.chain_key
    FROM public.math_job_chains c
    WHERE c.kind = 'routing_weights'
  ) s;

  IF v_scope_count > 10000 THEN
    RAISE EXCEPTION 'cannot apply 000061: routing_weights scope count (%) exceeds rehearsed envelope (10000)', v_scope_count;
  END IF;
END $$;

-- 4. Freeze pre-replacement winner map using the exact reader selection rule
--    (active chain first, descending order_key, ASCENDING job_id tiebreak).
CREATE TEMP TABLE _legacy_routing_winners ON COMMIT DROP AS
WITH scopes AS (
  SELECT DISTINCT c.env, c.zid, c.chain_key
  FROM public.math_job_chains c
  WHERE c.kind = 'routing_weights'
),
picked AS (
  SELECT DISTINCT ON (v.env, v.zid, v.chain_key)
    v.env,
    v.zid,
    v.chain_key,
    v.root_job_id,
    v.job_id,
    v.order_key,
    v.output_sha256
  FROM public.math_routing_weights v
  ORDER BY
    v.env,
    v.zid,
    v.chain_key,
    (v.chain_state = 'active') DESC,
    v.order_key DESC,
    v.job_id ASC
)
SELECT
  s.env,
  s.zid,
  s.chain_key,
  p.root_job_id,
  p.job_id,
  p.order_key,
  p.output_sha256
FROM scopes s
LEFT JOIN picked p
  ON p.env = s.env AND p.zid = s.zid AND p.chain_key = s.chain_key;

-- 5. Create the single 7-column publication pointer and build-fence table.
--    Sole index: primary key (env, zid, chain_key). No FK onto conversations.
CREATE TABLE public.math_routing_heads (
  env text NOT NULL CHECK (env <> '' AND length(env) <= 999),
  zid integer NOT NULL CHECK (zid > 0),
  chain_key text NOT NULL CHECK (chain_key ~ '^[0-9a-f]{64}$'),
  published_job_id uuid NULL,
  revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
  build_rank bigint NOT NULL DEFAULT 0 CHECK (build_rank >= 0),
  build_digest text NULL CHECK (
    (build_rank = 0 AND build_digest IS NULL)
    OR (build_rank > 0 AND build_digest IS NOT NULL AND build_digest ~ '^[0-9a-f]{40,64}$')
  ),
  PRIMARY KEY (env, zid, chain_key),
  FOREIGN KEY (env, published_job_id)
    REFERENCES public.math_job_results(env, job_id)
    ON DELETE RESTRICT
);

REVOKE ALL ON public.math_routing_heads FROM PUBLIC;
GRANT SELECT ON public.math_routing_heads TO polis_math_worker;

-- Seed every known routing scope (including 0-result scopes with NULL pointer)
-- at revision 0, build_rank 0, build_digest NULL. Existing math_job_chains rows
-- remain untouched.
INSERT INTO public.math_routing_heads (
  env, zid, chain_key, published_job_id, revision, build_rank, build_digest
)
SELECT env, zid, chain_key, job_id, 0, 0, NULL
FROM _legacy_routing_winners;

-- 6. Replace public.math_routing_weights in place (same owner, security_barrier,
--    exact 13 columns/types/order). Keep polis_routing_reader strictly scoped
--    to this view only.
CREATE OR REPLACE VIEW public.math_routing_weights WITH (security_barrier = true) AS
SELECT
  r.env,
  r.zid,
  r.chain_key,
  r.root_job_id,
  r.job_id,
  r.order_key,
  r.code_digest,
  r.output,
  r.output_sha256,
  r.facts,
  r.created_at,
  c.state AS chain_state,
  c.state_reason AS chain_state_reason
FROM public.math_routing_heads h
JOIN public.math_job_results r
  ON r.env = h.env
 AND r.job_id = h.published_job_id
 AND r.zid = h.zid
 AND r.chain_key = h.chain_key
JOIN public.math_job_chains c
  ON c.env = r.env
 AND c.root_job_id = r.root_job_id
 AND c.zid = r.zid
 AND c.chain_key = r.chain_key
 AND c.kind = 'routing_weights';

-- Verify the replaced view selects the exact frozen legacy map in both
-- directions (including absence / NULL pointers, root, job, tick, and digest).
DO $$
DECLARE
  v_mismatches integer;
  v_expected_rows integer;
  v_actual_rows integer;
BEGIN
  SELECT count(*) INTO v_expected_rows
  FROM _legacy_routing_winners
  WHERE job_id IS NOT NULL;

  SELECT count(*) INTO v_actual_rows
  FROM public.math_routing_weights;

  IF v_expected_rows <> v_actual_rows THEN
    RAISE EXCEPTION 'post-adoption view row count mismatch: expected %, actual %', v_expected_rows, v_actual_rows;
  END IF;

  SELECT count(*) INTO v_mismatches
  FROM _legacy_routing_winners w
  FULL OUTER JOIN public.math_routing_weights v
    ON v.env = w.env AND v.zid = w.zid AND v.chain_key = w.chain_key
  WHERE w.env IS NULL
     OR (w.job_id IS NULL AND v.job_id IS NOT NULL)
     OR (w.job_id IS NOT NULL AND (
          v.job_id IS NULL
          OR v.job_id IS DISTINCT FROM w.job_id
          OR v.root_job_id IS DISTINCT FROM w.root_job_id
          OR v.order_key IS DISTINCT FROM w.order_key
          OR v.output_sha256 IS DISTINCT FROM w.output_sha256
        ));

  IF v_mismatches > 0 THEN
    RAISE EXCEPTION 'post-adoption view mismatch on % routing scope(s)', v_mismatches;
  END IF;
END $$;

-- 7. SECURITY INVOKER write-fence trigger on chains, admissions, and results.
--    Checks the actual effective writer (current_user): only polis_queue_owner
--    (via the 4 SECURITY DEFINER routines) or superuser may create or modify
--    routing_weights records. Direct worker writes from legacy code fail with
--    42501 and roll back their entire enclosing transaction.
CREATE FUNCTION public.routing_write_fence()
RETURNS trigger
LANGUAGE plpgsql
SECURITY INVOKER
SET search_path = pg_catalog, pg_temp
AS $$
DECLARE
  v_is_super boolean;
  v_kind text;
BEGIN
  IF current_user = 'polis_queue_owner' THEN
    RETURN NEW;
  END IF;

  SELECT r.rolsuper INTO v_is_super
  FROM pg_catalog.pg_roles r
  WHERE r.rolname = current_user;

  IF COALESCE(v_is_super, false) THEN
    RETURN NEW;
  END IF;

  IF TG_TABLE_NAME = 'math_job_chains' THEN
    IF NEW.kind = 'routing_weights'
       OR (TG_OP = 'UPDATE' AND OLD.kind = 'routing_weights')
    THEN
      RAISE EXCEPTION 'direct routing_weights chain writes are refused after migration 000061'
        USING ERRCODE = '42501';
    END IF;
    RETURN NEW;
  END IF;

  -- Child table (math_job_admissions or math_job_results): resolve parent chain
  -- kind by (env, root_job_id); reject missing parent or routing_weights.
  SELECT c.kind INTO v_kind
  FROM public.math_job_chains c
  WHERE c.env = NEW.env AND c.root_job_id = NEW.root_job_id;

  IF NOT FOUND THEN
    RAISE EXCEPTION 'cannot resolve parent math_job_chains row for % write', TG_TABLE_NAME
      USING ERRCODE = '42501';
  END IF;
  IF v_kind = 'routing_weights' THEN
    RAISE EXCEPTION 'direct routing_weights % writes are refused after migration 000061', TG_TABLE_NAME
      USING ERRCODE = '42501';
  END IF;

  IF TG_OP = 'UPDATE' AND (OLD.env IS DISTINCT FROM NEW.env OR OLD.root_job_id IS DISTINCT FROM NEW.root_job_id) THEN
    SELECT c.kind INTO v_kind
    FROM public.math_job_chains c
    WHERE c.env = OLD.env AND c.root_job_id = OLD.root_job_id;

    IF NOT FOUND OR v_kind = 'routing_weights' THEN
      RAISE EXCEPTION 'direct routing_weights % reassignment is refused after migration 000061', TG_TABLE_NAME
        USING ERRCODE = '42501';
    END IF;
  END IF;

  RETURN NEW;
END $$;

REVOKE ALL ON FUNCTION public.routing_write_fence() FROM PUBLIC;

CREATE TRIGGER math_job_chains_routing_write_fence
  BEFORE INSERT OR UPDATE ON public.math_job_chains
  FOR EACH ROW EXECUTE FUNCTION public.routing_write_fence();

CREATE TRIGGER math_job_admissions_routing_write_fence
  BEFORE INSERT OR UPDATE ON public.math_job_admissions
  FOR EACH ROW EXECUTE FUNCTION public.routing_write_fence();

CREATE TRIGGER math_job_results_routing_write_fence
  BEFORE INSERT OR UPDATE ON public.math_job_results
  FOR EACH ROW EXECUTE FUNCTION public.routing_write_fence();

-- 8. Replace 7-argument pq_claim in place to refuse routing_weights (including
--    mixed kind lists), keeping every other math_compute kind unchanged.
CREATE OR REPLACE FUNCTION public.pq_claim(
  p_env text,
  p_priority smallint,
  p_owner uuid,
  p_attempt uuid,
  p_lease_seconds integer,
  p_worker_class text,
  p_kinds text[]
) RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
AS $$
#variable_conflict use_column
DECLARE j public.polis_queue_jobs;
BEGIN
  IF p_worker_class IS DISTINCT FROM 'math_compute' THEN
    IF p_kinds IS NOT NULL THEN RAISE EXCEPTION 'invalid claim'; END IF;
    RETURN public.pq_claim(p_env, p_priority, p_owner, p_attempt, p_lease_seconds, p_worker_class);
  END IF;
  IF p_owner IS NULL OR p_attempt IS NULL OR p_lease_seconds IS NULL OR p_lease_seconds NOT BETWEEN 10 AND 900
     OR p_kinds IS NULL OR cardinality(p_kinds) NOT BETWEEN 1 AND 64 OR array_position(p_kinds, NULL) IS NOT NULL
     OR EXISTS(SELECT 1 FROM unnest(p_kinds) k WHERE k = '')
  THEN
    RAISE EXCEPTION 'invalid claim';
  END IF;
  IF 'routing_weights' = ANY(p_kinds) THEN
    RAISE EXCEPTION 'routing_weights requires public.routing_claim after migration 000061'
      USING ERRCODE = '42501';
  END IF;
  WITH candidate AS (
    SELECT q.env, q.job_id
    FROM public.polis_queue_jobs q
    JOIN public.delphi_jobs d ON d.env = q.env AND d.job_id = q.job_id
    JOIN public.math_job_admissions m ON m.env = q.env AND m.job_id = q.job_id
    JOIN public.math_job_chains c ON c.env = m.env AND c.root_job_id = m.root_job_id
    WHERE q.env = p_env AND q.priority = p_priority AND q.worker_class = 'math_compute' AND q.stage = 'math_compute'
      AND c.kind = ANY(p_kinds)
      AND c.state = 'active'
      AND q.state IN ('queued', 'retry_wait') AND q.eligible_at <= statement_timestamp()
      AND q.attempt_count - q.parked_attempt_count < q.max_attempts
      AND (m.previous_job_id IS NULL OR EXISTS(
        SELECT 1 FROM public.polis_queue_jobs p
        WHERE p.env = m.env AND p.job_id = m.previous_job_id AND p.state = 'succeeded'
      ))
      AND NOT EXISTS(
        SELECT 1 FROM public.delphi_job_inputs i
        JOIN public.delphi_jobs p ON p.job_id = i.producer_job_id
        WHERE i.consumer_job_id = q.job_id
          AND (p.status <> 'succeeded' OR p.output_manifest_digest IS DISTINCT FROM i.producer_output_digest)
      )
      AND NOT EXISTS(
        SELECT 1 FROM public.delphi_provider_requests pr
        WHERE pr.env = q.env AND pr.job_id = q.job_id AND pr.state IN ('intent', 'submission_unknown')
      )
    ORDER BY q.eligible_at, q.created_at, q.job_id
    FOR UPDATE OF q SKIP LOCKED
    LIMIT 1
  )
  UPDATE public.polis_queue_jobs q
  SET state = 'running',
      owner_id = p_owner,
      attempt_id = p_attempt,
      locked_until = clock_timestamp() + make_interval(secs => p_lease_seconds),
      lease_epoch = q.lease_epoch + 1,
      version = q.version + 1,
      mgmt_version = q.mgmt_version + 1,
      attempt_count = q.attempt_count + 1,
      updated_at = clock_timestamp()
  FROM candidate c
  WHERE q.env = c.env AND q.job_id = c.job_id
  RETURNING q.* INTO j;
  IF NOT FOUND THEN
    RETURN jsonb_build_object('schema_version', 'polis-queue/2', 'outcome', 'none');
  END IF;
  INSERT INTO public.polis_queue_attempts (env, attempt_id, job_id, owner_id, lease_epoch, outcome)
  VALUES (j.env, j.attempt_id, j.job_id, j.owner_id, j.lease_epoch, 'running');
  RETURN public.pq_result('owned', j);
END $$;

-- ============================================================================
-- 9. Four queue-owner SECURITY DEFINER routines (locking, fencing, CAS only).
--    Every routine verifies invoking login (session_user) also holds
--    polis_queue_executor. Zero transition/retry/stop policy in SQL.
-- ============================================================================

-- 9.1 public.routing_admit:
--     Under scope advisory lock, compares Rust's observed head revision,
--     build rank/digest, chain root/state, tail job/state/output digest, and
--     live math_routing_source metadata. Applies Rust's explicit action
--     ('continue_chain', 'new_root', 'record_refusal_on_chain',
--      'record_refusal_new_root') with Rust's priority & max_attempts, or
--     returns drift with zero mutation.
CREATE FUNCTION public.routing_admit(
  p_env text,
  p_zid integer,
  p_chain_key text,
  p_math_env text,
  p_expected_revision bigint,
  p_build_rank bigint,
  p_build_digest text,
  p_expected_root_job_id uuid,
  p_expected_chain_state text,
  p_expected_tail_job_id uuid,
  p_expected_tail_state text,
  p_expected_prev_output_sha text,
  p_expected_source_tick bigint,
  p_expected_source_modified bigint,
  p_expected_source_vote_ts bigint,
  p_action text,
  p_end_state text,
  p_end_reason text,
  p_refused_order_key bigint,
  p_refused_source_id text,
  p_refused_reason text,
  p_job_id uuid,
  p_run_id uuid,
  p_source_id text,
  p_priority smallint,
  p_max_attempts integer,
  p_manifest_sha text,
  p_frame_sha text,
  p_frame_json jsonb
) RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
AS $$
DECLARE
  h public.math_routing_heads;
  v_head_found boolean;
  v_chain public.math_job_chains;
  v_active_root uuid;
  v_tail_job uuid;
  v_tail_count integer;
  v_tail_state text;
  v_tail_out_sha text;
  v_src record;
  v_enq jsonb;
  v_cancel jsonb;
  v_job public.polis_queue_jobs;
  v_root uuid;
  v_prev uuid;
  v_rev bigint;
  v_product text;
  v_req_key text;
  v_new_rank bigint;
  v_new_digest text;
BEGIN
  IF NOT pg_catalog.pg_has_role(session_user, 'polis_queue_executor', 'MEMBER') THEN
    RAISE EXCEPTION 'routing_admit requires polis_queue_executor login' USING ERRCODE = '42501';
  END IF;

  IF p_env IS NULL OR p_env = '' OR length(p_env) > 999
     OR p_zid IS NULL OR p_zid <= 0
     OR p_chain_key IS NULL OR p_chain_key !~ '^[0-9a-f]{64}$'
     OR p_math_env IS NULL OR p_math_env = '' OR length(p_math_env) > 999
     OR p_build_rank IS NULL OR p_build_rank <= 0
     OR p_build_digest IS NULL OR p_build_digest !~ '^[0-9a-f]{40,64}$'
     OR p_action IS NULL OR p_action NOT IN (
          'continue_chain', 'new_root', 'record_refusal_on_chain', 'record_refusal_new_root'
        )
     OR (p_expected_revision IS NOT NULL AND p_expected_revision < 0)
     OR (p_end_state IS NOT NULL AND p_end_state NOT IN ('stopped', 'superseded'))
  THEN
    RAISE EXCEPTION 'invalid routing_admit arguments' USING ERRCODE = '22023';
  END IF;

  IF p_action IN ('continue_chain', 'new_root', 'record_refusal_new_root') THEN
    IF p_job_id IS NULL OR p_run_id IS NULL
       OR p_source_id IS NULL OR length(p_source_id) NOT BETWEEN 1 AND 256
       OR p_priority IS NULL OR p_priority NOT BETWEEN 0 AND 9
       OR p_max_attempts IS NULL OR p_max_attempts NOT BETWEEN 1 AND 100
       OR p_manifest_sha IS NULL OR p_manifest_sha !~ '^[0-9a-f]{64}$'
       OR p_frame_sha IS NULL OR p_frame_sha !~ '^[0-9a-f]{64}$'
       OR p_frame_json IS NULL OR jsonb_typeof(p_frame_json) <> 'object'
    THEN
      RAISE EXCEPTION 'invalid routing_admit job arguments' USING ERRCODE = '22023';
    END IF;
  END IF;

  IF p_action IN ('record_refusal_on_chain', 'record_refusal_new_root') THEN
    IF p_refused_order_key IS NULL
       OR p_refused_source_id IS NULL OR length(p_refused_source_id) NOT BETWEEN 1 AND 256
       OR p_refused_reason IS NULL OR length(p_refused_reason) NOT BETWEEN 1 AND 256
    THEN
      RAISE EXCEPTION 'invalid routing_admit refusal arguments' USING ERRCODE = '22023';
    END IF;
  END IF;

  -- Lock order: scope advisory -> head -> queue job -> chain.
  PERFORM pg_catalog.pg_advisory_xact_lock(
    pg_catalog.hashtextextended(
      jsonb_build_array('routing_weights', p_env, p_zid, p_chain_key)::text, 0
    )
  );

  SELECT * INTO h
  FROM public.math_routing_heads
  WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
  FOR UPDATE;
  v_head_found := FOUND;

  IF (p_expected_revision IS NULL AND v_head_found)
     OR (p_expected_revision IS NOT NULL AND (NOT v_head_found OR h.revision <> p_expected_revision))
  THEN
    RETURN jsonb_build_object(
      'outcome', 'revision_mismatch',
      'revision', CASE WHEN v_head_found THEN h.revision ELSE NULL END
    );
  END IF;

  -- Build fence: reject lower rank OR different code digest at equal rank.
  IF v_head_found AND h.build_rank > 0 THEN
    IF p_build_rank < h.build_rank THEN
      RETURN jsonb_build_object(
        'outcome', 'build_fenced',
        'build_rank', h.build_rank,
        'build_digest', h.build_digest,
        'revision', h.revision
      );
    END IF;
    IF p_build_rank = h.build_rank AND p_build_digest IS DISTINCT FROM h.build_digest THEN
      RETURN jsonb_build_object(
        'outcome', 'same_rank_digest_conflict',
        'build_rank', h.build_rank,
        'build_digest', h.build_digest,
        'revision', h.revision
      );
    END IF;
  END IF;

  -- Lock expected tail queue job BEFORE locking chain row.
  IF p_expected_tail_job_id IS NOT NULL THEN
    PERFORM 1
    FROM public.polis_queue_jobs q
    WHERE q.env = p_env AND q.job_id = p_expected_tail_job_id
    FOR UPDATE;
  END IF;

  IF p_expected_root_job_id IS NOT NULL THEN
    SELECT * INTO v_chain
    FROM public.math_job_chains c
    WHERE c.env = p_env AND c.root_job_id = p_expected_root_job_id
      AND c.zid = p_zid AND c.kind = 'routing_weights' AND c.chain_key = p_chain_key
    FOR NO KEY UPDATE;
    IF NOT FOUND THEN
      RETURN jsonb_build_object('outcome', 'chain_mismatch', 'reason', 'expected_root_missing');
    END IF;
    IF v_chain.state IS DISTINCT FROM p_expected_chain_state THEN
      RETURN jsonb_build_object(
        'outcome', 'chain_mismatch',
        'reason', 'chain_state_changed',
        'actual_state', v_chain.state
      );
    END IF;
  END IF;

  -- Check effective active chain identity (must match caller's expectation).
  SELECT c.root_job_id INTO v_active_root
  FROM public.math_job_chains c
  WHERE c.env = p_env AND c.zid = p_zid AND c.kind = 'routing_weights'
    AND c.chain_key = p_chain_key AND c.state = 'active';

  IF p_expected_chain_state = 'active' THEN
    IF v_active_root IS DISTINCT FROM p_expected_root_job_id THEN
      RETURN jsonb_build_object('outcome', 'chain_mismatch', 'reason', 'active_root_changed');
    END IF;
  ELSE
    IF v_active_root IS NOT NULL THEN
      RETURN jsonb_build_object('outcome', 'chain_mismatch', 'reason', 'unexpected_active_chain');
    END IF;
    -- When caller expects no chain or a specific ended chain, ensure newest
    -- ended root did not change underneath the observation.
    SELECT c.root_job_id INTO v_active_root
    FROM public.math_job_chains c
    WHERE c.env = p_env AND c.zid = p_zid AND c.kind = 'routing_weights'
      AND c.chain_key = p_chain_key
    ORDER BY c.created_at DESC, c.root_job_id DESC
    LIMIT 1;
    IF v_active_root IS DISTINCT FROM p_expected_root_job_id THEN
      RETURN jsonb_build_object('outcome', 'chain_mismatch', 'reason', 'newest_chain_changed');
    END IF;
  END IF;

  -- Verify tail identity, state, and predecessor output digest when a root is expected.
  IF p_expected_root_job_id IS NOT NULL THEN
    SELECT count(*), min(a.job_id::text)::uuid
      INTO v_tail_count, v_tail_job
    FROM public.math_job_admissions a
    WHERE a.env = p_env AND a.root_job_id = p_expected_root_job_id
      AND NOT EXISTS (
        SELECT 1 FROM public.math_job_admissions b
        WHERE b.env = a.env AND b.root_job_id = a.root_job_id
          AND b.previous_job_id = a.job_id
      );

    IF v_tail_count > 1 OR v_tail_job IS DISTINCT FROM p_expected_tail_job_id THEN
      RETURN jsonb_build_object(
        'outcome', 'tail_mismatch',
        'actual_tail_job_id', v_tail_job,
        'tail_count', v_tail_count
      );
    END IF;

    IF v_tail_job IS NOT NULL THEN
      SELECT q.state INTO v_tail_state
      FROM public.polis_queue_jobs q
      WHERE q.env = p_env AND q.job_id = v_tail_job;

      IF v_tail_state IS DISTINCT FROM p_expected_tail_state THEN
        RETURN jsonb_build_object(
          'outcome', 'tail_mismatch',
          'actual_tail_state', v_tail_state
        );
      END IF;

      SELECT r.output_sha256 INTO v_tail_out_sha
      FROM public.math_job_results r
      WHERE r.env = p_env AND r.job_id = v_tail_job;

      IF v_tail_out_sha IS DISTINCT FROM p_expected_prev_output_sha THEN
        RETURN jsonb_build_object(
          'outcome', 'tail_mismatch',
          'actual_output_sha256', v_tail_out_sha
        );
      END IF;
    END IF;
  END IF;

  -- Never allow worker admission to clear or rearm a stopped chain with a
  -- terminal failure via end_state = 'superseded'.
  IF p_end_state IS NOT NULL THEN
    IF p_expected_root_job_id IS NULL OR p_expected_chain_state <> 'active' THEN
      RETURN jsonb_build_object('outcome', 'chain_mismatch', 'reason', 'end_requires_active_chain');
    END IF;
    IF p_end_state = 'stopped' AND v_tail_state NOT IN ('dead', 'cancelled') THEN
      RETURN jsonb_build_object('outcome', 'tail_mismatch', 'reason', 'stop_requires_terminal_tail');
    END IF;
    IF p_end_state = 'superseded' AND v_tail_state IN ('dead', 'cancelled') THEN
      RETURN jsonb_build_object('outcome', 'tail_mismatch', 'reason', 'supersede_forbids_dead_tail');
    END IF;
  END IF;

  -- Verify live source metadata against caller's exact expected tuple (NULL-safe).
  SELECT s.math_tick::bigint AS math_tick,
         s.modified::bigint AS modified,
         s.last_vote_timestamp::bigint AS last_vote_timestamp
    INTO v_src
  FROM public.math_routing_source s
  WHERE s.zid = p_zid AND s.math_env = p_math_env;

  IF NOT FOUND OR v_src.math_tick IS NULL OR v_src.math_tick < 0 THEN
    RETURN jsonb_build_object('outcome', 'source_missing');
  END IF;

  IF v_src.math_tick IS DISTINCT FROM p_expected_source_tick
     OR v_src.modified IS DISTINCT FROM p_expected_source_modified
     OR v_src.last_vote_timestamp IS DISTINCT FROM p_expected_source_vote_ts
  THEN
    RETURN jsonb_build_object(
      'outcome', 'source_changed',
      'live_tick', v_src.math_tick,
      'live_modified', v_src.modified,
      'live_vote_ts', v_src.last_vote_timestamp
    );
  END IF;

  -- Verify required content-addressed inputs were written in this transaction.
  IF p_action IN ('continue_chain', 'new_root', 'record_refusal_new_root') THEN
    IF NOT EXISTS (
      SELECT 1 FROM public.math_job_inputs i
      WHERE i.env = p_env AND i.zid = p_zid AND i.digest = p_manifest_sha
    ) OR NOT EXISTS (
      SELECT 1 FROM public.math_job_inputs i
      WHERE i.env = p_env AND i.zid = p_zid AND i.digest = p_frame_sha
    ) THEN
      RETURN jsonb_build_object('outcome', 'missing_inputs');
    END IF;
  END IF;

  -- Apply optional active-chain end transition first.
  IF p_end_state IS NOT NULL THEN
    UPDATE public.math_job_chains
    SET state = p_end_state,
        state_reason = left(COALESCE(NULLIF(p_end_reason, ''), p_end_state), 256),
        updated_at = clock_timestamp()
    WHERE env = p_env AND root_job_id = p_expected_root_job_id AND state = 'active';
  END IF;

  -- Execute Rust's exact requested action.
  IF p_action = 'continue_chain' THEN
    IF p_expected_root_job_id IS NULL OR p_expected_chain_state <> 'active'
       OR p_end_state IS NOT NULL OR p_expected_tail_job_id IS NULL
       OR v_tail_state IS DISTINCT FROM 'succeeded'
    THEN
      RETURN jsonb_build_object('outcome', 'invalid_transition', 'reason', 'continue_requires_succeeded_active_tail');
    END IF;
    IF EXISTS (
      SELECT 1 FROM public.math_job_results r_tail
      WHERE r_tail.env = p_env AND r_tail.job_id = p_expected_tail_job_id
        AND p_expected_source_tick <= r_tail.order_key
    ) THEN
      RETURN jsonb_build_object('outcome', 'invalid_transition', 'reason', 'continue_requires_higher_tick');
    END IF;
    IF EXISTS (
      SELECT 1 FROM public.math_job_admissions a
      WHERE a.env = p_env AND a.root_job_id = p_expected_root_job_id AND a.source_id = p_source_id
    ) THEN
      RETURN jsonb_build_object('outcome', 'duplicate_source_in_chain');
    END IF;

    v_root := p_expected_root_job_id;
    v_prev := p_expected_tail_job_id;
    v_product := 'math:' || p_job_id::text;
    v_req_key := 'math:' || p_chain_key || ':' || p_source_id;

    v_enq := public.pd_enqueue(
      p_env, p_zid, v_product, 'math', v_req_key, p_frame_sha,
      p_run_id, p_job_id,
      'math-input:' || p_manifest_sha, p_manifest_sha, p_frame_sha, p_build_digest,
      p_priority, p_max_attempts,
      'math_compute', NULL, v_product, p_frame_json
    );
    IF v_enq->>'outcome' <> 'enqueued' THEN
      RAISE EXCEPTION 'unexpected pd_enqueue outcome: %', v_enq->>'outcome';
    END IF;

    INSERT INTO public.math_job_admissions (
      env, job_id, zid, root_job_id, source_id, previous_job_id, created_at
    ) VALUES (
      p_env, p_job_id, p_zid, v_root, p_source_id, v_prev, clock_timestamp()
    );

    -- This admission consumes the pending refusal on its own chain, even
    -- before publication. A rollback restores the refusal with the old tail.
    UPDATE public.math_job_chains
    SET refused_order_key = NULL, refused_source_id = NULL, refused_reason = NULL,
        updated_at = clock_timestamp()
    WHERE env = p_env AND root_job_id = v_root AND refused_source_id IS NOT NULL;

  ELSIF p_action = 'new_root' THEN
    IF p_expected_chain_state = 'active' AND p_end_state IS NULL THEN
      RETURN jsonb_build_object('outcome', 'invalid_transition', 'reason', 'active_chain_must_end_before_new_root');
    END IF;
    v_root := p_job_id;
    v_prev := NULL;
    v_product := 'math:' || p_job_id::text;
    v_req_key := 'math:' || p_chain_key || ':' || p_source_id;

    v_enq := public.pd_enqueue(
      p_env, p_zid, v_product, 'math', v_req_key, p_frame_sha,
      p_run_id, p_job_id,
      'math-input:' || p_manifest_sha, p_manifest_sha, p_frame_sha, p_build_digest,
      p_priority, p_max_attempts,
      'math_compute', NULL, v_product, p_frame_json
    );
    IF v_enq->>'outcome' <> 'enqueued' THEN
      RAISE EXCEPTION 'unexpected pd_enqueue outcome: %', v_enq->>'outcome';
    END IF;

    INSERT INTO public.math_job_chains (
      env, root_job_id, zid, kind, chain_key, state, created_at, updated_at
    ) VALUES (
      p_env, v_root, p_zid, 'routing_weights', p_chain_key, 'active', clock_timestamp(), clock_timestamp()
    );

    INSERT INTO public.math_job_admissions (
      env, job_id, zid, root_job_id, source_id, previous_job_id, created_at
    ) VALUES (
      p_env, p_job_id, p_zid, v_root, p_source_id, NULL, clock_timestamp()
    );

  ELSIF p_action = 'record_refusal_on_chain' THEN
    IF p_expected_root_job_id IS NULL THEN
      RETURN jsonb_build_object('outcome', 'invalid_transition', 'reason', 'refusal_on_chain_requires_root');
    END IF;
    v_root := p_expected_root_job_id;
    v_prev := NULL;
    UPDATE public.math_job_chains
    SET refused_order_key = p_refused_order_key,
        refused_source_id = left(p_refused_source_id, 256),
        refused_reason = left(p_refused_reason, 256),
        updated_at = clock_timestamp()
    WHERE env = p_env AND root_job_id = p_expected_root_job_id;

  ELSIF p_action = 'record_refusal_new_root' THEN
    IF p_expected_chain_state = 'active' AND p_end_state IS NULL THEN
      RETURN jsonb_build_object('outcome', 'invalid_transition', 'reason', 'active_chain_must_end_before_refusal_root');
    END IF;
    v_root := p_job_id;
    v_prev := NULL;
    v_product := 'math:' || p_job_id::text;
    v_req_key := 'math:' || p_chain_key || ':' || p_source_id;

    v_enq := public.pd_enqueue(
      p_env, p_zid, v_product, 'math', v_req_key, p_frame_sha,
      p_run_id, p_job_id,
      'math-input:' || p_manifest_sha, p_manifest_sha, p_frame_sha, p_build_digest,
      p_priority, p_max_attempts,
      'math_compute', NULL, v_product, p_frame_json
    );
    IF v_enq->>'outcome' <> 'enqueued' THEN
      RAISE EXCEPTION 'unexpected pd_enqueue outcome: %', v_enq->>'outcome';
    END IF;

    SELECT * INTO v_job
    FROM public.polis_queue_jobs q
    WHERE q.env = p_env AND q.job_id = p_job_id
    FOR UPDATE;

    v_cancel := public.pq_cancel(p_env, p_job_id, v_job.mgmt_version);
    IF v_cancel->>'outcome' <> 'cancelled' THEN
      RAISE EXCEPTION 'unexpected pq_cancel outcome on refusal root: %', v_cancel->>'outcome';
    END IF;

    INSERT INTO public.math_job_chains (
      env, root_job_id, zid, kind, chain_key, state, state_reason,
      refused_order_key, refused_source_id, refused_reason, created_at, updated_at
    ) VALUES (
      p_env, v_root, p_zid, 'routing_weights', p_chain_key, 'stopped',
      left(p_refused_reason, 256),
      p_refused_order_key, left(p_refused_source_id, 256), left(p_refused_reason, 256),
      clock_timestamp(), clock_timestamp()
    );

    INSERT INTO public.math_job_admissions (
      env, job_id, zid, root_job_id, source_id, previous_job_id, created_at
    ) VALUES (
      p_env, p_job_id, p_zid, v_root, p_source_id, NULL, clock_timestamp()
    );
  END IF;

  -- Upsert/update head row: increment revision and record build fence (never
  -- clears published_job_id!).
  IF NOT v_head_found THEN
    INSERT INTO public.math_routing_heads (
      env, zid, chain_key, published_job_id, revision, build_rank, build_digest
    ) VALUES (
      p_env, p_zid, p_chain_key, NULL, 1, p_build_rank, p_build_digest
    )
    RETURNING revision INTO v_rev;
  ELSE
    v_new_rank := CASE WHEN p_build_rank > h.build_rank THEN p_build_rank ELSE h.build_rank END;
    v_new_digest := CASE WHEN p_build_rank > h.build_rank THEN p_build_digest ELSE h.build_digest END;
    UPDATE public.math_routing_heads
    SET revision = revision + 1,
        build_rank = v_new_rank,
        build_digest = v_new_digest
    WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
    RETURNING revision INTO v_rev;
  END IF;

  RETURN jsonb_build_object(
    'outcome', 'ok',
    'revision', v_rev,
    'job_id', p_job_id,
    'root_job_id', v_root,
    'previous_job_id', v_prev
  );
END $$;

-- 9.2 public.routing_claim:
--     Claims at most one ready routing_weights job matching exact permitted
--     (zid, chain_key) pairs, environment, active chain sole tail, admitted
--     build digest, and head (build_rank, build_digest) equality BEFORE
--     locking the queue row with SKIP LOCKED.
CREATE FUNCTION public.routing_claim(
  p_env text,
  p_priority smallint,
  p_owner uuid,
  p_attempt uuid,
  p_lease_seconds integer,
  p_zids integer[],
  p_chain_keys text[],
  p_build_rank bigint,
  p_build_digest text
) RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
AS $$
#variable_conflict use_column
DECLARE j public.polis_queue_jobs;
BEGIN
  IF NOT pg_catalog.pg_has_role(session_user, 'polis_queue_executor', 'MEMBER') THEN
    RAISE EXCEPTION 'routing_claim requires polis_queue_executor login' USING ERRCODE = '42501';
  END IF;

  IF p_env IS NULL OR p_env = ''
     OR p_priority IS NULL
     OR p_owner IS NULL OR p_attempt IS NULL
     OR p_lease_seconds IS NULL OR p_lease_seconds NOT BETWEEN 10 AND 900
     OR p_zids IS NULL OR p_chain_keys IS NULL
     OR cardinality(p_zids) NOT BETWEEN 1 AND 1000
     OR cardinality(p_zids) <> cardinality(p_chain_keys)
     OR array_position(p_zids, NULL) IS NOT NULL
     OR array_position(p_chain_keys, NULL) IS NOT NULL
     OR p_build_rank IS NULL OR p_build_rank <= 0
     OR p_build_digest IS NULL OR p_build_digest !~ '^[0-9a-f]{40,64}$'
  THEN
    RAISE EXCEPTION 'invalid routing_claim arguments' USING ERRCODE = '22023';
  END IF;

  WITH allowed AS (
    SELECT DISTINCT a.zid, a.chain_key
    FROM unnest(p_zids, p_chain_keys) AS a(zid, chain_key)
  ),
  candidate AS (
    SELECT q.env, q.job_id
    FROM public.polis_queue_jobs q
    JOIN public.polis_queue_runs r
      ON r.env = q.env AND r.run_id = q.run_id
    JOIN public.delphi_jobs d
      ON d.env = q.env AND d.job_id = q.job_id
    JOIN public.math_job_admissions m
      ON m.env = q.env AND m.job_id = q.job_id
    JOIN public.math_job_chains c
      ON c.env = m.env AND c.root_job_id = m.root_job_id
    JOIN allowed al
      ON al.zid = c.zid AND al.chain_key = c.chain_key
    JOIN public.math_routing_heads h
      ON h.env = c.env AND h.zid = c.zid AND h.chain_key = c.chain_key
    WHERE q.env = p_env
      AND q.priority = p_priority
      AND q.worker_class = 'math_compute'
      AND q.stage = 'math_compute'
      AND c.kind = 'routing_weights'
      AND c.state = 'active'
      -- Active chain's sole tail only.
      AND NOT EXISTS (
        SELECT 1 FROM public.math_job_admissions b
        WHERE b.env = m.env AND b.root_job_id = m.root_job_id
          AND b.previous_job_id = m.job_id
      )
      -- Exact build rank and digest equality on head and admitted run.
      AND h.build_rank = p_build_rank
      AND h.build_digest = p_build_digest
      AND r.code_image_digest = p_build_digest
      AND q.state IN ('queued', 'retry_wait')
      AND q.eligible_at <= statement_timestamp()
      AND q.attempt_count - q.parked_attempt_count < q.max_attempts
      AND (m.previous_job_id IS NULL OR EXISTS (
        SELECT 1 FROM public.polis_queue_jobs p
        WHERE p.env = m.env AND p.job_id = m.previous_job_id AND p.state = 'succeeded'
      ))
      AND NOT EXISTS (
        SELECT 1 FROM public.delphi_job_inputs i
        JOIN public.delphi_jobs p ON p.job_id = i.producer_job_id
        WHERE i.consumer_job_id = q.job_id
          AND (p.status <> 'succeeded' OR p.output_manifest_digest IS DISTINCT FROM i.producer_output_digest)
      )
      AND NOT EXISTS (
        SELECT 1 FROM public.delphi_provider_requests pr
        WHERE pr.env = q.env AND pr.job_id = q.job_id AND pr.state IN ('intent', 'submission_unknown')
      )
    ORDER BY q.eligible_at, q.created_at, q.job_id
    FOR UPDATE OF q SKIP LOCKED
    LIMIT 1
  )
  UPDATE public.polis_queue_jobs q
  SET state = 'running',
      owner_id = p_owner,
      attempt_id = p_attempt,
      locked_until = clock_timestamp() + make_interval(secs => p_lease_seconds),
      lease_epoch = q.lease_epoch + 1,
      version = q.version + 1,
      mgmt_version = q.mgmt_version + 1,
      attempt_count = q.attempt_count + 1,
      updated_at = clock_timestamp()
  FROM candidate c
  WHERE q.env = c.env AND q.job_id = c.job_id
  RETURNING q.* INTO j;

  IF NOT FOUND THEN
    RETURN jsonb_build_object('schema_version', 'polis-queue/2', 'outcome', 'none');
  END IF;

  INSERT INTO public.polis_queue_attempts (env, attempt_id, job_id, owner_id, lease_epoch, outcome)
  VALUES (j.env, j.attempt_id, j.job_id, j.owner_id, j.lease_epoch, 'running');

  RETURN public.pq_result('owned', j);
END $$;

-- 9.3 public.routing_settle:
--     Under scope advisory lock (head -> queue job -> chain), compares Rust's
--     observed head revision, queue job state/version/mgmt_version/attempt/error,
--     and chain state/reason, then stores Rust's explicit transition atomically:
--       - 'fail_attempt_and_chain'
--       - 'settle_chain'
--       - 'cancel_unstarted_and_supersede'
--       - 'advance_fence'
--     Zero interpretation of error codes, prose, or elapsed time. Workers are
--     never permitted to rearm a stopped chain.
CREATE FUNCTION public.routing_settle(
  p_env text,
  p_zid integer,
  p_chain_key text,
  p_expected_revision bigint,
  p_build_rank bigint,
  p_build_digest text,
  p_action text,
  p_root_job_id uuid,
  p_job_id uuid,
  p_expected_chain_state text,
  p_expected_chain_failure text,
  p_expected_job_state text,
  p_expected_job_version bigint,
  p_expected_mgmt_version bigint,
  p_expected_attempt_id uuid,
  p_expected_error_code text,
  p_expected_has_attempts boolean,
  p_owner uuid,
  p_attempt uuid,
  p_lease_epoch bigint,
  p_end_action text,
  p_end_error text,
  p_target_chain_state text,
  p_target_state_reason text,
  p_target_failure_reason text,
  p_advance_fence boolean
) RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
AS $$
DECLARE
  h public.math_routing_heads;
  q public.polis_queue_jobs;
  c public.math_job_chains;
  v_has_attempts boolean;
  v_win_attempt uuid;
  v_end_reply jsonb;
  v_cancel jsonb;
  v_rev bigint;
  v_in_flight integer;
  v_new_rank bigint;
  v_new_digest text;
  v_next_failures integer;
BEGIN
  IF NOT pg_catalog.pg_has_role(session_user, 'polis_queue_executor', 'MEMBER') THEN
    RAISE EXCEPTION 'routing_settle requires polis_queue_executor login' USING ERRCODE = '42501';
  END IF;

  IF p_env IS NULL OR p_env = '' OR length(p_env) > 999
     OR p_zid IS NULL OR p_zid <= 0
     OR p_chain_key IS NULL OR p_chain_key !~ '^[0-9a-f]{64}$'
     OR p_expected_revision IS NULL OR p_expected_revision < 0
     OR p_build_rank IS NULL OR p_build_rank <= 0
     OR p_build_digest IS NULL OR p_build_digest !~ '^[0-9a-f]{40,64}$'
     OR p_action IS NULL OR p_action NOT IN (
          'fail_attempt_and_chain', 'settle_chain', 'cancel_unstarted_and_supersede', 'advance_fence'
        )
     OR (p_target_chain_state IS NOT NULL AND p_target_chain_state NOT IN ('active', 'stopped', 'superseded'))
  THEN
    RAISE EXCEPTION 'invalid routing_settle arguments' USING ERRCODE = '22023';
  END IF;

  -- Lock order: scope advisory -> head -> queue job -> chain.
  PERFORM pg_catalog.pg_advisory_xact_lock(
    pg_catalog.hashtextextended(
      jsonb_build_array('routing_weights', p_env, p_zid, p_chain_key)::text, 0
    )
  );

  SELECT * INTO h
  FROM public.math_routing_heads
  WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
  FOR UPDATE;

  IF NOT FOUND OR h.revision <> p_expected_revision THEN
    RETURN jsonb_build_object(
      'outcome', 'revision_mismatch',
      'revision', CASE WHEN FOUND THEN h.revision ELSE NULL END
    );
  END IF;

  -- Build fence: reject lower rank; reject different code at equal rank.
  IF h.build_rank > 0 THEN
    IF p_build_rank < h.build_rank THEN
      RETURN jsonb_build_object(
        'outcome', 'build_fenced',
        'build_rank', h.build_rank,
        'build_digest', h.build_digest,
        'revision', h.revision
      );
    END IF;
    IF p_build_rank = h.build_rank AND p_build_digest IS DISTINCT FROM h.build_digest THEN
      RETURN jsonb_build_object(
        'outcome', 'same_rank_digest_conflict',
        'build_rank', h.build_rank,
        'build_digest', h.build_digest,
        'revision', h.revision
      );
    END IF;
  END IF;

  -- Action: advance_fence (idle head with zero non-terminal jobs advances rank/digest).
  IF p_action = 'advance_fence' THEN
    IF h.build_rank > 0 AND p_build_rank <= h.build_rank THEN
      RETURN jsonb_build_object('outcome', 'fence_already_at_or_above', 'revision', h.revision);
    END IF;
    SELECT count(*) INTO v_in_flight
    FROM public.math_job_chains mc
    JOIN public.math_job_admissions ma ON ma.env = mc.env AND ma.root_job_id = mc.root_job_id
    JOIN public.polis_queue_jobs mq ON mq.env = ma.env AND mq.job_id = ma.job_id
    WHERE mc.env = p_env AND mc.zid = p_zid AND mc.kind = 'routing_weights'
      AND mc.chain_key = p_chain_key
      AND mq.state IN ('queued', 'retry_wait', 'running', 'parked');
    IF v_in_flight > 0 THEN
      RETURN jsonb_build_object('outcome', 'work_in_flight', 'count', v_in_flight, 'revision', h.revision);
    END IF;
    UPDATE public.math_routing_heads
    SET revision = revision + 1,
        build_rank = p_build_rank,
        build_digest = p_build_digest
    WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
    RETURNING revision INTO v_rev;
    RETURN jsonb_build_object('outcome', 'ok', 'revision', v_rev);
  END IF;

  -- All remaining actions operate on a specific (job_id, root_job_id).
  IF p_root_job_id IS NULL OR p_job_id IS NULL THEN
    RAISE EXCEPTION 'routing_settle % requires root_job_id and job_id', p_action USING ERRCODE = '22023';
  END IF;

  -- Action: fail_attempt_and_chain.
  -- Retention-safe lock order: polis_queue_jobs -> math_job_chains -> pq_end_attempt
  -- (which locks polis_queue_runs and stamps process_exit_confirmed_at even if fenced).
  IF p_action = 'fail_attempt_and_chain' THEN
    IF p_owner IS NULL OR p_attempt IS NULL OR p_lease_epoch IS NULL
       OR p_end_action IS NULL OR p_end_action NOT IN ('retry', 'permanent', 'release', 'park')
    THEN
      RAISE EXCEPTION 'invalid fail_attempt_and_chain arguments' USING ERRCODE = '22023';
    END IF;

    SELECT * INTO q
    FROM public.polis_queue_jobs
    WHERE env = p_env AND job_id = p_job_id
    FOR UPDATE;

    IF FOUND THEN
      SELECT * INTO c
      FROM public.math_job_chains
      WHERE env = p_env AND root_job_id = p_root_job_id
        AND zid = p_zid AND kind = 'routing_weights' AND chain_key = p_chain_key
      FOR NO KEY UPDATE;
    END IF;

    v_end_reply := public.pq_end_attempt(
      p_env, p_job_id, p_owner, p_attempt, p_lease_epoch,
      p_end_action, p_end_error, true, NULL
    );
    IF v_end_reply->>'outcome' = 'fenced' THEN
      RETURN jsonb_build_object('outcome', 'fenced', 'queue', v_end_reply, 'revision', h.revision);
    END IF;

    SELECT * INTO c
    FROM public.math_job_chains
    WHERE env = p_env AND root_job_id = p_root_job_id
      AND zid = p_zid AND kind = 'routing_weights' AND chain_key = p_chain_key
    FOR NO KEY UPDATE;
    IF NOT FOUND THEN
      RAISE EXCEPTION 'routing_settle chain_missing' USING ERRCODE = 'P0001';
    END IF;
    IF NOT EXISTS (
      SELECT 1 FROM public.math_job_admissions a
      WHERE a.env = p_env AND a.root_job_id = p_root_job_id AND a.job_id = p_job_id
    ) THEN
      RAISE EXCEPTION 'routing_settle admission_mismatch' USING ERRCODE = 'P0001';
    END IF;
    IF p_target_chain_state IS NOT NULL AND c.state = 'active' THEN
      v_next_failures := CASE
        WHEN p_target_chain_state = 'superseded' THEN c.consecutive_failures
        ELSE c.consecutive_failures + 1
      END;
      UPDATE public.math_job_chains
      SET state = p_target_chain_state,
          state_reason = COALESCE(left(NULLIF(p_target_state_reason, ''), 256), state_reason),
          last_failure_reason = COALESCE(left(NULLIF(p_target_failure_reason, ''), 256), last_failure_reason),
          consecutive_failures = v_next_failures,
          updated_at = clock_timestamp()
      WHERE env = p_env AND root_job_id = p_root_job_id;
    END IF;

    UPDATE public.math_routing_heads
    SET revision = revision + 1
    WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
    RETURNING revision INTO v_rev;

    RETURN jsonb_build_object(
      'outcome', 'ok',
      'queue', v_end_reply,
      'revision', v_rev
    );
  END IF;

  -- Lock queue job BEFORE chain row.
  SELECT * INTO q
  FROM public.polis_queue_jobs
  WHERE env = p_env AND job_id = p_job_id
  FOR UPDATE;
  IF NOT FOUND THEN
    RETURN jsonb_build_object('outcome', 'job_missing', 'revision', h.revision);
  END IF;

  SELECT * INTO c
  FROM public.math_job_chains
  WHERE env = p_env AND root_job_id = p_root_job_id
    AND zid = p_zid AND kind = 'routing_weights' AND chain_key = p_chain_key
  FOR NO KEY UPDATE;
  IF NOT FOUND THEN
    RETURN jsonb_build_object('outcome', 'chain_missing', 'revision', h.revision);
  END IF;

  IF NOT EXISTS (
    SELECT 1 FROM public.math_job_admissions a
    WHERE a.env = p_env AND a.root_job_id = p_root_job_id AND a.job_id = p_job_id
  ) THEN
    RETURN jsonb_build_object('outcome', 'admission_mismatch', 'revision', h.revision);
  END IF;

  -- Compare chain observation.
  IF c.state IS DISTINCT FROM p_expected_chain_state
     OR c.last_failure_reason IS DISTINCT FROM p_expected_chain_failure
  THEN
    RETURN jsonb_build_object(
      'outcome', 'chain_mismatch',
      'actual_state', c.state,
      'actual_failure', c.last_failure_reason,
      'revision', h.revision
    );
  END IF;

  -- No worker permission to rearm a stopped chain (or reactivate an ended one).
  IF p_target_chain_state IS NOT NULL THEN
    IF c.state = 'stopped' AND p_target_chain_state <> 'stopped' THEN
      RETURN jsonb_build_object('outcome', 'rearm_forbidden', 'revision', h.revision);
    END IF;
    IF c.state = 'superseded' AND p_target_chain_state <> 'superseded' THEN
      RETURN jsonb_build_object('outcome', 'rearm_forbidden', 'revision', h.revision);
    END IF;
  END IF;

  v_has_attempts := EXISTS (
    SELECT 1 FROM public.polis_queue_attempts a
    WHERE a.env = p_env AND a.job_id = p_job_id
  );
  v_win_attempt := COALESCE(q.attempt_id, q.terminal_attempt_id);

  -- For settle_chain and cancel_unstarted_and_supersede: strict observation compare!
  IF q.state IS DISTINCT FROM p_expected_job_state
     OR q.version IS DISTINCT FROM p_expected_job_version
     OR q.mgmt_version IS DISTINCT FROM p_expected_mgmt_version
     OR v_win_attempt IS DISTINCT FROM p_expected_attempt_id
     OR NULLIF(q.last_error_code, '') IS DISTINCT FROM NULLIF(p_expected_error_code, '')
     OR v_has_attempts IS DISTINCT FROM p_expected_has_attempts
  THEN
    RETURN jsonb_build_object(
      'outcome', 'observation_mismatch',
      'actual_job_state', q.state,
      'actual_version', q.version,
      'actual_mgmt_version', q.mgmt_version,
      'actual_attempt_id', v_win_attempt,
      'actual_error_code', q.last_error_code,
      'actual_has_attempts', v_has_attempts,
      'revision', h.revision
    );
  END IF;

  IF p_action = 'cancel_unstarted_and_supersede' THEN
    IF q.state NOT IN ('queued', 'retry_wait') OR v_has_attempts THEN
      RETURN jsonb_build_object(
        'outcome', 'not_unstarted',
        'actual_job_state', q.state,
        'actual_has_attempts', v_has_attempts,
        'revision', h.revision
      );
    END IF;

    v_cancel := public.pq_cancel(p_env, p_job_id, p_expected_mgmt_version);
    IF v_cancel->>'outcome' <> 'cancelled' THEN
      RETURN jsonb_build_object(
        'outcome', 'cancel_refused',
        'queue', v_cancel,
        'revision', h.revision
      );
    END IF;

    IF p_target_chain_state IS NOT NULL THEN
      UPDATE public.math_job_chains
      SET state = p_target_chain_state,
          state_reason = COALESCE(left(NULLIF(p_target_state_reason, ''), 256), state_reason),
          updated_at = clock_timestamp()
      WHERE env = p_env AND root_job_id = p_root_job_id;
    END IF;

    v_new_rank := CASE WHEN COALESCE(p_advance_fence, false) AND p_build_rank > h.build_rank THEN p_build_rank ELSE h.build_rank END;
    v_new_digest := CASE WHEN COALESCE(p_advance_fence, false) AND p_build_rank > h.build_rank THEN p_build_digest ELSE h.build_digest END;

    UPDATE public.math_routing_heads
    SET revision = revision + 1,
        build_rank = v_new_rank,
        build_digest = v_new_digest
    WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
    RETURNING revision INTO v_rev;

    RETURN jsonb_build_object(
      'outcome', 'ok',
      'queue', v_cancel,
      'revision', v_rev
    );
  END IF;

  -- Action: settle_chain (sweep/repair of a committed terminal tail).
  IF q.state NOT IN ('dead', 'cancelled', 'succeeded') THEN
    RETURN jsonb_build_object('outcome', 'job_not_terminal', 'actual_job_state', q.state, 'revision', h.revision);
  END IF;

  IF p_target_chain_state IS NOT NULL THEN
    v_next_failures := CASE
      WHEN p_target_chain_state = 'stopped' AND c.state = 'active' THEN c.consecutive_failures + 1
      ELSE c.consecutive_failures
    END;
    UPDATE public.math_job_chains
    SET state = p_target_chain_state,
        state_reason = COALESCE(left(NULLIF(p_target_state_reason, ''), 256), state_reason),
        last_failure_reason = COALESCE(left(NULLIF(p_target_failure_reason, ''), 256), last_failure_reason),
        consecutive_failures = v_next_failures,
        updated_at = clock_timestamp()
    WHERE env = p_env AND root_job_id = p_root_job_id;
  END IF;

  v_new_rank := CASE WHEN COALESCE(p_advance_fence, false) AND p_build_rank > h.build_rank THEN p_build_rank ELSE h.build_rank END;
  v_new_digest := CASE WHEN COALESCE(p_advance_fence, false) AND p_build_rank > h.build_rank THEN p_build_digest ELSE h.build_digest END;

  UPDATE public.math_routing_heads
  SET revision = revision + 1,
      build_rank = v_new_rank,
      build_digest = v_new_digest
  WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
  RETURNING revision INTO v_rev;

  RETURN jsonb_build_object('outcome', 'ok', 'revision', v_rev);
END $$;

-- 9.4 public.routing_publish:
--     Fences lease, revision, build rank/digest, scope, active sole tail,
--     predecessor digest, and bound manifest source metadata against live
--     public.math_routing_source. Requires pq_finalize success, stores the
--     verified result, resets consecutive_failures, and swaps published_job_id
--     atomically in one transaction.
CREATE FUNCTION public.routing_publish(
  p_env text,
  p_zid integer,
  p_chain_key text,
  p_job_id uuid,
  p_owner uuid,
  p_attempt uuid,
  p_lease_epoch bigint,
  p_expected_revision bigint,
  p_build_rank bigint,
  p_build_digest text,
  p_code_digest text,
  p_input_digest text,
  p_output bytea,
  p_output_sha256 text,
  p_facts jsonb,
  p_manifest_line text
) RETURNS jsonb
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
AS $$
DECLARE
  h public.math_routing_heads;
  q public.polis_queue_jobs;
  qr public.polis_queue_runs;
  adm public.math_job_admissions;
  c public.math_job_chains;
  v_manifest_body bytea;
  v_manifest jsonb;
  v_math_env text;
  v_admitted_tick bigint;
  v_admitted_mod bigint;
  v_admitted_vote_ts bigint;
  v_has_mod boolean;
  v_prev_sha text;
  v_actual_prev_sha text;
  v_src record;
  v_fin jsonb;
  v_rev bigint;
BEGIN
  IF NOT pg_catalog.pg_has_role(session_user, 'polis_queue_executor', 'MEMBER') THEN
    RAISE EXCEPTION 'routing_publish requires polis_queue_executor login' USING ERRCODE = '42501';
  END IF;

  IF p_env IS NULL OR p_env = '' OR length(p_env) > 999
     OR p_zid IS NULL OR p_zid <= 0
     OR p_chain_key IS NULL OR p_chain_key !~ '^[0-9a-f]{64}$'
     OR p_job_id IS NULL OR p_owner IS NULL OR p_attempt IS NULL OR p_lease_epoch IS NULL
     OR p_expected_revision IS NULL OR p_expected_revision < 0
     OR p_build_rank IS NULL OR p_build_rank <= 0
     OR p_build_digest IS NULL OR p_build_digest !~ '^[0-9a-f]{40,64}$'
     OR p_code_digest IS NULL OR p_code_digest !~ '^[0-9a-f]{40,64}$'
     OR p_output IS NULL
     OR p_output_sha256 IS NULL OR p_output_sha256 !~ '^[0-9a-f]{64}$'
     OR p_facts IS NULL OR jsonb_typeof(p_facts) <> 'object'
     OR p_manifest_line IS NULL OR p_manifest_line = ''
  THEN
    RAISE EXCEPTION 'invalid routing_publish arguments' USING ERRCODE = '22023';
  END IF;

  IF p_code_digest IS DISTINCT FROM p_build_digest THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'code_digest_mismatch');
  END IF;

  IF encode(sha256(p_output), 'hex') IS DISTINCT FROM p_output_sha256 THEN
    RETURN jsonb_build_object('outcome', 'invalid_output', 'reason', 'output_sha256_mismatch');
  END IF;

  -- Lock order: scope advisory -> head -> queue job -> chain.
  PERFORM pg_catalog.pg_advisory_xact_lock(
    pg_catalog.hashtextextended(
      jsonb_build_array('routing_weights', p_env, p_zid, p_chain_key)::text, 0
    )
  );

  SELECT * INTO h
  FROM public.math_routing_heads
  WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
  FOR UPDATE;

  IF NOT FOUND OR h.revision <> p_expected_revision THEN
    RETURN jsonb_build_object(
      'outcome', 'fenced',
      'reason', 'revision_mismatch',
      'revision', CASE WHEN FOUND THEN h.revision ELSE NULL END
    );
  END IF;

  IF h.build_rank <> p_build_rank OR h.build_digest IS DISTINCT FROM p_build_digest THEN
    RETURN jsonb_build_object(
      'outcome', 'fenced',
      'reason', 'build_fenced',
      'build_rank', h.build_rank,
      'build_digest', h.build_digest,
      'revision', h.revision
    );
  END IF;

  SELECT * INTO q
  FROM public.polis_queue_jobs
  WHERE env = p_env AND job_id = p_job_id
  FOR UPDATE;

  IF NOT FOUND OR NOT public.pq_owns(q, p_owner, p_attempt, p_lease_epoch) THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'lease_not_owned', 'revision', h.revision);
  END IF;

  SELECT * INTO qr
  FROM public.polis_queue_runs
  WHERE env = p_env AND run_id = q.run_id;

  IF NOT FOUND OR qr.code_image_digest IS DISTINCT FROM p_build_digest THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'run_digest_mismatch', 'revision', h.revision);
  END IF;

  SELECT * INTO adm
  FROM public.math_job_admissions
  WHERE env = p_env AND job_id = p_job_id AND zid = p_zid;

  IF NOT FOUND THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'admission_missing', 'revision', h.revision);
  END IF;

  SELECT * INTO c
  FROM public.math_job_chains
  WHERE env = p_env AND root_job_id = adm.root_job_id
    AND zid = p_zid AND kind = 'routing_weights' AND chain_key = p_chain_key
  FOR NO KEY UPDATE;

  IF NOT FOUND OR c.state <> 'active' THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'chain_not_active', 'revision', h.revision);
  END IF;

  IF EXISTS (
    SELECT 1 FROM public.math_job_admissions b
    WHERE b.env = p_env AND b.root_job_id = adm.root_job_id
      AND b.previous_job_id = adm.job_id
  ) THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'not_chain_tail', 'revision', h.revision);
  END IF;

  -- Resolve source metadata strictly from the job's bound admission manifest
  -- via polis_queue_runs.input_sha256 (never a caller-supplied current tuple).
  SELECT i.body INTO v_manifest_body
  FROM public.math_job_inputs i
  WHERE i.env = p_env AND i.zid = p_zid AND i.digest = qr.input_sha256;

  IF NOT FOUND OR v_manifest_body IS NULL THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'manifest_missing', 'revision', h.revision);
  END IF;

  v_manifest := convert_from(v_manifest_body, 'UTF8')::jsonb;
  IF jsonb_typeof(v_manifest) <> 'object'
     OR v_manifest->>'kind' IS DISTINCT FROM 'routing_weights'
     OR (v_manifest->>'zid')::integer IS DISTINCT FROM p_zid
     OR v_manifest->>'chain_key' IS DISTINCT FROM p_chain_key
     OR v_manifest->>'code_digest' IS DISTINCT FROM p_code_digest
     OR jsonb_typeof(v_manifest->'capture') <> 'object'
  THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'manifest_mismatch', 'revision', h.revision);
  END IF;

  v_math_env := v_manifest->>'math_env';
  v_admitted_tick := (v_manifest->'capture'->>'math_tick')::bigint;
  v_admitted_vote_ts := CASE
    WHEN v_manifest->'capture'->>'t' IS NULL THEN NULL
    ELSE (v_manifest->'capture'->>'t')::bigint
  END;
  v_has_mod := (v_manifest->'capture') ? 'modified';
  v_admitted_mod := CASE
    WHEN v_has_mod AND v_manifest->'capture'->>'modified' IS NOT NULL
    THEN (v_manifest->'capture'->>'modified')::bigint
    ELSE NULL
  END;

  IF v_math_env IS NULL OR v_math_env = '' OR v_admitted_tick IS NULL OR v_admitted_tick < 0 THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'manifest_source_invalid', 'revision', h.revision);
  END IF;

  -- Verify predecessor identity and digest if this job continues a chain.
  IF adm.previous_job_id IS NOT NULL THEN
    IF jsonb_typeof(v_manifest->'previous') <> 'object'
       OR (v_manifest->'previous'->>'job_id')::uuid IS DISTINCT FROM adm.previous_job_id
    THEN
      RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'predecessor_manifest_mismatch', 'revision', h.revision);
    END IF;
    v_prev_sha := v_manifest->'previous'->>'output_sha256';
    SELECT r.output_sha256 INTO v_actual_prev_sha
    FROM public.math_job_results r
    WHERE r.env = p_env AND r.job_id = adm.previous_job_id AND r.root_job_id = adm.root_job_id;
    IF NOT FOUND OR v_actual_prev_sha IS DISTINCT FROM v_prev_sha THEN
      RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'predecessor_digest_mismatch', 'revision', h.revision);
    END IF;
  END IF;

  -- Compare bound manifest source against live public.math_routing_source.
  SELECT s.math_tick::bigint AS math_tick,
         s.modified::bigint AS modified,
         s.last_vote_timestamp::bigint AS last_vote_timestamp
    INTO v_src
  FROM public.math_routing_source s
  WHERE s.zid = p_zid AND s.math_env = v_math_env;

  IF NOT FOUND OR v_src.math_tick IS NULL OR v_src.math_tick < 0 THEN
    RETURN jsonb_build_object(
      'outcome', 'source_superseded',
      'reason', 'source_missing',
      'revision', h.revision
    );
  END IF;

  IF v_src.math_tick IS DISTINCT FROM v_admitted_tick
     OR v_src.last_vote_timestamp IS DISTINCT FROM v_admitted_vote_ts
     OR (v_has_mod AND v_src.modified IS DISTINCT FROM v_admitted_mod)
  THEN
    RETURN jsonb_build_object(
      'outcome', 'source_superseded',
      'reason', 'source_changed',
      'admitted_tick', v_admitted_tick,
      'live_tick', v_src.math_tick,
      'live_modified', v_src.modified,
      'live_vote_ts', v_src.last_vote_timestamp,
      'revision', h.revision
    );
  END IF;

  -- Verify optional run-record input exists if named.
  IF p_input_digest IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM public.math_job_inputs i
    WHERE i.env = p_env AND i.zid = p_zid AND i.digest = p_input_digest
  ) THEN
    RETURN jsonb_build_object('outcome', 'fenced', 'reason', 'run_record_missing', 'revision', h.revision);
  END IF;

  -- Finalize queue attempt, store result, reset consecutive_failures, and swap
  -- published_job_id atomically inside one transaction.
  INSERT INTO public.polis_queue_logs (env, attempt_id, seq, stream, line)
  VALUES (p_env, p_attempt, 0, 'manifest', p_manifest_line)
  ON CONFLICT DO NOTHING;

  v_fin := public.pq_finalize(
    p_env,
    p_job_id,
    p_owner,
    p_attempt,
    p_lease_epoch,
    'file://math_job_results/' || p_env || '/' || p_job_id::text,
    encode(sha256(convert_to(p_manifest_line, 'UTF8')), 'hex')
  );
  IF v_fin->>'outcome' <> 'succeeded' THEN
    RAISE EXCEPTION 'routing_publish finalize refused: %', COALESCE(v_fin->>'outcome', 'none')
      USING ERRCODE = 'P0001';
  END IF;

  INSERT INTO public.math_job_results (
    env, job_id, zid, root_job_id, chain_key, order_key,
    code_digest, input_digest, output, output_sha256, facts, created_at
  ) VALUES (
    p_env, p_job_id, p_zid, adm.root_job_id, p_chain_key, v_admitted_tick,
    p_code_digest, p_input_digest, p_output, p_output_sha256, p_facts, clock_timestamp()
  );

  UPDATE public.math_job_chains
  SET consecutive_failures = 0,
      updated_at = clock_timestamp()
  WHERE env = p_env AND root_job_id = adm.root_job_id AND consecutive_failures <> 0;

  UPDATE public.math_routing_heads
  SET published_job_id = p_job_id,
      revision = revision + 1
  WHERE env = p_env AND zid = p_zid AND chain_key = p_chain_key
  RETURNING revision INTO v_rev;

  RETURN jsonb_build_object(
    'outcome', 'published',
    'revision', v_rev,
    'job_id', p_job_id,
    'root_job_id', adm.root_job_id,
    'order_key', v_admitted_tick
  );
END $$;

-- Strip ALL direct grants (including any created by ALTER DEFAULT PRIVILEGES)
-- on every new queue-owner relation and function, then apply ONLY the exact
-- least-privilege grants required by the design.
DO $$
DECLARE
  v_rel regclass;
  v_fn regprocedure;
  v_grantee regrole;
BEGIN
  FOREACH v_rel IN ARRAY ARRAY[
    'public.math_routing_heads'::regclass
  ] LOOP
    EXECUTE format('REVOKE ALL ON %s FROM PUBLIC', v_rel);
    FOR v_grantee IN
      SELECT DISTINCT a.grantee::regrole
      FROM pg_catalog.pg_class c
      CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(c.relacl, ARRAY[]::aclitem[])) a
      WHERE c.oid = v_rel
        AND a.grantee <> 0
        AND a.grantee <> c.relowner
    LOOP
      EXECUTE format('REVOKE ALL ON %s FROM %s', v_rel, v_grantee);
    END LOOP;
  END LOOP;

  FOREACH v_fn IN ARRAY ARRAY[
    'public.routing_write_fence()'::regprocedure,
    'public.routing_admit(text,integer,text,text,bigint,bigint,text,uuid,text,uuid,text,text,bigint,bigint,bigint,text,text,text,bigint,text,text,uuid,uuid,text,smallint,integer,text,text,jsonb)'::regprocedure,
    'public.routing_claim(text,smallint,uuid,uuid,integer,integer[],text[],bigint,text)'::regprocedure,
    'public.routing_settle(text,integer,text,bigint,bigint,text,text,uuid,uuid,text,text,text,bigint,bigint,uuid,text,boolean,uuid,uuid,bigint,text,text,text,text,text,boolean)'::regprocedure,
    'public.routing_publish(text,integer,text,uuid,uuid,uuid,bigint,bigint,bigint,text,text,text,bytea,text,jsonb,text)'::regprocedure
  ] LOOP
    EXECUTE format('REVOKE ALL ON FUNCTION %s FROM PUBLIC', v_fn);
    FOR v_grantee IN
      SELECT DISTINCT a.grantee::regrole
      FROM pg_catalog.pg_proc p
      CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(p.proacl, ARRAY[]::aclitem[])) a
      WHERE p.oid = v_fn
        AND a.grantee <> 0
        AND a.grantee <> p.proowner
    LOOP
      EXECUTE format('REVOKE ALL ON FUNCTION %s FROM %s', v_fn, v_grantee);
    END LOOP;
  END LOOP;
END $$;

GRANT SELECT ON public.math_routing_heads TO polis_math_worker;
-- CREATE OR REPLACE preserves all grants on the existing reader.

GRANT EXECUTE ON FUNCTION public.routing_admit(
  text, integer, text, text, bigint, bigint, text, uuid, text, uuid, text, text,
  bigint, bigint, bigint, text, text, text, bigint, text, text,
  uuid, uuid, text, smallint, integer, text, text, jsonb
) TO polis_math_worker;

GRANT EXECUTE ON FUNCTION public.routing_claim(
  text, smallint, uuid, uuid, integer, integer[], text[], bigint, text
) TO polis_math_worker;

GRANT EXECUTE ON FUNCTION public.routing_settle(
  text, integer, text, bigint, bigint, text, text, uuid, uuid, text, text,
  text, bigint, bigint, uuid, text, boolean, uuid, uuid, bigint, text, text,
  text, text, text, boolean
) TO polis_math_worker;

GRANT EXECUTE ON FUNCTION public.routing_publish(
  text, integer, text, uuid, uuid, uuid, bigint, bigint, bigint, text,
  text, text, bytea, text, jsonb, text
) TO polis_math_worker;

-- 10. Post-fence drain verification AND exhaustive effective-privilege check
--     (including inherited role memberships!) across ALL non-superuser roles
--     for every new relation, view, and routine.
DO $$
DECLARE
  v_in_flight integer;
  v_src_owner oid;
  v_role record;
  v_priv text;
  v_fn regprocedure;
  v_allowed boolean;
  v_is_qowner boolean;
  v_is_src_owner boolean;
  v_is_worker boolean;
  v_is_reader boolean;
  v_reader_member boolean;
  v_worker_member boolean;
  v_executor_member boolean;
BEGIN
  SELECT count(*) INTO v_in_flight
  FROM public.math_job_chains c
  JOIN public.math_job_admissions a ON a.env = c.env AND a.root_job_id = c.root_job_id
  JOIN public.polis_queue_jobs q ON q.env = a.env AND q.job_id = a.job_id
  WHERE c.kind = 'routing_weights'
    AND q.state IN ('queued', 'retry_wait', 'running', 'parked');
  IF v_in_flight > 0 THEN
    RAISE EXCEPTION 'post-fence check failed: % non-terminal routing_weights job(s) found', v_in_flight;
  END IF;

  -- Strict role hierarchy invariants: restricted roles must never inherit queue owner,
  -- and reader must never inherit worker or queue executor.
  IF pg_catalog.pg_has_role('polis_math_worker', 'polis_queue_owner', 'MEMBER')
     OR pg_catalog.pg_has_role('polis_routing_reader', 'polis_queue_owner', 'MEMBER')
     OR pg_catalog.pg_has_role('polis_routing_reader', 'polis_math_worker', 'MEMBER')
     OR pg_catalog.pg_has_role('polis_routing_reader', 'polis_queue_executor', 'MEMBER')
  THEN
    RAISE EXCEPTION 'unexpected role inheritance on restricted routing roles';
  END IF;

  -- PUBLIC must never hold any privilege on the routing reader view or new objects.
  IF pg_catalog.has_any_column_privilege(0::oid, 'public.math_routing_weights', 'SELECT,INSERT,UPDATE,REFERENCES')
     OR pg_catalog.has_table_privilege(0::oid, 'public.math_routing_weights', 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN')
  THEN
    RAISE EXCEPTION 'unexpected PUBLIC privilege on public.math_routing_weights';
  END IF;

  SELECT relowner INTO v_src_owner
  FROM pg_catalog.pg_class
  WHERE oid = 'public.math_routing_source'::regclass;

  -- Check every non-system role (excluding pg_* predefined roles and rds_*
  -- managed-platform roles). Distinguish restricted routing principals and
  -- new 000061 objects from platform admins, application owners, and outside
  -- read-only reporting roles that 000061 does not own.
  FOR v_role IN
    SELECT oid, rolname, rolsuper, rolcanlogin
    FROM pg_catalog.pg_roles
    WHERE rolname NOT LIKE 'pg\_%' ESCAPE '\'
      AND rolname NOT LIKE 'rds\_%' ESCAPE '\'
  LOOP
    -- Platform admin: PostgreSQL superuser or AWS RDS rds_superuser member.
    -- Allowed to hold CREATEROLE admin_option memberships on roles it created;
    -- refused only if granted an explicit non-admin routing role membership.
    IF v_role.rolsuper
       OR (pg_catalog.to_regrole('rds_superuser') IS NOT NULL
           AND pg_catalog.pg_has_role(v_role.oid, 'rds_superuser', 'USAGE'))
    THEN
      IF EXISTS (
        WITH RECURSIVE memberships(id) AS (
          SELECT v_role.oid UNION
          SELECT m.roleid
          FROM pg_catalog.pg_auth_members m
          JOIN memberships r ON m.member = r.id
          WHERE NOT m.admin_option AND (m.inherit_option OR m.set_option)
        )
        SELECT FROM memberships
        WHERE id IN ('polis_routing_reader'::regrole, 'polis_math_worker'::regrole)
      ) THEN
        RAISE EXCEPTION 'restricted routing principal % is a superuser or platform admin', v_role.rolname;
      END IF;
      CONTINUE;
    END IF;

    -- Identify restricted principals (USAGE or SET; excludes admin-only memberships).
    v_reader_member := (pg_catalog.pg_has_role(v_role.oid, 'polis_routing_reader', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'polis_routing_reader', 'SET'));
    v_worker_member := (pg_catalog.pg_has_role(v_role.oid, 'polis_math_worker', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'polis_math_worker', 'SET'));
    v_executor_member := (pg_catalog.pg_has_role(v_role.oid, 'polis_queue_executor', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'polis_queue_executor', 'SET'));

    -- Restricted routing principals (reader or worker) must stay strictly disjoint
    -- from each other and from queue owner, source owner, and cluster-wide roles.
    IF (v_reader_member AND (v_worker_member OR v_executor_member))
       OR ((v_reader_member OR v_worker_member) AND (
         (pg_catalog.pg_has_role(v_role.oid, 'polis_queue_owner', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'polis_queue_owner', 'SET'))
         OR (pg_catalog.pg_has_role(v_role.oid, v_src_owner, 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, v_src_owner, 'SET'))
         OR (pg_catalog.pg_has_role(v_role.oid, 'pg_read_all_data', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'pg_read_all_data', 'SET'))
         OR (pg_catalog.pg_has_role(v_role.oid, 'pg_write_all_data', 'USAGE') OR pg_catalog.pg_has_role(v_role.oid, 'pg_write_all_data', 'SET'))
         OR (pg_catalog.to_regrole('rds_superuser') IS NOT NULL
             AND pg_catalog.pg_has_role(v_role.oid, 'rds_superuser', 'SET'))))
    THEN
      RAISE EXCEPTION 'conflicting restricted routing roles for %', v_role.rolname;
    END IF;

    v_is_qowner := pg_catalog.pg_has_role(v_role.oid, 'polis_queue_owner', 'USAGE');
    v_is_src_owner := pg_catalog.pg_has_role(v_role.oid, v_src_owner, 'USAGE');
    v_is_worker := pg_catalog.pg_has_role(v_role.oid, 'polis_math_worker', 'USAGE');
    v_is_reader := pg_catalog.pg_has_role(v_role.oid, 'polis_routing_reader', 'USAGE');

    IF (v_reader_member OR v_worker_member) AND (
        NOT pg_catalog.has_schema_privilege(v_role.oid, 'public', 'USAGE')
        OR pg_catalog.has_schema_privilege(v_role.oid, 'public', 'CREATE')
        OR pg_catalog.has_function_privilege(v_role.oid,
          'public.pq_claim(text,smallint,uuid,uuid,integer,text,text[])'::regprocedure, 'EXECUTE')
            IS DISTINCT FROM pg_catalog.pg_has_role(v_role.oid, 'polis_queue_executor', 'USAGE')
    ) THEN
      RAISE EXCEPTION 'incompatible schema or claim privileges for %', v_role.rolname;
    END IF;

    IF v_reader_member AND (
      NOT pg_catalog.has_table_privilege(v_role.oid, 'public.math_routing_weights', 'SELECT')
      OR EXISTS (
        SELECT FROM pg_catalog.pg_class c
        WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r','v','m','p','f')
          AND c.relname NOT IN ('math_routing_weights','migrations')
          AND NOT EXISTS (SELECT FROM pg_catalog.pg_depend d
            WHERE d.classid = 'pg_catalog.pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e')
          AND (pg_catalog.has_any_column_privilege(v_role.oid, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
               OR pg_catalog.has_table_privilege(v_role.oid, c.oid, 'DELETE,TRUNCATE,TRIGGER,MAINTAIN'))
      )
    ) THEN
      RAISE EXCEPTION 'incompatible routing reader privileges for %', v_role.rolname;
    END IF;

    -- Worker logins and the base polis_queue_executor role must not read the routing reader view.
    IF (v_worker_member OR v_role.oid = 'polis_queue_executor'::regrole)
       AND pg_catalog.has_any_column_privilege(v_role.oid, 'public.math_routing_weights', 'SELECT')
    THEN
      RAISE EXCEPTION 'unexpected access to routing reader for %', v_role.rolname;
    END IF;

    -- Worker principals (including read-only capture logins holding polis_math_worker
    -- alone without polis_queue_executor) must stay within the 000051 read boundary.
    IF v_worker_member AND (
      (v_is_worker AND (
        NOT pg_catalog.has_table_privilege(v_role.oid, 'public.math_main', 'SELECT')
        OR NOT pg_catalog.has_table_privilege(v_role.oid, 'public.votes', 'SELECT')
      ))
      OR EXISTS (
        SELECT FROM pg_catalog.pg_attribute a
        WHERE a.attrelid IN ('public.polis_queue_jobs'::regclass,'public.polis_queue_runs'::regclass,
          'public.polis_queue_heads'::regclass,'public.polis_queue_attempts'::regclass,
          'public.polis_queue_requests'::regclass)
          AND a.attnum > 0 AND NOT a.attisdropped
          AND ((v_is_worker AND pg_catalog.has_column_privilege(v_role.oid,a.attrelid,a.attnum,'SELECT')
                IS DISTINCT FROM (a.attrelid = 'public.polis_queue_jobs'::regclass AND
                  a.attname IN ('env','job_id','stage','state','updated_at')))
            OR (NOT v_is_worker AND pg_catalog.has_column_privilege(v_role.oid,a.attrelid,a.attnum,'SELECT'))
            OR pg_catalog.has_column_privilege(v_role.oid,a.attrelid,a.attnum,'INSERT,UPDATE,REFERENCES')
            OR pg_catalog.has_table_privilege(v_role.oid,a.attrelid,'DELETE,TRUNCATE,TRIGGER,MAINTAIN'))
      )
    ) THEN
      RAISE EXCEPTION 'incompatible routing worker privileges for %', v_role.rolname;
    END IF;

    -- No non-owner, non-pg_write_all_data role may hold write privileges on math_routing_weights.
    IF NOT v_is_qowner
       AND NOT pg_catalog.pg_has_role(v_role.oid, 'pg_write_all_data', 'USAGE')
       AND (pg_catalog.has_any_column_privilege(v_role.oid, 'public.math_routing_weights', 'INSERT,UPDATE,REFERENCES')
            OR pg_catalog.has_table_privilege(v_role.oid, 'public.math_routing_weights', 'INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN'))
    THEN
      RAISE EXCEPTION 'unexpected write privilege on public.math_routing_weights for role %', v_role.rolname;
    END IF;

    FOREACH v_priv IN ARRAY ARRAY['SELECT','INSERT','UPDATE','DELETE','TRUNCATE','REFERENCES','TRIGGER','MAINTAIN'] LOOP
      -- 1) public.math_routing_heads (new object): queue owner full, worker SELECT,
      --    or cluster-wide pg_read/write_all_data on non-routing roles only.
      IF pg_catalog.has_table_privilege(v_role.oid, 'public.math_routing_heads', v_priv) THEN
        v_allowed := v_is_qowner
          OR (v_priv = 'SELECT' AND (v_is_worker OR pg_catalog.pg_has_role(v_role.oid, 'pg_read_all_data', 'USAGE')))
          OR (v_priv IN ('INSERT','UPDATE','DELETE') AND pg_catalog.pg_has_role(v_role.oid, 'pg_write_all_data', 'USAGE'));
        IF NOT v_allowed THEN
          RAISE EXCEPTION 'unexpected effective privilege % on public.math_routing_heads for role %', v_priv, v_role.rolname;
        END IF;
      END IF;

      -- 2) public.math_routing_source (new object): source owner full, queue owner SELECT,
      --    or cluster-wide pg_read/write_all_data on non-routing roles only.
      IF pg_catalog.has_table_privilege(v_role.oid, 'public.math_routing_source', v_priv) THEN
        v_allowed := v_is_src_owner
          OR (v_priv = 'SELECT' AND (v_is_qowner OR pg_catalog.pg_has_role(v_role.oid, 'pg_read_all_data', 'USAGE')))
          OR (v_priv IN ('INSERT','UPDATE','DELETE') AND pg_catalog.pg_has_role(v_role.oid, 'pg_write_all_data', 'USAGE'));
        IF NOT v_allowed THEN
          RAISE EXCEPTION 'unexpected effective privilege % on public.math_routing_source for role %', v_priv, v_role.rolname;
        END IF;
      END IF;
    END LOOP;

    -- 3) Trigger function (new object): queue owner only.
    IF pg_catalog.has_function_privilege(v_role.oid, 'public.routing_write_fence()'::regprocedure, 'EXECUTE')
       AND NOT v_is_qowner
    THEN
      RAISE EXCEPTION 'unexpected effective EXECUTE on public.routing_write_fence() for role %', v_role.rolname;
    END IF;

    -- 4) Four callable routines (new objects): queue owner or worker only.
    FOREACH v_fn IN ARRAY ARRAY[
      'public.routing_admit(text,integer,text,text,bigint,bigint,text,uuid,text,uuid,text,text,bigint,bigint,bigint,text,text,text,bigint,text,text,uuid,uuid,text,smallint,integer,text,text,jsonb)'::regprocedure,
      'public.routing_claim(text,smallint,uuid,uuid,integer,integer[],text[],bigint,text)'::regprocedure,
      'public.routing_settle(text,integer,text,bigint,bigint,text,text,uuid,uuid,text,text,text,bigint,bigint,uuid,text,boolean,uuid,uuid,bigint,text,text,text,text,text,boolean)'::regprocedure,
      'public.routing_publish(text,integer,text,uuid,uuid,uuid,bigint,bigint,bigint,text,text,text,bytea,text,jsonb,text)'::regprocedure
    ] LOOP
      IF pg_catalog.has_function_privilege(v_role.oid, v_fn, 'EXECUTE')
         AND NOT (v_is_qowner OR v_is_worker)
      THEN
        RAISE EXCEPTION 'unexpected effective EXECUTE on % for role %', v_fn, v_role.rolname;
      END IF;
    END LOOP;
  END LOOP;
END $$;

RESET ROLE;

COMMIT;
