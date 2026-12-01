#!/usr/bin/env bash
#
# Acceptance test for 000052_add_narrative_api_role_and_prompt_pack_family.sql and its reversal
# down/000052_remove_narrative_api_role_and_prompt_pack_family.sql.
#
# Stands up a throwaway postgres:17 (docker run, removed on exit), applies the
# released chain through 000051 with psql -f into a template database, and
# checks, each printed as "PASS <name>":
#   the role (no login, no attribute, marked as created by this file, a member
#   of nothing); the catalog row; the role's privileges, compared with a role
#   that has none, are exactly the ones granted here and nothing else (every
#   table, view, column, function and the schema); the role calls
#   pd_derived_admit (look-up, admission, the same admission again) and reads
#   exactly the granted columns, and is refused on votes, comments,
#   participants, users, every other column of conversations and delphi_jobs,
#   any write to them, and the queue's own functions; a derived writer may put
#   any catalog family today (no family list in the put); no function
#   definition changes; the down (refused while a result batch holds the
#   family; afterwards every public function definition, the whole schema dump
#   and the catalog equal a database migrated to 000051; a role that existed
#   before is kept, with the grants revoked); and the locks at deploy: while
#   the migration's transaction is held open, the locks a vote, a comment, a
#   participant and a conversation write take (NOWAIT; no vote or comment is
#   written), an UPDATE of a conversation row, and the next-comment reads all
#   answer, and the locks the migration holds are printed.
#
# Shell rather than jest or pytest because the checks need concurrent
# sessions against one isolated cluster, as test_000051.sh. Needs only docker.
#
# Usage:  bash server/postgres/migrations/test_000052.sh
#   CONTAINER (default polis-test-000052) and PORT (default 48152) may be set.
#   Exit 0 iff every check passes.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONTAINER="${CONTAINER:-polis-test-000052}"
PORT="${PORT:-48152}"
UP="000052_add_narrative_api_role_and_prompt_pack_family.sql"
DOWN="down/000052_remove_narrative_api_role_and_prompt_pack_family.sql"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-000052.XXXXXX")"
cleanup() { docker rm -f "$CONTAINER" >/dev/null 2>&1 || true; }
trap 'cleanup; rm -rf "$WORK"' EXIT
fail() { echo "FAIL $*" >&2; exit 1; }
cleanup
docker run --rm -d --name "$CONTAINER" -e POSTGRES_PASSWORD=t -p "127.0.0.1:$PORT:5432" postgres:17 >/dev/null
for _ in $(seq 1 60); do docker exec "$CONTAINER" pg_isready -U postgres >/dev/null 2>&1 && break; sleep 1; done
sleep 2
docker exec "$CONTAINER" pg_isready -U postgres >/dev/null 2>&1 || fail "postgres did not become ready"
psql_su() { docker exec -i "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres "$@"; }
scalar() { psql_su -d "$1" -At -c "$2"; }

# The released chain through 000051, as the runner executes it: every file in
# release.txt except the three observation-only entries (never executed).
psql_su -d postgres -c "CREATE DATABASE m51" >/dev/null
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000052_*) continue;; esac
  psql_su -d m51 -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_su -d m51 -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f"; }
done < "$HERE/release.txt"
echo "chain applied through 000051"
grep -qx "$UP" "$HERE/release.txt" || fail "release.txt does not list $UP"
newdb() { psql_su -d postgres -c "CREATE DATABASE $1 TEMPLATE m51" >/dev/null; }
up() { psql_su -d "$1" -f - < "$HERE/$UP" >/dev/null; }
down() { psql_su -d "$1" -f - < "$HERE/$DOWN"; }
defs() { scalar "$1" "SELECT p.oid::regprocedure::text||E'\t'||md5(pg_get_functiondef(p.oid)) FROM pg_proc p WHERE p.pronamespace='public'::regnamespace AND p.prokind='f' ORDER BY 1"; }
catalog() { scalar "$1" "SELECT family||' '||key_spec::text FROM delphi_result_catalog ORDER BY family"; }

# Every privilege a role holds on the public schema's tables, views, columns,
# functions and the schema itself, one line each. Compared with a role that
# was granted nothing, what is left is what the migration granted.
cat > "$WORK/privs.sql" <<'SQL'
CREATE FUNCTION pg_temp.privs(r text) RETURNS SETOF text LANGUAGE sql AS $$
 SELECT 'table '||c.relname||' '||p FROM pg_class c, unnest(ARRAY['SELECT','INSERT','UPDATE','DELETE','TRUNCATE','REFERENCES','TRIGGER']) p
  WHERE c.relnamespace='public'::regnamespace AND c.relkind IN ('r','v','m','p','f') AND has_table_privilege(r,c.oid,p)
 UNION ALL
 SELECT 'column '||c.relname||'.'||a.attname||' '||p FROM pg_class c JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped,
  unnest(ARRAY['SELECT','INSERT','UPDATE','REFERENCES']) p
  WHERE c.relnamespace='public'::regnamespace AND c.relkind IN ('r','v','m','p','f') AND has_column_privilege(r,c.oid,a.attnum,p)
 UNION ALL
 SELECT 'function '||f.oid::regprocedure::text||' EXECUTE' FROM pg_proc f
  WHERE f.pronamespace='public'::regnamespace AND has_function_privilege(r,f.oid,'EXECUTE')
 UNION ALL
 SELECT 'schema public '||p FROM unnest(ARRAY['USAGE','CREATE']) p WHERE has_schema_privilege(r,'public',p)
 UNION ALL
 SELECT 'sequence '||c.relname||' '||p FROM pg_class c, unnest(ARRAY['USAGE','SELECT','UPDATE']) p
  WHERE c.relnamespace='public'::regnamespace AND c.relkind='S' AND has_sequence_privilege(r,c.oid,p)
$$;
SELECT x FROM pg_temp.privs('polis_narrative_api') x EXCEPT SELECT x FROM pg_temp.privs('t_none') x ORDER BY 1 COLLATE "C";
SQL
EXPECTED_PRIVS="column conversations.owner SELECT
column conversations.zid SELECT
column delphi_entitlements.granted_at SELECT
column delphi_entitlements.granted_by SELECT
column delphi_entitlements.source SELECT
column delphi_entitlements.uid SELECT
column delphi_jobs.env SELECT
column delphi_jobs.job_id SELECT
column delphi_jobs.output_manifest_digest SELECT
column delphi_jobs.status SELECT
column delphi_jobs.zid SELECT
function pd_derived_admit(text,text,uuid,integer,jsonb,text) EXECUTE
function pd_result_page(text,integer[],text,text,jsonb,jsonb,text,jsonb,boolean,integer) EXECUTE
table delphi_entitlements SELECT"
privs() { psql_su -d "$1" -At -f - < "$WORK/privs.sql"; }
psql_su -d postgres -c "CREATE ROLE t_none NOLOGIN" >/dev/null

# ---------------------------------------------------------------- the role
newdb t; up t
[ "$(scalar t "SELECT rolcanlogin::text||rolsuper::text||rolcreaterole::text||rolcreatedb::text||rolreplication::text||rolbypassrls::text||rolinherit::text FROM pg_roles WHERE rolname='polis_narrative_api'")" = falsefalsefalsefalsefalsefalsetrue ] \
  || fail "polis_narrative_api is not a plain role without login"
[ "$(scalar t "SELECT shobj_description(oid,'pg_authid') FROM pg_roles WHERE rolname='polis_narrative_api'")" = "created by migration 000052_add_narrative_api_role_and_prompt_pack_family" ] \
  || fail "the role is not marked as created by this file"
[ "$(scalar t "SELECT count(*) FROM pg_auth_members m JOIN pg_roles r ON r.oid=m.member OR r.oid=m.roleid WHERE r.rolname='polis_narrative_api'")" = 0 ] \
  || fail "the role is a member of a role, or has a member"
echo "PASS the role exists without login or any attribute, marked as this file's, a member of nothing"

[ "$(scalar t "SELECT key_spec::text FROM delphi_result_catalog WHERE family='Delphi_NarrativePromptPack'")" = '[["conversation_id", "S"], ["section", "S"]]' ] \
  || fail "the prompt pack family row"
[ "$(scalar t "SELECT count(*) FROM delphi_result_catalog")" = "$(( $(scalar m51 "SELECT count(*) FROM delphi_result_catalog") + 1 ))" ] \
  || fail "more than one catalog row added"
echo "PASS one catalog row: Delphi_NarrativePromptPack keyed (conversation_id S, section S)"

GOT_PRIVS="$(privs t)"
[ "$GOT_PRIVS" = "$EXPECTED_PRIVS" ] || { echo "$GOT_PRIVS"; fail "the role's privileges beyond a role with none"; }
echo "PASS the role's privileges are exactly: EXECUTE pd_derived_admit and pd_result_page; SELECT (env, job_id, zid, status, output_manifest_digest) of delphi_jobs; SELECT (zid, owner) of conversations; SELECT on delphi_entitlements; nothing else"

# ------------------------------------------------------------- behaviour
psql_su -d t -f - > "$WORK/behaviour.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/behaviour.txt"; fail behaviour; }
\set ON_ERROR_STOP 1
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO delphi_entitlements(uid,source) SELECT max(uid),'site_admin' FROM users;
-- A finished source job (a legacy import: succeeded, sealed digest, no run).
INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,output_manifest_digest)
 SELECT '00000000-0000-0000-0000-0000000000a1','t',max(zid),'full_pipeline','legacy_import','succeeded',sha256('source'::bytea) FROM conversations;
-- Refused: an error of insufficient privilege, and nothing else.
CREATE FUNCTION public.t_refused(q text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN false; EXCEPTION WHEN insufficient_privilege THEN RETURN true; END $$;
CREATE TABLE public.t_out(k text PRIMARY KEY, v text);
GRANT ALL ON public.t_out TO PUBLIC;
SET ROLE polis_narrative_api;
-- The granted reads.
INSERT INTO public.t_out SELECT 'owner', owner::text FROM conversations WHERE zid=(SELECT max(zid) FROM delphi_jobs WHERE env='t');
INSERT INTO public.t_out SELECT 'source', status||' '||encode(output_manifest_digest,'hex') FROM delphi_jobs
 WHERE env='t' AND job_id='00000000-0000-0000-0000-0000000000a1' AND zid IS NOT NULL;
INSERT INTO public.t_out SELECT 'entitled', count(*)::text FROM delphi_entitlements;
INSERT INTO public.t_out SELECT 'page', count(*)::text
 FROM pd_result_page('t',NULL,NULL,'Delphi_NarrativePromptPack',NULL,NULL,NULL,NULL,false,10);
-- pd_derived_admit: look up (nothing yet), admit, the same admission again.
INSERT INTO public.t_out SELECT 'lookup', pd_derived_admit('t',repeat('ab',32),'00000000-0000-0000-0000-0000000000a1',
 (SELECT zid FROM delphi_jobs WHERE env='t' AND job_id='00000000-0000-0000-0000-0000000000a1'),NULL,NULL)->>'outcome';
INSERT INTO public.t_out SELECT 'admit', pd_derived_admit('t',repeat('ab',32),'00000000-0000-0000-0000-0000000000a1',
 (SELECT zid FROM delphi_jobs WHERE env='t' AND job_id='00000000-0000-0000-0000-0000000000a1'),
 jsonb_build_object('key',repeat('ab',32),'source',jsonb_build_object('job_id','00000000-0000-0000-0000-0000000000a1')),repeat('c',40))->>'outcome';
INSERT INTO public.t_out SELECT 'again', pd_derived_admit('t',repeat('ab',32),'00000000-0000-0000-0000-0000000000a1',
 (SELECT zid FROM delphi_jobs WHERE env='t' AND job_id='00000000-0000-0000-0000-0000000000a1'),
 jsonb_build_object('key',repeat('ab',32),'source',jsonb_build_object('job_id','00000000-0000-0000-0000-0000000000a1')),repeat('c',40))->>'outcome';
-- Refused: votes, comments, participants and users, read or written; every
-- other column of conversations and delphi_jobs; writes to the granted
-- tables; the queue's own functions. LOCK ... ROW EXCLUSIVE needs a write
-- privilege, so it proves none is held without writing any vote or comment.
INSERT INTO public.t_out SELECT 'refused '||q, public.t_refused(q)::text FROM unnest(ARRAY[
 'SELECT 1 FROM votes LIMIT 1',
 'SELECT 1 FROM votes_latest_unique LIMIT 1',
 'SELECT 1 FROM comments LIMIT 1',
 'SELECT 1 FROM participants LIMIT 1',
 'SELECT 1 FROM users LIMIT 1',
 'SELECT 1 FROM zinvites LIMIT 1',
 'SELECT 1 FROM math_main LIMIT 1',
 'SELECT topic FROM conversations LIMIT 1',
 'SELECT * FROM conversations LIMIT 1',
 'SELECT config_effective FROM delphi_jobs LIMIT 1',
 'SELECT * FROM delphi_jobs LIMIT 1',
 'SELECT 1 FROM delphi_result_rows LIMIT 1',
 'SELECT 1 FROM delphi_job_aliases LIMIT 1',
 'SELECT 1 FROM polis_queue_jobs LIMIT 1',
 'LOCK TABLE votes IN ROW EXCLUSIVE MODE',
 'LOCK TABLE comments IN ROW EXCLUSIVE MODE',
 'LOCK TABLE participants IN ROW EXCLUSIVE MODE',
 'UPDATE conversations SET owner=owner',
 'INSERT INTO delphi_entitlements(uid,source) VALUES(1,''site_admin'')',
 'DELETE FROM delphi_entitlements',
 'UPDATE delphi_jobs SET status=status',
 'INSERT INTO delphi_result_catalog VALUES(''x'',''[]'')',
 'SELECT pd_writer_admit(''t'',1,''s'',''a'',''k'',repeat(''a'',64),gen_random_uuid(),gen_random_uuid(),''delphi_derived'',NULL,''{}'',repeat(''c'',40))',
 'SELECT pd_result_put_family(''t'',gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),1,''Delphi_NarrativeReports'',chr(10))',
 'SELECT pd_result_family_batches(''t'',NULL,NULL,''Delphi_NarrativeReports'')',
 'SELECT pd_run_record(''t'',gen_random_uuid())'
]) q;
RESET ROLE;
SQL
out() { scalar t "SELECT v FROM t_out WHERE k='$1'"; }
[ "$(out owner)" = "$(scalar t "SELECT max(uid) FROM users")" ] || fail "the role did not read conversations.owner"
[ "$(out source)" = "succeeded $(scalar t "SELECT encode(sha256('source'::bytea),'hex')")" ] || fail "the role did not read the job's status and digest"
[ "$(out entitled)" = 1 ] || fail "the role did not read the permission row"
[ "$(out page)" = 0 ] || fail "the role did not read through pd_result_page"
echo "PASS the role reads conversations (zid, owner), delphi_jobs (env, job_id, zid, status, output_manifest_digest), the permission row and served results through pd_result_page"
[ "$(out lookup)/$(out admit)/$(out again)" = "none/enqueued/existing" ] || fail "pd_derived_admit as the role: $(out lookup)/$(out admit)/$(out again)"
[ "$(scalar t "SELECT kind||' '||status FROM delphi_jobs WHERE env='t' AND kind='derived'")" = "derived queued" ] || fail "the admitted derived job"
echo "PASS the role calls pd_derived_admit: look-up none, admission enqueued, the same admission existing; one queued derived job"
NOT_REFUSED="$(scalar t "SELECT string_agg(k,E'\n') FROM t_out WHERE k LIKE 'refused %' AND v<>'true'")"
[ -z "$NOT_REFUSED" ] || { echo "$NOT_REFUSED"; fail "the role was not refused"; }
[ "$(scalar t "SELECT count(*) FROM t_out WHERE k LIKE 'refused %'")" = 26 ] || fail "refusal count"
echo "PASS the role is refused on votes, comments, participants, users, every other column of conversations and delphi_jobs, writes to the granted tables, and the queue's functions (26 statements)"

# The derived writer and the narrative family (no change needed): the put is
# granted to the queue executor and accepts any family the catalog holds; no
# family is named in it or in the insertion it calls (only the HTTP edit,
# pd_result_mutate, lists families).
[ "$(scalar t "SELECT has_function_privilege('polis_queue_executor','public.pd_result_put_family(text,uuid,uuid,uuid,bigint,text,text)','EXECUTE')")" = t ] || fail "executor put"
[ "$(scalar t "SELECT count(*) FROM pg_proc WHERE pronamespace='public'::regnamespace AND proname IN ('pd_result_put_family','pd_result_insert_family') AND pg_get_functiondef(oid) ~ 'Delphi_|report_narrative_store'")" = 0 ] \
  || fail "a family list in the put"
echo "PASS a derived job's writer may put Delphi_NarrativeReports today: the put is the executor's and checks the catalog, not a family list"

# ------------------------------------------- functions changed, and nothing else
newdb f; up f
[ "$(defs f)" = "$(defs m51)" ] || fail "a function definition changed"
echo "PASS no function definition changes"

# ---------------------------------------------------------------------- down
psql_su -d postgres -c "DROP DATABASE t" >/dev/null
# A result batch holding the family (written directly, the queue's triggers
# set aside for this one fixture: no job, run or row behind it).
newdb h; up h
psql_su -d h >/dev/null <<'SQL'
SET session_replication_role=replica;
INSERT INTO delphi_result_batches(env,batch_id,job_id,run_id) VALUES('h',gen_random_uuid(),gen_random_uuid(),gen_random_uuid());
INSERT INTO delphi_result_families SELECT 'h',b.batch_id,'Delphi_NarrativePromptPack',w,encode(sha256(convert_to(w,'UTF8')),'hex'),0
 FROM delphi_result_batches b, (SELECT '{"codec":"delphi-storage-codec/1","family":"Delphi_NarrativePromptPack","key":["conversation_id","section"]}'||chr(10) AS w) x;
SQL
if down h >/dev/null 2>"$WORK/down.err"; then fail "down ran while a batch holds the family"; fi
grep -q "holds Delphi_NarrativePromptPack" "$WORK/down.err" || { cat "$WORK/down.err"; fail "down refusal reason"; }
[ "$(scalar h "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 1 ] || fail "refused down changed the role"
[ "$(catalog h)" = "$(catalog f)" ] || fail "refused down changed the catalog"
echo "PASS the down refuses while a result batch holds the family, and changes nothing"
psql_su -d postgres -c "DROP DATABASE h" >/dev/null
down f >/dev/null
[ "$(defs f)" = "$(defs m51)" ] || fail "function definitions after down"
[ "$(catalog f)" = "$(catalog m51)" ] || fail "catalog after down"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only f | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/f.dump"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only m51 | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/m51.dump"
diff -q "$WORK/m51.dump" "$WORK/f.dump" >/dev/null || { diff "$WORK/m51.dump" "$WORK/f.dump" | head -20; fail "schema after down"; }
[ "$(scalar f "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 0 ] || fail "role after down"
echo "PASS the down restores every function definition, the catalog and the whole schema dump (grants included) of a database migrated to 000051, and drops the role"
up f; down f >/dev/null; [ "$(defs f)" = "$(defs m51)" ] && [ "$(catalog f)" = "$(catalog m51)" ] || fail "second round"
echo "PASS up, down, up, down reproduces 000051"
psql_su -d postgres -c "DROP DATABASE f" >/dev/null
# A role that existed before the up is kept by the down, with none of the
# up's grants; only a role the up created (and marked) is dropped.
psql_su -d postgres -c "CREATE ROLE polis_narrative_api NOLOGIN" >/dev/null
newdb g; up g
[ "$(privs g)" = "$EXPECTED_PRIVS" ] || fail "grants to a role that existed before"
down g >/dev/null
[ "$(scalar g "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 1 ] || fail "down dropped a role it did not create"
[ -z "$(privs g)" ] || { privs g; fail "grants left on a kept role"; }
echo "PASS the down keeps a role that existed before, with none of the up's grants"
psql_su -d postgres -c "DROP DATABASE g" >/dev/null; psql_su -d postgres -c "DROP ROLE polis_narrative_api" >/dev/null

# --------------------------------------------------------------------- locks
# A conversation with a comment and a math row, so the participation-shaped
# statements below have rows to find (no vote is written).
newdb l
psql_su -d l >/dev/null <<'SQL'
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) SELECT min(zid),'test','{"comment-priorities":{}}',0 FROM conversations;
SQL
# The migration's transaction held open after its last statement (COMMIT
# replaced by a 4 s sleep, then COMMIT), while another session takes the
# locks a vote, a comment, a participant and a conversation write take
# (NOWAIT: any conflict is an error, nothing is written), updates the
# conversation row as a vote does (modified), and runs the next-comment
# reads, each with a 1 s lock_timeout.
sed 's/^COMMIT;$/SELECT pg_sleep(4); COMMIT;/' "$HERE/$UP" > "$WORK/held.sql"
[ "$(grep -c 'pg_sleep(4)' "$WORK/held.sql")" = 1 ] || fail "held copy"
docker cp "$WORK/held.sql" "$CONTAINER":/tmp/held.sql
docker exec -e PGAPPNAME=mig52 "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d l -f /tmp/held.sql >/dev/null &
MIG=$!
for _ in $(seq 1 100); do
  [ "$(scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig52' AND query LIKE '%pg_sleep(4)%'")" = 1 ] && break; sleep 0.1; done
[ "$(scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig52' AND query LIKE '%pg_sleep(4)%'")" = 1 ] || fail "the held migration did not reach its last statement"
psql_su -d l -At <<'SQL' | tee "$WORK/held-locks.txt"
SELECT 'migration holds: '||COALESCE(string_agg(c.relname||' '||l.mode,', ' ORDER BY c.relname,l.mode),'nothing on these tables')
 FROM pg_locks l JOIN pg_class c ON c.oid=l.relation JOIN pg_stat_activity a ON a.pid=l.pid
 WHERE a.application_name='mig52' AND c.relname IN ('votes','comments','participants','conversations','users','math_main',
  'delphi_jobs','delphi_entitlements','delphi_result_catalog','delphi_result_families','polis_queue_jobs');
SQL
if grep -qE '(^|[ ,])(votes|comments|participants) ' "$WORK/held-locks.txt"; then fail "the migration holds a lock on votes, comments or participants"; fi
psql_su -d l -At <<'SQL' | tee "$WORK/participation.txt"
SET lock_timeout='1s'; SET statement_timeout='2s';
BEGIN; LOCK TABLE votes IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE comments IN ROW EXCLUSIVE MODE NOWAIT;
LOCK TABLE participants IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE conversations IN ROW EXCLUSIVE MODE NOWAIT; ROLLBACK;
UPDATE conversations SET modified=modified WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM (SELECT data->'comment-priorities' FROM math_main WHERE zid=(SELECT min(zid) FROM conversations) AND math_env='test') x;
SELECT count(*) FROM comments WHERE zid=(SELECT min(zid) FROM conversations) AND active;
SELECT count(*) FROM votes WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM delphi_jobs;
SELECT count(*) FROM delphi_result_catalog;
SELECT 'participation path answered while the migration was open';
SQL
grep -q "participation path answered" "$WORK/participation.txt" || fail "a participation statement waited"
wait $MIG
[ "$(scalar l "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 1 ] || fail "the held migration did not commit"
echo "PASS while the migration is open, vote, comment, participant and conversation writes take their locks NOWAIT, a conversation row updates, and the next-comment reads answer"
echo "ALL CHECKS DONE"
