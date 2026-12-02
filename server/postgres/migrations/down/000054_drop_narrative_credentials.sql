-- down/000054_drop_narrative_credentials.sql
--
-- Reverses 000054_add_narrative_credentials.sql. Never run automatically.
--
-- Run it as the migrating login: the login the deploy applied 000054 with
-- (the tables' owner). From any other login the DROP TABLEs fail and the whole
-- file rolls back, changing nothing.
--
--   psql -v ON_ERROR_STOP=1 "$MIGRATING_LOGIN_DATABASE_URL" -f server/postgres/migrations/down/000054_drop_narrative_credentials.sql
--
-- Refuses, changing nothing, while either table holds a row: a stored sealed
-- key or an event is never dropped by a reversal. Both tables are locked
-- first, so a key or an event being added either commits before the check
-- (and the check sees it) or waits and then fails on the missing table.
-- Then drops both tables (their grants go with them) and polis_narrative_worker
-- if the up created it (it marks the role it creates); a role that existed
-- before the up is kept, with the up's schema grant revoked.
--
-- Locks: ACCESS EXCLUSIVE on both new tables, and on users from dropping the
-- two foreign keys, until COMMIT (milliseconds; reads and writes of users wait
-- for it, as in the down of 000048). votes, comments, participants and
-- conversations are not touched. lock_timeout 200 ms, as in the up.
--
-- Runner history is not edited here; the operator removes the 000054 history
-- row in the same sitting, after this succeeds.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL search_path=pg_catalog,pg_temp;
LOCK TABLE public.narrative_credentials,public.narrative_credential_events IN ACCESS EXCLUSIVE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM public.narrative_credentials) THEN
  RAISE EXCEPTION 'narrative_credentials holds a key; a stored key is never dropped by a reversal';
 END IF;
 IF EXISTS(SELECT 1 FROM public.narrative_credential_events) THEN
  RAISE EXCEPTION 'narrative_credential_events holds an event; the history is never dropped by a reversal';
 END IF;
END $$;
DROP TABLE public.narrative_credential_events;
DROP TABLE public.narrative_credentials;
REVOKE USAGE ON SCHEMA public FROM polis_narrative_worker;
DO $$ BEGIN
 IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='polis_narrative_worker'),'pg_authid')
  ='created by migration 000054_add_narrative_credentials' THEN
  DROP ROLE polis_narrative_worker;
 END IF;
END $$;
COMMIT;
