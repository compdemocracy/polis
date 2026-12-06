-- Lease and recover only derived jobs matching the caller's operation list.
-- Function DDL only. The claim locks one eligible queue row until commit.
-- Recovery uses the existing skip-locked transition, one bounded page per transaction.
BEGIN;
SET LOCAL lock_timeout = '200ms';
SET LOCAL ROLE polis_queue_owner;

CREATE FUNCTION public.pq_claim_derived_by_operation(
  p_env text, p_priority smallint, p_owner uuid, p_attempt uuid, p_lease_seconds integer,
  p_operations text[]
) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE j public.polis_queue_jobs;
BEGIN
  IF p_operations IS NULL OR cardinality(p_operations) NOT BETWEEN 1 AND 16 THEN
    RAISE EXCEPTION 'invalid derived operation list';
  END IF;
  IF p_owner IS NULL OR p_attempt IS NULL OR p_lease_seconds IS NULL
     OR p_lease_seconds NOT BETWEEN 10 AND 900 THEN
    RAISE EXCEPTION 'invalid claim';
  END IF;
  WITH candidate AS (
    SELECT q.env, q.job_id
    FROM public.polis_queue_jobs q
    JOIN public.delphi_jobs d ON d.env = q.env AND d.job_id = q.job_id
    WHERE q.env = p_env AND q.priority = p_priority
      AND q.worker_class = 'derived' AND q.stage = 'delphi_derived'
      AND d.config_effective #>> '{derived,operation}' = ANY(p_operations)
      AND q.state IN ('queued', 'retry_wait') AND q.eligible_at <= statement_timestamp()
      AND q.attempt_count - q.parked_attempt_count < q.max_attempts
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
    FOR UPDATE OF q SKIP LOCKED LIMIT 1
  )
  UPDATE public.polis_queue_jobs q
  SET state = 'running', owner_id = p_owner, attempt_id = p_attempt,
      locked_until = clock_timestamp() + make_interval(secs => p_lease_seconds),
      lease_epoch = q.lease_epoch + 1, version = q.version + 1,
      mgmt_version = q.mgmt_version + 1, attempt_count = q.attempt_count + 1,
      updated_at = clock_timestamp()
  FROM candidate c WHERE q.env = c.env AND q.job_id = c.job_id
  RETURNING q.* INTO j;
  IF NOT FOUND THEN
    RETURN jsonb_build_object('schema_version', 'polis-queue/2', 'outcome', 'none');
  END IF;
  INSERT INTO public.polis_queue_attempts(env, attempt_id, job_id, owner_id, lease_epoch, outcome)
    VALUES (j.env, j.attempt_id, j.job_id, j.owner_id, j.lease_epoch, 'running');
  RETURN public.pq_result('owned', j);
END $$;

CREATE FUNCTION public.pq_reap_derived_by_operation(p_env text, p_after_job uuid, p_limit integer, p_operations text[])
RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE id uuid; reply jsonb; last_id uuid; scanned integer = 0; results jsonb = '[]'::jsonb;
BEGIN
  IF p_operations IS NULL OR cardinality(p_operations) NOT BETWEEN 1 AND 16 THEN
    RAISE EXCEPTION 'invalid derived operation list';
  END IF;
  IF p_limit IS NULL OR p_limit NOT BETWEEN 1 AND 100 THEN
    RAISE EXCEPTION 'invalid reap bound';
  END IF;
  FOR id IN
    SELECT q.job_id FROM public.polis_queue_jobs q
    JOIN public.delphi_jobs d ON d.env = q.env AND d.job_id = q.job_id
    WHERE q.env = p_env AND q.worker_class = 'derived' AND q.stage = 'delphi_derived'
      AND d.config_effective #>> '{derived,operation}' = ANY(p_operations)
      AND (p_after_job IS NULL OR q.job_id > p_after_job)
      AND ((q.state = 'running' AND q.locked_until <= statement_timestamp())
        OR (q.state = 'parked' AND q.eligible_at <= statement_timestamp())
        OR (q.state IN ('queued', 'retry_wait') AND q.attempt_count - q.parked_attempt_count >= q.max_attempts))
    ORDER BY q.job_id LIMIT p_limit
  LOOP
    last_id = id;
    scanned = scanned + 1;
    reply = public.pq_reap_one(p_env, id);
    IF reply IS NOT NULL THEN results = results || jsonb_build_array(reply); END IF;
  END LOOP;
  RETURN jsonb_build_object('schema_version', 'polis-queue/2', 'outcome', 'reap_page',
    'next_after_job_id', CASE WHEN scanned = p_limit THEN last_id END, 'transitions', results);
END $$;

REVOKE ALL ON FUNCTION public.pq_claim_derived_by_operation(text,smallint,uuid,uuid,integer,text[]),
  public.pq_reap_derived_by_operation(text,uuid,integer,text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.pq_claim_derived_by_operation(text,smallint,uuid,uuid,integer,text[]),
  public.pq_reap_derived_by_operation(text,uuid,integer,text[]) TO polis_queue_executor;
COMMIT;
