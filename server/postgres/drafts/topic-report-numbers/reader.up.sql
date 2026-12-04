-- DRAFT ONLY. OUT OF THE RELEASE MIGRATION QUEUE. Requires owner approval.
-- A NOLOGIN, read-only role for the snapshot connection, never the queue
-- connection. No membership, password or login is provisioned here.
-- Reads include participant ids (needed for group counts) and comment text.
-- GRANT changes catalog ACLs; no participation rows or table structure change.
-- Refuses a pre-existing role rather than changing privileges it did not own.
BEGIN;
SET LOCAL lock_timeout='200ms';
CREATE ROLE polis_topic_report_reader NOLOGIN;
GRANT USAGE ON SCHEMA public TO polis_topic_report_reader;
GRANT SELECT(zid,topic,strict_moderation) ON public.conversations TO polis_topic_report_reader;
GRANT SELECT(zid,tid,txt,active,velocity,mod) ON public.comments TO polis_topic_report_reader;
GRANT SELECT(zid,pid,tid,vote,created,high_priority) ON public.votes TO polis_topic_report_reader;
GRANT SELECT(zid,math_env,math_tick,data) ON public.math_main,public.math_bidtopid TO polis_topic_report_reader;
COMMIT;
