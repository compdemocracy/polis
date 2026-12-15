-- 000061_remove_math_routing_latest.sql
-- Manual reversal. Run as the migrating login under the runner advisory lock.
-- Stop any scores-worker and latest-reader process first. Other grants or
-- database dependencies prevent DROP ROLE and roll back the reversal.
-- Runner history is unchanged; remove this migration's receipt from
-- public.migrations only after a successful reversal, before applying again.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
DO $$
BEGIN
 IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='polis_routing_latest_reader'),'pg_authid')
  IS DISTINCT FROM 'created by migration 000061_add_math_routing_latest' THEN
  RAISE EXCEPTION 'polis_routing_latest_reader is not owned by this migration';
 END IF;
END $$;
SET LOCAL ROLE polis_queue_owner;
DROP VIEW public.math_routing_weights_latest;
DROP TABLE public.math_routing_latest;
RESET ROLE;
REVOKE USAGE ON SCHEMA public FROM polis_routing_latest_reader;
DROP ROLE polis_routing_latest_reader;
COMMIT;
