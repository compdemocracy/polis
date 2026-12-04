-- DRAFT ONLY. OUT OF THE RELEASE MIGRATION QUEUE. Manual reversal.
-- RESTRICT is implicit: unexpected grants/dependencies prevent dropping the
-- role and roll this transaction back. No DROP OWNED or credential changes.
BEGIN;
SET LOCAL lock_timeout='200ms';
REVOKE SELECT(zid,topic,strict_moderation) ON public.conversations FROM polis_topic_report_reader;
REVOKE SELECT(zid,tid,txt,active,velocity,mod) ON public.comments FROM polis_topic_report_reader;
REVOKE SELECT(zid,pid,tid,vote,created,high_priority) ON public.votes FROM polis_topic_report_reader;
REVOKE SELECT(zid,math_env,math_tick,data) ON public.math_main,public.math_bidtopid FROM polis_topic_report_reader;
REVOKE USAGE ON SCHEMA public FROM polis_topic_report_reader;
DROP ROLE polis_topic_report_reader;
COMMIT;
