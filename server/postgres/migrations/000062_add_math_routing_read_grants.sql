-- 000062_add_math_routing_read_grants.sql
-- Applied under the migration runner advisory lock. Manual down only.
-- Column GRANT takes ROW EXCLUSIVE on pg_class and pg_attribute.
-- No public relation lock is held to COMMIT. Participation reads and
-- writes continue. The runner bounds lock waits at 5 s and statements
-- and the transaction at 5 min. Here each lock wait is limited to 200 ms.
BEGIN;
SET LOCAL lock_timeout = '200ms';
GRANT SELECT(zid,tid,active,mod,velocity,is_meta) ON public.comments TO polis_math_worker;
GRANT SELECT(zid,strict_moderation) ON public.conversations TO polis_math_worker;
COMMIT;
