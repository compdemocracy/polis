-- down/000061_remove_math_routing_heads.sql
-- Exceptional physical reversal of 000061_add_math_routing_heads.sql.
-- Runs under the migration runner's advisory lock in a single transaction,
-- verifies exact migration history, requires complete routing drain, verifies
-- that restoring the M51 view + ASC reader tiebreak preserves EVERY scope's
-- selected result (including NULL absence) in both directions, drops ONLY
-- 000061's objects (no CASCADE, zero math_main ACL alteration), and deletes
-- the matching public.migrations row so normal polis-migrate reapply works.

BEGIN;

SET LOCAL standard_conforming_strings = on;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '5min';
SET LOCAL transaction_timeout = '5min';
SET LOCAL idle_in_transaction_session_timeout = '30s';

-- Acquire the migration runner's database-wide advisory lock (0x506f6c69734d6967).
DO $$
BEGIN
  IF NOT pg_catalog.pg_try_advisory_xact_lock(5795970445610936679::bigint) THEN
    RAISE EXCEPTION 'cannot reverse 000061: migration runner advisory lock is currently held';
  END IF;
END $$;

-- 1. Verify exact migration history (must have 000061 applied, valid checksum,
--    and no later migration recorded).
DO $$
DECLARE
  v_checksum text;
  v_status text;
  v_later integer;
BEGIN
  IF pg_catalog.to_regclass('public.migrations') IS NULL THEN
    RAISE EXCEPTION 'cannot reverse 000061: public.migrations table does not exist';
  END IF;

  SELECT checksum, status INTO v_checksum, v_status
  FROM public.migrations
  WHERE name = '000061_add_math_routing_heads.sql';

  IF NOT FOUND OR v_checksum IS DISTINCT FROM '0bd6128e3b858db8e614a8718b1235658026ff2e6899fdfc2c49261f6816979d' OR v_status NOT IN ('APPLIED', 'ADOPTED') THEN
    RAISE EXCEPTION 'cannot reverse 000061: public.migrations row for 000061_add_math_routing_heads.sql is missing or checksum mismatch (found %, expected 0bd6128e3b858db8e614a8718b1235658026ff2e6899fdfc2c49261f6816979d)', COALESCE(v_checksum, '<null>');
  END IF;

  SELECT count(*) INTO v_later
  FROM public.migrations
  WHERE name > '000061_add_math_routing_heads.sql';

  IF v_later > 0 THEN
    RAISE EXCEPTION 'cannot reverse 000061: % later migration(s) exist in public.migrations', v_later;
  END IF;
END $$;

-- 2. Acquire strong locks up front in fixed order NOWAIT before inspecting
--    drain or comparing selected results.
-- Lock only the three math tables, heads, and replaced reader view.
-- NEVER lock public.math_routing_source here: locking a view recursively takes
-- ACCESS EXCLUSIVE on public.math_main and would stall participation reads.
LOCK TABLE
  public.math_job_chains,
  public.math_job_admissions,
  public.math_job_results,
  public.math_routing_heads,
  public.math_routing_weights
  IN ACCESS EXCLUSIVE MODE NOWAIT;

SET LOCAL ROLE polis_queue_owner;

-- 3. Require complete drain (zero non-terminal jobs, zero unsettled active tails).
DO $$
DECLARE
  v_in_flight integer;
  v_bad_tails integer;
BEGIN
  SELECT count(*) INTO v_in_flight
  FROM public.math_job_chains c
  JOIN public.math_job_admissions a ON a.env = c.env AND a.root_job_id = c.root_job_id
  JOIN public.polis_queue_jobs q ON q.env = a.env AND q.job_id = a.job_id
  WHERE c.kind = 'routing_weights'
    AND q.state IN ('queued', 'retry_wait', 'running', 'parked');

  IF v_in_flight > 0 THEN
    RAISE EXCEPTION 'cannot reverse 000061: % non-terminal routing_weights job(s) remain', v_in_flight;
  END IF;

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
  SELECT count(*) INTO v_bad_tails
  FROM per_chain
  WHERE tail_count <> 1 OR COALESCE(has_unsettled_tail, false);

  IF v_bad_tails > 0 THEN
    RAISE EXCEPTION 'cannot reverse 000061: % active routing_weights chain(s) have unsettled or ambiguous tails', v_bad_tails;
  END IF;

  -- Match the selector's effective root, including its tie break. An older
  -- operator transition remains as history after the replacement is admitted.
  IF EXISTS (
    SELECT FROM (
      SELECT DISTINCT ON (env,zid,chain_key) state, state_reason
      FROM public.math_job_chains WHERE kind = 'routing_weights'
      ORDER BY env,zid,chain_key,(state = 'active') DESC,created_at DESC,root_job_id DESC
    ) effective
    WHERE state = 'superseded' AND state_reason = 'operator_rearmed'
  ) THEN
    RAISE EXCEPTION 'cannot reverse 000061: unconsumed operator rearm';
  END IF;

  -- Legacy 000060 recoverability check: refuse reversal if any retained stop,
  -- failure, or refusal uses 000061-only encoding or lacks durable queue
  -- evidence required by the older 000060 program.
  PERFORM 1
  FROM public.math_job_chains c
  LEFT JOIN LATERAL (
    SELECT a.job_id, q.state AS job_state
    FROM public.math_job_admissions a
    LEFT JOIN public.polis_queue_jobs q ON q.env = a.env AND q.job_id = a.job_id
    WHERE a.env = c.env AND a.root_job_id = c.root_job_id
      AND NOT EXISTS (
        SELECT 1 FROM public.math_job_admissions b
        WHERE b.env = a.env AND b.root_job_id = a.root_job_id AND b.previous_job_id = a.job_id
      )
    ORDER BY a.created_at DESC, a.job_id DESC
    LIMIT 1
  ) t ON true
  WHERE c.kind = 'routing_weights'
    AND (
      c.last_failure_reason = 'routing_source_superseded'
      OR c.refused_source_id LIKE 'v2:%'
      OR (
        c.state = 'stopped'
        AND c.last_failure_reason IS NULL
        AND c.state_reason LIKE 'job % is dead%'
        AND (t.job_id IS NULL OR t.job_state IS DISTINCT FROM 'dead')
      )
      OR COALESCE(c.refused_source_id, '') LIKE '%;kind:%'
    );
  IF FOUND THEN
    RAISE EXCEPTION 'cannot reverse 000061: retained routing_weights stop or refusal state cannot be faithfully recovered by the legacy 000060 program';
  END IF;
END $$;

-- 4. Freeze current 000061 reader selections and compare in BOTH directions
--    against what the restored M51 view + ASC reader tiebreak would select.
--    Refuse reversal if ANY scope's selected job_id, root_job_id, order_key,
--    output_sha256, or NULL absence would change!
CREATE TEMP TABLE _pre_down_selections ON COMMIT DROP AS
SELECT
  h.env,
  h.zid,
  h.chain_key,
  v.root_job_id,
  h.published_job_id AS job_id,
  v.order_key,
  v.output_sha256
FROM public.math_routing_heads h
LEFT JOIN public.math_routing_weights v
  ON v.env = h.env AND v.zid = h.zid AND v.chain_key = h.chain_key;

DO $$
DECLARE
  v_mismatches integer;
BEGIN
  WITH all_scopes AS (
    SELECT DISTINCT env, zid, chain_key FROM _pre_down_selections
    UNION
    SELECT DISTINCT c.env, c.zid, c.chain_key
    FROM public.math_job_chains c
    WHERE c.kind = 'routing_weights'
  ),
  m51_winners AS (
    SELECT DISTINCT ON (r.env, r.zid, r.chain_key)
      r.env,
      r.zid,
      r.chain_key,
      r.root_job_id,
      r.job_id,
      r.order_key,
      r.output_sha256
    FROM public.math_job_results r
    JOIN public.math_job_chains c
      ON c.env = r.env AND c.root_job_id = r.root_job_id
    WHERE c.kind = 'routing_weights'
    ORDER BY
      r.env,
      r.zid,
      r.chain_key,
      (c.state = 'active') DESC,
      r.order_key DESC,
      r.job_id ASC
  )
  SELECT count(*) INTO v_mismatches
  FROM all_scopes s
  LEFT JOIN _pre_down_selections cur
    ON cur.env = s.env AND cur.zid = s.zid AND cur.chain_key = s.chain_key
  LEFT JOIN m51_winners leg
    ON leg.env = s.env AND leg.zid = s.zid AND leg.chain_key = s.chain_key
  WHERE cur.job_id IS DISTINCT FROM leg.job_id
     OR cur.root_job_id IS DISTINCT FROM leg.root_job_id
     OR cur.order_key IS DISTINCT FROM leg.order_key
     OR cur.output_sha256 IS DISTINCT FROM leg.output_sha256;

  IF v_mismatches > 0 THEN
    RAISE EXCEPTION 'cannot reverse 000061: restoring legacy math_routing_weights view would change the selected result for % routing scope(s)', v_mismatches;
  END IF;
END $$;

-- 5. Restore exact M51 public.math_routing_weights view & 7-arg pq_claim in place.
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
FROM public.math_job_results r
JOIN public.math_job_chains c
  ON c.env = r.env AND c.root_job_id = r.root_job_id
WHERE c.kind = 'routing_weights';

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

-- 6. Drop ONLY 000061's triggers, routines, pointer table, and source view
--    (NO CASCADE; zero alteration to public.math_main ACLs!).
DROP TRIGGER math_job_chains_routing_write_fence ON public.math_job_chains;
DROP TRIGGER math_job_admissions_routing_write_fence ON public.math_job_admissions;
DROP TRIGGER math_job_results_routing_write_fence ON public.math_job_results;
DROP FUNCTION public.routing_write_fence();

DROP FUNCTION public.routing_admit(
  text, integer, text, text, bigint, bigint, text, uuid, text, uuid, text, text,
  bigint, bigint, bigint, text, text, text, bigint, text, text,
  uuid, uuid, text, smallint, integer, text, text, jsonb
);
DROP FUNCTION public.routing_claim(
  text, smallint, uuid, uuid, integer, integer[], text[], bigint, text
);
DROP FUNCTION public.routing_settle(
  text, integer, text, bigint, bigint, text, text, uuid, uuid, text, text,
  text, bigint, bigint, uuid, text, boolean, uuid, uuid, bigint, text, text,
  text, text, text, boolean
);
DROP FUNCTION public.routing_publish(
  text, integer, text, uuid, uuid, uuid, bigint, bigint, bigint, text,
  text, text, bytea, text, jsonb, text
);

DROP TABLE public.math_routing_heads;

-- Re-verify restored legacy reader selection matches pre-down selections.
DO $$
DECLARE
  v_mismatches integer;
BEGIN
  WITH restored AS (
    SELECT DISTINCT ON (v.env, v.zid, v.chain_key)
      v.env, v.zid, v.chain_key, v.root_job_id, v.job_id, v.order_key, v.output_sha256
    FROM public.math_routing_weights v
    ORDER BY v.env, v.zid, v.chain_key, (v.chain_state = 'active') DESC, v.order_key DESC, v.job_id ASC
  )
  SELECT count(*) INTO v_mismatches
  FROM _pre_down_selections pre
  FULL OUTER JOIN restored r
    ON r.env = pre.env AND r.zid = pre.zid AND r.chain_key = pre.chain_key
  WHERE pre.job_id IS DISTINCT FROM r.job_id
     OR pre.root_job_id IS DISTINCT FROM r.root_job_id
     OR pre.order_key IS DISTINCT FROM r.order_key
     OR pre.output_sha256 IS DISTINCT FROM r.output_sha256;

  IF v_mismatches > 0 THEN
    RAISE EXCEPTION 'post-reversal verification failed on % scope(s)', v_mismatches;
  END IF;

  IF NOT pg_catalog.has_table_privilege('polis_routing_reader', 'public.math_routing_weights', 'SELECT') THEN
    RAISE EXCEPTION 'post-reversal verification failed: polis_routing_reader lost SELECT on math_routing_weights';
  END IF;
END $$;

RESET ROLE;

-- Drop plain metadata view as base/migration principal (removes its grant cleanly).
DROP VIEW public.math_routing_source;

-- 7. Remove exactly this migration row so normal polis-migrate reapply works once.
DO $$
DECLARE
  v_deleted integer;
BEGIN
  DELETE FROM public.migrations
  WHERE name = '000061_add_math_routing_heads.sql'
    AND checksum = '0bd6128e3b858db8e614a8718b1235658026ff2e6899fdfc2c49261f6816979d';
  GET DIAGNOSTICS v_deleted = ROW_COUNT;
  IF v_deleted <> 1 THEN
    RAISE EXCEPTION 'cannot reverse 000061: expected 1 deleted public.migrations row, got %', v_deleted;
  END IF;
END $$;

COMMIT;
