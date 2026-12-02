-- 000054_add_narrative_credentials.sql
--
-- Where a conversation owner's own model API key is kept, sealed, so that
-- Polis can run a narrative report with it. The owner's CLI seals the key on
-- the owner's machine to a public key whose private half only the narrative
-- worker's sealing service can use; Polis stores only that ciphertext. No
-- plaintext key, and nothing a key can be recovered from, is ever stored in
-- any column: the key exists in the clear only on the owner's machine and,
-- for one model call, in the narrative worker's memory. Nothing reads or
-- writes these tables until the narrative routes and the narrative worker
-- exist and are switched on.
--
--   narrative_credentials  NEW. One row per key:
--     credential_id        uuid, primary key: the id the CLI makes, which is
--                          also sealed inside the ciphertext, so a blob moved
--                          to another row fails when it is opened.
--     owner_uid            the account that submitted it; references
--                          users(uid) ON DELETE CASCADE: deleting an account
--                          deletes its keys in the same statement.
--     provider             a lowercase name ('anthropic' first). Its shape is
--                          checked here; which providers are allowed is checked
--                          by the application, so adding one needs no
--                          migration.
--     sealed               bytea, the ciphertext (1 to 8192 bytes; a
--                          KMS RSA_4096 seal is 512). NULL once revoked (a
--                          CHECK holds that), and required while active.
--     sealing_key_ref      which sealing key sealed it (for rotation).
--     hint                 at most four characters: the end of the key, as the
--                          providers' own consoles show it. The CHECK keeps
--                          any longer piece of a key out of this column.
--     status               a lowercase name ('active', 'dead',
--                          'paused_out_of_funds', 'revoked', ...). Its shape is
--                          checked here, not a list, so a new status needs no
--                          migration; the two states a CHECK fixes are
--                          'active' (holds ciphertext) and 'revoked' (holds
--                          none).
--     monthly_ceiling_cents  the owner's per-month ceiling for this key, in
--                          US cents, > 0 (an integer: exact, and every
--                          reader's types map it).
--     created_at, status_at  timestamptz.
--   narrative_credential_events  NEW. The history, append-only, holding no
--                          secret: event id, credential id (kept after the
--                          key's row is deleted; no foreign key, so the history
--                          outlives the key), the account (references
--                          users(uid) ON DELETE SET NULL: deleting an account
--                          keeps its history with no one named in it), the
--                          event and the actor (lowercase names, shape
--                          checked), the job and the provider's request id when
--                          there are any, and the time. No key, no ciphertext,
--                          no prompt or response text.
--   polis_narrative_worker  NEW role, NOLOGIN, for the narrative worker (the
--                          one program that may open a sealed key). An
--                          operator grants it to that worker's login.
--
-- Grants, and nothing else:
--   polis_narrative_api (000052, the narrative routes):
--     INSERT on narrative_credentials (every column): add a key.
--     UPDATE (status, status_at, sealed) of narrative_credentials: revoke a
--       key and set its ciphertext to NULL.
--     SELECT on every column of narrative_credentials except sealed: list keys.
--       The routes put ciphertext in and take it out; they never read it back.
--     INSERT on narrative_credential_events.
--   polis_narrative_worker:
--     USAGE on the public schema.
--     SELECT on narrative_credentials, sealed included: the only role that
--       reads the ciphertext.
--     UPDATE (status, status_at) of narrative_credentials: mark a key dead or
--       out of funds.
--     INSERT on narrative_credential_events.
--   No role may update or delete an event; no role but the tables' owner may
--   delete a key's row. No grant on votes, comments, participants,
--   conversations, users or any other table.
--
-- The database grants are defence in depth. What keeps the key closed is that
-- only the narrative worker's sealing service can open the ciphertext; a
-- database dump or backup holds ciphertext only.
--
-- Not changed: no existing table, column, index, constraint, function,
-- trigger, rule, view or row. The file creates no function, trigger or rule of
-- its own (the foreign keys add PostgreSQL's internal referential triggers on
-- users and on the new tables).
--
-- Compatibility: additive. No earlier release names the tables or the role.
--
-- Locks, all until COMMIT, milliseconds:
--   users  SHARE ROW EXCLUSIVE, from the two foreign keys, as in 000048.
--          While it is held, reads of users, inserts into participants and
--          writes to conversations, votes and comments go on; inserts and
--          updates of users (a new anonymous participant's account, a first
--          sign-in) wait for the commit (checked by test_000054.sh).
--   CREATE ROLE changes the cluster's role catalog only; the GRANTs change
--   catalog entries of the new tables and the schema only.
-- votes, comments, participants and conversations are not named.
-- lock_timeout is 200 ms, as in 000048 and for the same reason: while this
-- file waited for its lock on users, every new writer of users would queue
-- behind it, and a signed-in account's first request gives up on a lock after
-- 500 ms. With 200 ms, beside a transaction holding a conflicting lock on
-- users, this file gives up with nothing changed (no table, no role, no
-- history row), nobody waits longer than that, and the deploy is run again.
--
-- Way back: down/000054_drop_narrative_credentials.sql, run by hand as the
-- migrating login; it refuses while either table holds a row.
BEGIN;
SET LOCAL lock_timeout='200ms';
-- The role is created by the migrating login, which needs CREATEROLE only if
-- it does not exist yet (as 000051 and 000052 create theirs).
DO $$ BEGIN
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_narrative_worker')
 AND NOT (SELECT rolcreaterole OR rolsuper FROM pg_roles WHERE rolname=current_user) THEN
  RAISE EXCEPTION 'narrative credentials migration requires CREATEROLE to create polis_narrative_worker';
 END IF;
 -- A role this file creates is marked so, and only a role so marked is
 -- dropped by the down; a role that existed before is left in place.
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_narrative_worker') THEN
  CREATE ROLE polis_narrative_worker NOLOGIN;
  COMMENT ON ROLE polis_narrative_worker IS 'created by migration 000054_add_narrative_credentials';
 END IF;
END $$;
SET LOCAL search_path=pg_catalog,pg_temp;
-- The tables belong to the migrating login, which owns users (as 000048's
-- table does), so their foreign keys need no further privilege.
CREATE TABLE public.narrative_credentials(
 credential_id uuid PRIMARY KEY,
 owner_uid integer NOT NULL REFERENCES public.users(uid) ON DELETE CASCADE,
 provider text NOT NULL CHECK(provider ~ '^[a-z][a-z0-9_-]{0,62}$'),
 sealed bytea CHECK(octet_length(sealed) BETWEEN 1 AND 8192),
 sealing_key_ref text NOT NULL CHECK(length(sealing_key_ref) BETWEEN 1 AND 2048),
 hint text NOT NULL CHECK(char_length(hint) BETWEEN 1 AND 4),
 status text NOT NULL CHECK(status ~ '^[a-z][a-z0-9_]{0,62}$'),
 monthly_ceiling_cents integer NOT NULL CHECK(monthly_ceiling_cents > 0),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 status_at timestamptz NOT NULL DEFAULT clock_timestamp(),
 CHECK(status<>'revoked' OR sealed IS NULL),
 CHECK(status<>'active' OR sealed IS NOT NULL)
);
CREATE INDEX narrative_credentials_owner_uid_idx ON public.narrative_credentials(owner_uid);
CREATE TABLE public.narrative_credential_events(
 event_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
 credential_id uuid NOT NULL,
 uid integer REFERENCES public.users(uid) ON DELETE SET NULL,
 event text NOT NULL CHECK(event ~ '^[a-z][a-z0-9_]{0,62}$'),
 actor text NOT NULL CHECK(actor ~ '^[a-z][a-z0-9_]{0,62}$'),
 job_id uuid,
 provider_request_id text CHECK(length(provider_request_id) BETWEEN 1 AND 256),
 created_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX narrative_credential_events_credential_idx ON public.narrative_credential_events(credential_id,event_id);
CREATE INDEX narrative_credential_events_uid_idx ON public.narrative_credential_events(uid);
REVOKE ALL ON public.narrative_credentials,public.narrative_credential_events FROM PUBLIC;
GRANT INSERT ON public.narrative_credentials TO polis_narrative_api;
GRANT UPDATE(status,status_at,sealed) ON public.narrative_credentials TO polis_narrative_api;
GRANT SELECT(credential_id,owner_uid,provider,sealing_key_ref,hint,status,monthly_ceiling_cents,created_at,status_at)
 ON public.narrative_credentials TO polis_narrative_api;
GRANT INSERT ON public.narrative_credential_events TO polis_narrative_api;
GRANT USAGE ON SCHEMA public TO polis_narrative_worker;
GRANT SELECT ON public.narrative_credentials TO polis_narrative_worker;
GRANT UPDATE(status,status_at) ON public.narrative_credentials TO polis_narrative_worker;
GRANT INSERT ON public.narrative_credential_events TO polis_narrative_worker;
COMMIT;
