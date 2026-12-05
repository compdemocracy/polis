-- 000057_add_topic_report_reader.sql
-- Applied under the migration runner advisory lock; manual down only.
-- A NOLOGIN, read-only role for the snapshot connection, never the queue
-- connection. No membership, password or login is provisioned here.
-- Reads include participant ids (needed for group counts) and comment text.
-- GRANT changes catalog ACLs; no public table lock is held to COMMIT
-- (verified on PostgreSQL 17). Participation reads and writes continue.
-- Each lock wait is bounded at 200 ms; the runner bounds statements and
-- the transaction at five minutes. No participation row or structure changes.
-- Reuses only a role created by this migration in another database.
-- Refuses an unrelated or elevated role without changing its privileges.
BEGIN;
SET LOCAL lock_timeout='200ms';
DO $$ BEGIN
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_topic_report_reader') THEN
  CREATE ROLE polis_topic_report_reader NOLOGIN;
  COMMENT ON ROLE polis_topic_report_reader IS 'created by migration 000057_add_topic_report_reader';
 ELSIF EXISTS(SELECT FROM pg_roles WHERE rolname='polis_topic_report_reader'
  AND (rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole OR rolreplication OR rolbypassrls
   OR shobj_description(oid,'pg_authid') IS DISTINCT FROM 'created by migration 000057_add_topic_report_reader'))
  OR EXISTS(SELECT FROM pg_auth_members WHERE member='polis_topic_report_reader'::regrole) THEN
  RAISE EXCEPTION 'topic report reader role is not the migration-owned read-only role';
 END IF;
END $$;
GRANT USAGE ON SCHEMA public TO polis_topic_report_reader;
GRANT SELECT(zid,topic,strict_moderation) ON public.conversations TO polis_topic_report_reader;
GRANT SELECT(zid,tid,txt,active,velocity,mod) ON public.comments TO polis_topic_report_reader;
GRANT SELECT(zid,pid,tid,vote,created,high_priority) ON public.votes TO polis_topic_report_reader;
GRANT SELECT(zid,math_env,math_tick,data) ON public.math_main,public.math_bidtopid TO polis_topic_report_reader;
COMMIT;
