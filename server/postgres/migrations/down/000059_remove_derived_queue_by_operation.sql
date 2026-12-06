-- Stop consumers of these entry points before manual reversal.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
SET LOCAL ROLE polis_queue_owner;
DROP FUNCTION public.pq_claim_derived_by_operation(text,smallint,uuid,uuid,integer,text[]);
DROP FUNCTION public.pq_reap_derived_by_operation(text,uuid,integer,text[]);
COMMIT;
