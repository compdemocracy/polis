-- 000053_create_delphi_narrative_imports.sql
--
-- One new private table: a record of each narrative imported through the
-- Rust API's import route (a narrative written by the user's own model), one
-- row per import. Nothing reads or writes it until that route is switched on.
--
--   delphi_narrative_imports  NEW, owned by polis_queue_owner as every
--                      Delphi job table is.
--     env, job_id      the derived job the import admitted (pd_derived_admit,
--                      000050): unique, and a foreign key to that job in
--                      delphi_jobs, so a row always names a real job of the
--                      same env. Deleting the job deletes its row.
--     import_key       the import's key: the SHA-256 (64 lowercase hex) of
--                      the import specification's canonical identity (the
--                      pack, env, section, model and document). Unique: one
--                      import, one row.
--     uid              the account that imported it (a positive users.uid).
--                      Private: the specification, which the run-record read
--                      gives to a conversation's moderators, never holds it.
--     document         the document the import submitted, as text, at most
--                      1 MiB (1,048,576 bytes), the bound the route puts on an
--                      import body. The narrative job's check step reads it
--                      from here before it writes the public copy to the
--                      existing narrative family (Delphi_NarrativeReports)
--                      when the job seals.
--     imported_at      when, set by the database (clock_timestamp()).
--
-- Grants: polis_narrative_api (000052) may SELECT every column and INSERT
-- every column but imported_at; no UPDATE, DELETE or TRUNCATE. No other role
-- and not PUBLIC. No Delphi worker role may read it yet.
--
-- uid is not a foreign key to users: that key would take SHARE ROW EXCLUSIVE
-- on users at this deploy, so a new anonymous participant's account would
-- wait for it, and the queue's owner holds no REFERENCES grant on users (one
-- would be a new grant on that table). The route takes uid from the caller's
-- verified sign-in.
--
-- This file creates no function, trigger, rule or view of its own (the
-- foreign key adds PostgreSQL's internal referential triggers) and changes no
-- existing table, column, index, constraint, function or grant.
--
-- Compatibility: additive. No earlier release names the table.
--
-- Locks, all until COMMIT, milliseconds:
--   delphi_narrative_imports  ACCESS EXCLUSIVE from CREATE TABLE; the table
--                     is new, so nobody can wait on it.
--   delphi_jobs       SHARE ROW EXCLUSIVE from the foreign key (as the
--                     foreign keys of 000051's tables take it). Reads of
--                     delphi_jobs go on; Delphi queue admissions and job
--                     status writes wait. delphi_jobs is not on the vote,
--                     comment or next-comment path.
-- votes, comments, participants, conversations and users are not named and
-- not locked (checked by test_000053.sh: while this file's transaction is
-- held open, writes to all five take their locks NOWAIT). Later, an insert
-- here takes a key-share lock on its one delphi_jobs row, which does not
-- conflict with the job's status updates.
-- lock_timeout is 200 ms, as in 000048 and 000052: if anything holds a
-- conflicting lock on delphi_jobs, this file gives up with nothing changed
-- (no table, no history row), nobody queues behind it for longer than that,
-- and the deploy is run again.
--
-- Way back: down/000053_drop_delphi_narrative_imports.sql, run by hand; it refuses while any row is stored.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
SET LOCAL search_path=pg_catalog,pg_temp;
CREATE TABLE public.delphi_narrative_imports(
 env text NOT NULL CHECK(env<>''),
 job_id uuid PRIMARY KEY,
 import_key text NOT NULL UNIQUE CHECK(import_key ~ '^[0-9a-f]{64}$'),
 uid integer NOT NULL CHECK(uid>0),
 document text NOT NULL CHECK(octet_length(document) BETWEEN 1 AND 1048576),
 imported_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 FOREIGN KEY(env,job_id) REFERENCES public.delphi_jobs(env,job_id) ON DELETE CASCADE
);
REVOKE ALL ON public.delphi_narrative_imports FROM PUBLIC;
GRANT SELECT,INSERT(env,job_id,import_key,uid,document) ON public.delphi_narrative_imports TO polis_narrative_api;
COMMIT;
