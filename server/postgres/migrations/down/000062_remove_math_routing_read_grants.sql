-- Manual down after stopping the paired scores reader.
-- Column REVOKE changes only catalog permissions.
BEGIN;
SET LOCAL lock_timeout = '200ms';
SET LOCAL statement_timeout = '5min';
SET LOCAL transaction_timeout = '5min';
REVOKE SELECT(zid,tid,active,mod,velocity,is_meta) ON public.comments FROM polis_math_worker;
REVOKE SELECT(zid,strict_moderation) ON public.conversations FROM polis_math_worker;
COMMIT;
