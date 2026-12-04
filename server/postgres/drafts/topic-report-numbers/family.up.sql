-- DRAFT ONLY. OUT OF THE RELEASE MIGRATION QUEUE. Requires owner approval.
-- Adds one result-catalog row, no table or participation-path change.
-- ROW EXCLUSIVE on the catalog until COMMIT; readers and normal inserts do
-- not wait on it. A conflicting schema lock makes this draft give up.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
INSERT INTO public.delphi_result_catalog VALUES
 ('Delphi_TopicReport','[["conversation_id", "S"], ["part", "S"]]'::jsonb);
COMMIT;
