-- down/000053_drop_delphi_narrative_imports.sql
--
-- Reverses 000053_create_delphi_narrative_imports.sql: drops the table it created, with its grants. Never run
-- automatically. It refuses while any row is stored, so no import record or
-- submitted document is lost by accident; to drop them too, delete the rows
-- first, deliberately, in their own statement. Nothing else depends on the
-- table. Switch the narrative import route off first.
--
-- Run it as the migrating login (the table belongs to polis_queue_owner, and
-- that login may SET ROLE to it):
--
--   psql -v ON_ERROR_STOP=1 "$MIGRATING_LOGIN_DATABASE_URL" -f server/postgres/migrations/down/000053_drop_delphi_narrative_imports.sql
--
-- Locks. Dropping the table removes its foreign key to public.delphi_jobs,
-- which locks delphi_jobs until COMMIT (as dropping 000048's foreign keys
-- locks users); Delphi queue admissions and job status reads and writes wait
-- for those milliseconds. votes, comments, participants, conversations and
-- users are not touched. lock_timeout 200 ms, as in the up: on a conflicting
-- lock it fails with nothing changed and is run again.
--
-- Runner history is not edited here; the operator removes the 000053 history
-- row in the same sitting, after this succeeds.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
SET LOCAL search_path=pg_catalog,pg_temp;
LOCK TABLE public.delphi_narrative_imports IN ACCESS EXCLUSIVE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM public.delphi_narrative_imports) THEN
  RAISE EXCEPTION 'delphi_narrative_imports has rows; delete them deliberately first';
 END IF;
END $$;
DROP TABLE public.delphi_narrative_imports;
COMMIT;
