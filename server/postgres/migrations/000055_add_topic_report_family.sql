-- 000055_add_topic_report_family.sql
-- Applied under the migration runner advisory lock; manual down only.
-- Adds one result-catalog row, no table or participation-path change.
-- ROW EXCLUSIVE on the catalog until COMMIT; readers and normal inserts do
-- not wait on it. Each lock wait is bounded at 200 ms; the runner bounds
-- statements and the transaction at five minutes. No participation table
-- is locked. A conflicting schema lock makes this migration give up.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
INSERT INTO public.delphi_result_catalog VALUES
 ('Delphi_TopicReport','[["conversation_id", "S"], ["part", "S"]]'::jsonb);
COMMIT;
