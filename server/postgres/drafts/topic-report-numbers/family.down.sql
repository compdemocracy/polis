-- DRAFT ONLY. OUT OF THE RELEASE MIGRATION QUEUE. Manual reversal.
-- Refuses while immutable results use the family; never deletes a result.
BEGIN;
SET LOCAL lock_timeout='200ms';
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
