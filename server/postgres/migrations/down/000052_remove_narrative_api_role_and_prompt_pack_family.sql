-- down/000052_remove_narrative_api_role_and_prompt_pack_family.sql
--
-- Reverses 000052_add_narrative_api_role_and_prompt_pack_family.sql. Never run automatically.
--
-- Run it as the migrating login: the login the deploy applied 000052 with.
-- A REVOKE removes only the grants made by the login that runs it (or by the
-- object's owner), so from any other login the REVOKEs below only warn, the
-- DROP ROLE then fails on the grants left behind, and the whole file rolls
-- back, changing nothing.
--
--   psql -v ON_ERROR_STOP=1 "$MIGRATING_LOGIN_DATABASE_URL" -f server/postgres/migrations/down/000052_remove_narrative_api_role_and_prompt_pack_family.sql
--
-- Refuses, changing nothing, while any result batch holds the
-- Delphi_NarrativePromptPack family (stored results are immutable, so a pack
-- that was stored keeps the family), or when the catalog row is not the one
-- 000052 inserted. The family table is held first, so a family insert still
-- in flight either commits before the check (and the check sees it) or waits
-- and then fails on the missing row. Then revokes every grant the up made and
-- drops polis_narrative_api if the up created it (it marks the role it
-- creates); a role that existed before the up is kept, with the up's grants
-- revoked. Dropping the role also ends any login's membership in it, so a
-- login made for the narrative routes can no longer use these grants.
--
-- Locks: SHARE on delphi_result_families (result writers wait for these
-- milliseconds; reads go on) and ROW EXCLUSIVE on delphi_result_catalog, until
-- COMMIT; the REVOKEs change catalog entries only. votes, comments,
-- participants and conversations rows are not touched. lock_timeout 200 ms,
-- as in the up.
--
-- Runner history is not edited here; the operator removes the 000052 history
-- row in the same sitting, after this succeeds.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL ROLE polis_queue_owner;
SET LOCAL search_path=pg_catalog,pg_temp;
LOCK TABLE public.delphi_result_families IN SHARE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM public.delphi_result_families WHERE family='Delphi_NarrativePromptPack') THEN
  RAISE EXCEPTION 'a result batch holds Delphi_NarrativePromptPack; stored results are immutable';
 END IF;
END $$;
DO $$ DECLARE n integer; BEGIN
 DELETE FROM public.delphi_result_catalog WHERE family='Delphi_NarrativePromptPack'
  AND key_spec='[["conversation_id", "S"], ["section", "S"]]'::jsonb;
 GET DIAGNOSTICS n=ROW_COUNT;
 IF n<>1 THEN RAISE EXCEPTION 'Delphi_NarrativePromptPack is not the row 000052 inserted'; END IF;
END $$;
REVOKE EXECUTE ON FUNCTION public.pd_derived_admit(text,text,uuid,integer,jsonb,text) FROM polis_narrative_api;
-- PENDING RULING (pd_result_page read grant): this line follows the up's grant.
REVOKE EXECUTE ON FUNCTION public.pd_result_page(text,integer[],text,text,jsonb,jsonb,text,jsonb,boolean,integer) FROM polis_narrative_api;
REVOKE SELECT(env,job_id,zid,status,output_manifest_digest) ON public.delphi_jobs FROM polis_narrative_api;
RESET ROLE;
REVOKE USAGE ON SCHEMA public FROM polis_narrative_api;
REVOKE SELECT(zid,owner) ON public.conversations FROM polis_narrative_api;
REVOKE SELECT(uid) ON public.delphi_entitlements FROM polis_narrative_api;
DO $$ BEGIN
 IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='polis_narrative_api'),'pg_authid')
  ='created by migration 000052_add_narrative_api_role_and_prompt_pack_family' THEN
  DROP ROLE polis_narrative_api;
 END IF;
END $$;
COMMIT;
