-- 000052_add_narrative_api_role_and_prompt_pack_family.sql
--
-- A database role of its own for the two narrative routes of the Rust API
-- (the export of a prompt pack and the import of a narrative written by the
-- user's own model), and one result family for the prompt pack. Nothing
-- reads or writes either until those routes and the pack step exist and are
-- switched on.
--
--   polis_narrative_api  NEW role, NOLOGIN. The routes never use the Rust
--                      API's shared login, which also serves the vote and
--                      comment shadows: a narrative import may start a job,
--                      and that power stays with this role alone. Its grants,
--                      and nothing else:
--                        EXECUTE pd_derived_admit (000050), its only write:
--                          a narrative or a pack is a derived job, admitted
--                          under the lock and checks that function already
--                          owns.
--                        SELECT (env, job_id, zid, status,
--                          output_manifest_digest) of delphi_jobs: the pack
--                          job's status and the digest of its sealed output,
--                          addressed by job id and checked against its
--                          conversation. Not its configuration, cost, error
--                          or any other column. The grant spans every job of
--                          every conversation (their ids, conversations and
--                          statuses can be listed); the digest is a SHA-256
--                          of a sealed manifest line and shows no content.
--                        SELECT (zid, owner) of conversations: who owns the
--                          conversation, by its primary key. No other column.
--                        SELECT (uid) of delphi_entitlements (000048):
--                          whether the caller has a Polis 2 permission row.
--                          Not who granted it, when, or its source.
--                        EXECUTE pd_result_page (000031): the existing paged
--                          read of served results, through which the routes
--                          read a pack and a narrative by its job's scope.
--                          PENDING RULING (pd_result_page read grant): the
--                          function takes the family, the conversations and
--                          the scope as arguments, so this grant reads every
--                          served family of every conversation, not only the
--                          narrative and prompt pack families. Whether it is
--                          kept, replaced by a wrapper limited to those two
--                          families, or dropped until the routes need it, is
--                          not decided; test_000052.sh marks the checks that
--                          change with the same words.
--                      No grant on votes, comments, participants, users or
--                      any other table; no write except through
--                      pd_derived_admit. The login that uses the role (its
--                      password, its connection string and the deploy that
--                      passes it to the API) is made by an operator, outside
--                      this file.
--   Delphi_NarrativePromptPack  NEW row in delphi_result_catalog (000028),
--                      keyed (conversation_id S, section S): a pack is the
--                      exact instructions, comments and vote counts handed to
--                      a model for one section, kept as the output of its own
--                      derived job. It cannot share an existing family: a
--                      derived job's batch is served under its own scope
--                      (pd_writer_publish), and a reader with no configured
--                      scope reads every scope of a family (pd_result_page
--                      with a NULL scope), so a pack stored in the narrative
--                      family would be read as a narrative.
--
-- Not changed, and why. A derived job may already write the existing
-- narrative family (Delphi_NarrativeReports, 000028): pd_result_put_family
-- accepts any family in the catalog and is fenced by owner, attempt, epoch
-- and lease only, with no list of families per stage, so imported narratives
-- need no grant and no row here. No table, column, index, constraint,
-- function, trigger or view changes; every existing catalog row and stored
-- result stays as it is.
--
-- Compatibility: additive. No earlier release names the role or the family.
--
-- Locks, all until COMMIT, milliseconds:
--   delphi_result_catalog  ROW EXCLUSIVE from the INSERT, as in 000049; it
--                     conflicts only with SHARE and stronger, which no reader
--                     or writer of the table takes.
--   conversations, delphi_jobs, delphi_entitlements, and the two functions:
--                     the GRANTs change catalog entries only (their access
--                     lists), no row of the tables; reads and writes of them
--                     go on (checked by test_000052.sh: while this file's
--                     transaction is held open, vote, comment, participant and
--                     conversation writes take their locks NOWAIT).
--   CREATE ROLE changes the cluster's role catalog only.
-- votes, comments and participants are not named. lock_timeout is 200 ms, as
-- in 000048 and 000049: if anything ever holds a conflicting lock, this file
-- gives up with nothing changed (no role, no row, no history row), nobody
-- queues behind it for longer than that, and the deploy is run again.
--
-- Way back: down/000052_remove_narrative_api_role_and_prompt_pack_family.sql, run by hand; it refuses while any result batch
-- holds the pack family.
BEGIN;
SET LOCAL lock_timeout='200ms';
-- The role is created by the migrating login, which needs CREATEROLE only if
-- it does not exist yet (as 000051 creates its roles).
DO $$ BEGIN
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_narrative_api')
 AND NOT (SELECT rolcreaterole OR rolsuper FROM pg_roles WHERE rolname=current_user) THEN
  RAISE EXCEPTION 'narrative role migration requires CREATEROLE to create polis_narrative_api';
 END IF;
 -- A role this file creates is marked so, and only a role so marked is
 -- dropped by the down; a role that existed before is left in place.
 IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='polis_narrative_api') THEN
  CREATE ROLE polis_narrative_api NOLOGIN;
  COMMENT ON ROLE polis_narrative_api IS 'created by migration 000052_add_narrative_api_role_and_prompt_pack_family';
 END IF;
END $$;
SET LOCAL ROLE polis_queue_owner;
SET LOCAL search_path=pg_catalog,pg_temp;
INSERT INTO public.delphi_result_catalog VALUES('Delphi_NarrativePromptPack','[["conversation_id", "S"], ["section", "S"]]'::jsonb);
GRANT EXECUTE ON FUNCTION public.pd_derived_admit(text,text,uuid,integer,jsonb,text) TO polis_narrative_api;
-- PENDING RULING (pd_result_page read grant): see the header.
GRANT EXECUTE ON FUNCTION public.pd_result_page(text,integer[],text,text,jsonb,jsonb,text,jsonb,boolean,integer) TO polis_narrative_api;
GRANT SELECT(env,job_id,zid,status,output_manifest_digest) ON public.delphi_jobs TO polis_narrative_api;
-- The tables below belong to the migrating login, not to the queue's owner.
RESET ROLE;
GRANT USAGE ON SCHEMA public TO polis_narrative_api;
GRANT SELECT(zid,owner) ON public.conversations TO polis_narrative_api;
GRANT SELECT(uid) ON public.delphi_entitlements TO polis_narrative_api;
COMMIT;
