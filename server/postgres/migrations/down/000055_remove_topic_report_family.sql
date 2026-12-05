-- 000055_remove_topic_report_family.sql
-- Manual reversal, serialized with the release runner advisory lock.
-- Refuses while immutable results use the family; never deletes a result.
-- Runner history is unchanged; remove this migration's receipt only after
-- a successful manual reversal, before applying it again.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
SET LOCAL ROLE polis_queue_owner;
LOCK TABLE public.delphi_result_families IN SHARE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT FROM public.delphi_result_families WHERE family='Delphi_TopicReport') THEN
  RAISE EXCEPTION 'stored results still use Delphi_TopicReport';
 END IF;
 DELETE FROM public.delphi_result_catalog WHERE family='Delphi_TopicReport'
  AND key_spec='[["conversation_id", "S"], ["part", "S"]]'::jsonb;
 IF NOT FOUND THEN RAISE EXCEPTION 'topic report catalog row differs or is absent'; END IF;
END $$;
COMMIT;
