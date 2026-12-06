-- 000058_remove_blocs_inputs.sql
-- Manual reversal, serialized with the release runner advisory lock.
-- Refuses while a report job needs its input. No input or job is deleted.
-- Runner history is unchanged; remove this migration's receipt only after
-- a successful manual reversal, before applying it again.
BEGIN;
SET LOCAL lock_timeout='200ms';
SET LOCAL statement_timeout='5min';
SET LOCAL transaction_timeout='5min';
SELECT pg_advisory_xact_lock(5795970445610936679);
SET LOCAL ROLE polis_queue_owner;
-- Serialize against admission before checking for references.
LOCK TABLE public.delphi_jobs IN SHARE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT FROM public.delphi_jobs WHERE config_effective#>>'{derived,operation}'='blocs_numbers') THEN
  RAISE EXCEPTION 'blocs jobs still refer to stored inputs';
 END IF;
END $$;
LOCK TABLE public.delphi_result_families IN SHARE MODE;
DO $$ BEGIN
 IF EXISTS(SELECT FROM public.delphi_result_families WHERE family='Delphi_Blocs') THEN
  RAISE EXCEPTION 'stored results still use Delphi_Blocs';
 END IF;
 DELETE FROM public.delphi_result_catalog WHERE family='Delphi_Blocs'
  AND key_spec='[["conversation_id", "S"], ["part", "S"]]'::jsonb;
 IF NOT FOUND THEN RAISE EXCEPTION 'blocs catalog row differs or is absent'; END IF;
END $$;
DROP FUNCTION public.pd_blocs_metadata(text,uuid);
DROP TRIGGER blocs_keep_atom ON public.math_job_inputs;
DROP FUNCTION public.pd_blocs_keep_atom();
DROP FUNCTION public.pd_blocs_atom(text,uuid);
DROP FUNCTION public.pd_blocs_admit(text,text,uuid,integer,jsonb,text,text);
COMMIT;
