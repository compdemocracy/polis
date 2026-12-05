-- 000056_remove_topic_report_inputs.sql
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
 IF EXISTS(SELECT FROM public.delphi_jobs WHERE config_effective#>>'{derived,operation}'='topic_report_numbers') THEN
  RAISE EXCEPTION 'topic report jobs still refer to stored inputs';
 END IF;
END $$;
DROP TRIGGER topic_report_keep_atom ON public.math_job_inputs;
DROP FUNCTION public.pd_topic_report_keep_atom();
DROP FUNCTION public.pd_topic_report_atom(text,uuid);
DROP FUNCTION public.pd_topic_report_admit(text,text,uuid,integer,jsonb,text,text);
COMMIT;
