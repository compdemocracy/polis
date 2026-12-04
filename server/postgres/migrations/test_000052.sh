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
#   participants, users, every other column of conversations, delphi_jobs and
#   delphi_entitlements, any write to them, and the queue's own functions; it
#   reads a seeded served prompt pack through pd_result_page (exactly that
#   row, not the batch's other family, nothing under another scope), and that
#   the same grant reads every stored Delphi result family of every
#   conversation, as intended (those results are readable by anyone holding
#   a report's link); a
#   derived writer may put
#   any catalog family today (no family list in the put); no function
#   definition changes; the down (refused while a result batch holds the
#   family; afterwards every public function definition, the whole schema dump
#   and the catalog equal a database migrated to 000051; a role that existed
#   before is kept, with the grants revoked); the locks at deploy: while
#   the migration's transaction is held open (it waits at its end until the
#   test releases it, and is asserted still open, its lock held and its role
#   not yet visible, after the last participation statement), the locks a
#   vote, a comment, a participant and a conversation write take (NOWAIT; no
#   vote or comment is written), an UPDATE of a conversation row, and the
#   next-comment reads all answer, and the locks the migration holds are
#   printed; and, as production applies migrations, the chain, the up and the
#   down applied by a login that is not a superuser, with no warning (a GRANT
#   or REVOKE that changes nothing only warns) and exactly the expected
#   privileges.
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
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000052_*|000054_*) continue;; esac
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
column delphi_entitlements.uid SELECT
column delphi_jobs.env SELECT
column delphi_jobs.job_id SELECT
column delphi_jobs.output_manifest_digest SELECT
column delphi_jobs.status SELECT
column delphi_jobs.zid SELECT
function pd_derived_admit(text,text,uuid,integer,jsonb,text) EXECUTE
function pd_result_page(text,integer[],text,text,jsonb,jsonb,text,jsonb,boolean,integer) EXECUTE"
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
echo "PASS the role's privileges are exactly: EXECUTE pd_derived_admit and pd_result_page; SELECT (env, job_id, zid, status, output_manifest_digest) of delphi_jobs; SELECT (zid, owner) of conversations; SELECT (uid) of delphi_entitlements; nothing else"

# ------------------------------------------------------------- behaviour
psql_su -d t -f - > "$WORK/behaviour.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/behaviour.txt"; fail behaviour; }
\set ON_ERROR_STOP 1
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO delphi_entitlements(uid,source) SELECT max(uid),'site_admin' FROM users;
-- A finished source job (a legacy import: succeeded, sealed digest, no run).
INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,output_manifest_digest)
 SELECT '00000000-0000-0000-0000-0000000000a1','t',max(zid),'full_pipeline','legacy_import','succeeded',sha256('source'::bytea) FROM conversations;
-- A second conversation; z1 is the source job's.
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
SELECT min(zid) AS z1, max(zid) AS z2 FROM conversations \gset
-- Served results (written directly, the queue's triggers and keys set aside
-- for this fixture, as the down's fixture below): z1 serves, under scope
-- derived:k1, one batch holding a prompt pack row and a Delphi_PCAResults
-- row; z2 serves its own prompt pack under derived:k2.
SET session_replication_role=replica;
CREATE TEMP TABLE t_seed(zid integer,scope text,a uuid,b uuid);
INSERT INTO t_seed VALUES(:z1,'derived:k1',gen_random_uuid(),gen_random_uuid()),(:z2,'derived:k2',gen_random_uuid(),gen_random_uuid());
INSERT INTO delphi_artifacts(env,artifact_id,job_id,run_id,attempt_id,output_role,schema_version,payload,content_sha,byte_count)
 SELECT 't',a,gen_random_uuid(),gen_random_uuid(),gen_random_uuid(),'result','t','{}',encode(sha256(convert_to('{}','UTF8')),'hex'),2 FROM t_seed;
INSERT INTO delphi_graph_served(env,zid,scope_key,generation,artifact_id) SELECT 't',zid,scope,1,a FROM t_seed;
INSERT INTO delphi_result_batches(env,batch_id,job_id,run_id,artifact_id) SELECT 't',b,gen_random_uuid(),gen_random_uuid(),a FROM t_seed;
INSERT INTO delphi_result_families(env,batch_id,family,codec_wire,content_sha,row_count)
 SELECT 't',b,f,'w',encode(sha256(convert_to('w','UTF8')),'hex'),1
 FROM t_seed, unnest(ARRAY['Delphi_NarrativePromptPack','Delphi_PCAResults']) f WHERE f='Delphi_NarrativePromptPack' OR zid=:z1;
INSERT INTO delphi_result_rows(env,batch_id,family,item_key,ordinal,item)
 SELECT 't',b,'Delphi_NarrativePromptPack',jsonb_build_array(jsonb_build_object('S',zid::text),jsonb_build_object('S','intro')),1,
  jsonb_build_object('pack',jsonb_build_object('S','pack of '||zid)) FROM t_seed;
INSERT INTO delphi_result_rows(env,batch_id,family,item_key,ordinal,item)
 SELECT 't',b,'Delphi_PCAResults',jsonb_build_array(jsonb_build_object('S',zid::text),jsonb_build_object('N','1')),1,
  jsonb_build_object('pca',jsonb_build_object('S','pca of '||zid)) FROM t_seed WHERE zid=:z1;
SET session_replication_role=origin;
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
INSERT INTO public.t_out SELECT 'entitled', count(uid)::text FROM delphi_entitlements
 WHERE uid=(SELECT owner FROM conversations WHERE zid=:z1);
-- Served results through pd_result_page, each read printed as
-- "zid scope range-key value" rows in key order.
INSERT INTO public.t_out SELECT 'pack', COALESCE(string_agg(zid||' '||scope_key||' '||(item_key->-1->>'S')||' '||(item->'pack'->>'S'),';'),'none')
 FROM pd_result_page('t',ARRAY[:z1],'derived:k1','Delphi_NarrativePromptPack',NULL,NULL,NULL,NULL,false,10);
INSERT INTO public.t_out SELECT 'pack other scope', count(*)::text
 FROM pd_result_page('t',ARRAY[:z1],'derived:k2','Delphi_NarrativePromptPack',NULL,NULL,NULL,NULL,false,10);
INSERT INTO public.t_out SELECT 'pack no narrative', count(*)::text
 FROM pd_result_page('t',ARRAY[:z1],'derived:k1','Delphi_NarrativeReports',NULL,NULL,NULL,NULL,false,10);
-- The same grant reads every stored Delphi result family: another family of
-- the same batch, and every conversation's pack with no conversation and no
-- scope given. Intended: those results are readable by anyone holding a
-- report's link.
INSERT INTO public.t_out SELECT 'wide family', COALESCE(string_agg(zid||' '||scope_key||' '||(item->'pca'->>'S'),';'),'none')
 FROM pd_result_page('t',ARRAY[:z1],'derived:k1','Delphi_PCAResults',NULL,NULL,NULL,NULL,false,10);
INSERT INTO public.t_out SELECT 'wide all', COALESCE(string_agg(zid||' '||scope_key||' '||(item->'pack'->>'S'),';' ORDER BY zid),'none')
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
-- other column of conversations, delphi_jobs and delphi_entitlements; writes to the granted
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
 'SELECT granted_by FROM delphi_entitlements LIMIT 1',
 'SELECT * FROM delphi_entitlements LIMIT 1',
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
echo "PASS the role reads conversations (zid, owner), delphi_jobs (env, job_id, zid, status, output_manifest_digest) and whether the owner has a permission row (uid)"
Z1="$(scalar t "SELECT min(zid) FROM conversations")"; Z2="$(scalar t "SELECT max(zid) FROM conversations")"
[ "$Z1" != "$Z2" ] || fail "two conversations"
[ "$(out pack)" = "$Z1 derived:k1 intro pack of $Z1" ] || fail "the served pack read: $(out pack)"
[ "$(out 'pack other scope')/$(out 'pack no narrative')" = "0/0" ] || fail "a read returned rows it should not: $(out 'pack other scope')/$(out 'pack no narrative')"
echo "PASS the role reads a seeded served prompt pack through pd_result_page: exactly its row for (conversation, derived:k1), not the batch's other family, nothing under another scope or for an absent family"
# The role may read every stored Delphi result family through pd_result_page,
# because those results are readable by anyone holding a report's link.
[ "$(out 'wide family')" = "$Z1 derived:k1 pca of $Z1" ] || fail "the wide read of another family: $(out 'wide family')"
[ "$(out 'wide all')" = "$Z1 derived:k1 pack of $Z1;$Z2 derived:k2 pack of $Z2" ] || fail "the wide read of every conversation: $(out 'wide all')"
echo "PASS the same grant reads every stored Delphi result family, by design: another family of the batch (Delphi_PCAResults) and, with no conversation and no scope, every conversation's prompt pack; those results are readable by anyone holding a report's link"
[ "$(out lookup)/$(out admit)/$(out again)" = "none/enqueued/existing" ] || fail "pd_derived_admit as the role: $(out lookup)/$(out admit)/$(out again)"
[ "$(scalar t "SELECT kind||' '||status FROM delphi_jobs WHERE env='t' AND kind='derived'")" = "derived queued" ] || fail "the admitted derived job"
echo "PASS the role calls pd_derived_admit: look-up none, admission enqueued, the same admission existing; one queued derived job"
NOT_REFUSED="$(scalar t "SELECT string_agg(k,E'\n') FROM t_out WHERE k LIKE 'refused %' AND v<>'true'")"
[ -z "$NOT_REFUSED" ] || { echo "$NOT_REFUSED"; fail "the role was not refused"; }
[ "$(scalar t "SELECT count(*) FROM t_out WHERE k LIKE 'refused %'")" = 28 ] || fail "refusal count"
echo "PASS the role is refused on votes, comments, participants, users, every other column of conversations, delphi_jobs and delphi_entitlements, writes to the granted tables, and the queue's functions (28 statements)"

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
# The migration's transaction held open after its last statement: its COMMIT
# waits until a session named mig52-release connects (at most 60 s, then it
# fails and nothing commits), while another session takes the locks a vote, a
# comment, a participant and a conversation write take (NOWAIT: any conflict
# is an error, nothing is written), updates the conversation row as a vote
# does (modified), and runs the next-comment reads, each with a 1 s
# lock_timeout; that session ends by asserting the migration is still in its
# transaction, holding its lock on the catalog, with its role not yet visible,
# so the statements before it ran while the migration was open.
[ "$(grep -c '^COMMIT;$' "$HERE/$UP")" = 1 ] && [ "$(tail -1 "$HERE/$UP")" = "COMMIT;" ] || fail "the up does not end with its only COMMIT"
sed '$d' "$HERE/$UP" > "$WORK/held.sql"
cat >> "$WORK/held.sql" <<'SQL'
DO $$ BEGIN
 FOR i IN 1..1200 LOOP
  PERFORM pg_stat_clear_snapshot();
  IF EXISTS(SELECT FROM pg_stat_activity WHERE application_name='mig52-release') THEN RETURN; END IF;
  PERFORM pg_sleep(0.05);
 END LOOP;
 RAISE EXCEPTION 'the held migration was never released';
END $$;
COMMIT;
SQL
docker cp "$WORK/held.sql" "$CONTAINER":/tmp/held.sql
docker exec -e PGAPPNAME=mig52 "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d l -f /tmp/held.sql >/dev/null &
MIG=$!
held() { scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig52' AND state='active' AND query LIKE '%mig52-release%'"; }
for _ in $(seq 1 100); do [ "$(held)" = 1 ] && break; sleep 0.1; done
[ "$(held)" = 1 ] || fail "the held migration did not reach its last statement"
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
SELECT 'participation path answered';
SELECT 'migration still open: '||count(*) FROM pg_stat_activity a
 JOIN pg_locks k ON k.pid=a.pid AND k.granted AND k.relation='public.delphi_result_catalog'::regclass AND k.mode='RowExclusiveLock'
 WHERE a.application_name='mig52' AND a.state='active' AND a.xact_start IS NOT NULL AND a.query LIKE '%mig52-release%';
SELECT 'role visible: '||count(*) FROM pg_roles WHERE rolname='polis_narrative_api';
SQL
grep -qx "participation path answered" "$WORK/participation.txt" || fail "a participation statement waited"
grep -qx "migration still open: 1" "$WORK/participation.txt" || fail "the migration's transaction was not open after the participation statements"
grep -qx "role visible: 0" "$WORK/participation.txt" || fail "the migration's role was visible before it committed"
docker exec -e PGAPPNAME=mig52-release "$CONTAINER" psql -X -q -U postgres -d l -c "SELECT pg_sleep(1)" >/dev/null
wait $MIG || fail "the held migration failed"
[ "$(scalar l "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 1 ] || fail "the held migration did not commit"
echo "PASS while the migration is open (asserted after the last statement: in its transaction, holding its catalog lock, its role not yet visible), vote, comment, participant and conversation writes take their locks NOWAIT, a conversation row updates, and the next-comment reads answer"

# ------------------------------------ as a migrating login without superuser
# Production applies migrations as a login that is not a superuser. A GRANT
# by a login that may not give the privilege only warns and grants nothing (a
# REVOKE likewise), so here the chain through 000051, the up and the down are
# applied by such a login (CREATEROLE, owner of its database, as the Rust
# API's migrated-database tests apply the release), any warning fails, and
# the role's privileges are compared with the expected list.
psql_su -d postgres -c "DROP DATABASE l" >/dev/null
psql_su -d postgres -c "DROP ROLE polis_narrative_api" >/dev/null
psql_su -d postgres -c "CREATE ROLE t_migrator LOGIN CREATEROLE" >/dev/null
psql_su -d postgres -c "CREATE DATABASE n OWNER t_migrator" >/dev/null
# The chain's cluster roles exist from the apply above; a creator holds ADMIN
# on what it creates, neither inheriting nor SET (PostgreSQL 16 and later), so
# the login is given exactly that on each, and the chain's own grants decide
# the rest, as on a first apply.
for r in $(scalar postgres "SELECT rolname FROM pg_roles WHERE NOT rolcanlogin AND rolname NOT LIKE 'pg\_%' AND rolname<>'t_none' ORDER BY 1"); do
  psql_su -d postgres -c "GRANT $r TO t_migrator WITH ADMIN TRUE, INHERIT FALSE, SET FALSE" >/dev/null
done
psql_mig() { docker exec -i "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U t_migrator "$@"; }
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000052_*|000054_*) continue;; esac
  psql_mig -d n -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_mig -d n -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f as the migrating login"; }
done < "$HERE/release.txt"
[ "$(scalar n "SELECT rolsuper::text||rolcreaterole::text FROM pg_roles WHERE rolname='t_migrator'")" = falsetrue ] || fail "the migrating login is a superuser or lacks CREATEROLE"
echo "owners: $(scalar n "SELECT string_agg(c.relname||'='||pg_get_userbyid(c.relowner),', ' ORDER BY c.relname) FROM pg_class c WHERE c.oid IN ('public.conversations'::regclass,'public.delphi_entitlements'::regclass,'public.delphi_jobs'::regclass)")"
DEFS_N="$(defs n)"; CATALOG_N="$(catalog n)"
psql_mig -d n -f - < "$HERE/$UP" >/dev/null 2>"$WORK/up-mig.err" || { cat "$WORK/up-mig.err"; fail "the up as the migrating login"; }
if grep -q WARNING "$WORK/up-mig.err"; then cat "$WORK/up-mig.err"; fail "the up warned as the migrating login (a GRANT that grants nothing)"; fi
[ "$(scalar n "SELECT count(*) FROM pg_auth_members WHERE roleid='polis_narrative_api'::regrole AND member='t_migrator'::regrole AND admin_option")" = 1 ] || fail "the migrating login does not hold ADMIN on the role it created"
GOT_PRIVS="$(privs n)"
[ "$GOT_PRIVS" = "$EXPECTED_PRIVS" ] || { echo "$GOT_PRIVS"; fail "the role's privileges after the up as the migrating login"; }
echo "PASS as a migrating login that is not a superuser (CREATEROLE, owner of its database): the up applies with no warning and the role holds exactly the expected privileges"
psql_mig -d n -f - < "$HERE/$DOWN" >/dev/null 2>"$WORK/down-mig.err" || { cat "$WORK/down-mig.err"; fail "the down as the migrating login"; }
if grep -q WARNING "$WORK/down-mig.err"; then cat "$WORK/down-mig.err"; fail "the down warned as the migrating login (a REVOKE that revokes nothing)"; fi
[ "$(scalar n "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 0 ] || fail "the down as the migrating login left the role"
[ "$(defs n)" = "$DEFS_N" ] && [ "$(catalog n)" = "$CATALOG_N" ] || fail "the down as the migrating login: function definitions or catalog"
echo "PASS the down, as the same login, applies with no warning, drops the role and restores the catalog and every function definition"
echo "ALL CHECKS DONE"
