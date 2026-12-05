-- 000057_remove_topic_report_reader.sql
-- Manual reversal, serialized with the release runner advisory lock.
-- RESTRICT is implicit: unexpected grants/dependencies prevent dropping the
-- role and roll this transaction back. No DROP OWNED or credential changes.
-- Runner history is unchanged; remove this migration's receipt only after
-- a successful manual reversal, before applying it again.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
DO $$ BEGIN
 IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='polis_topic_report_reader'),'pg_authid')
  IS DISTINCT FROM 'created by migration 000057_add_topic_report_reader' THEN
  RAISE EXCEPTION 'topic report reader role is not owned by this migration';
 END IF;
END $$;
REVOKE SELECT(zid,topic,strict_moderation) ON public.conversations FROM polis_topic_report_reader;
REVOKE SELECT(zid,tid,txt,active,velocity,mod) ON public.comments FROM polis_topic_report_reader;
REVOKE SELECT(zid,pid,tid,vote,created,high_priority) ON public.votes FROM polis_topic_report_reader;
REVOKE SELECT(zid,math_env,math_tick,data) ON public.math_main,public.math_bidtopid FROM polis_topic_report_reader;
REVOKE USAGE ON SCHEMA public FROM polis_topic_report_reader;
DROP ROLE polis_topic_report_reader;
COMMIT;
