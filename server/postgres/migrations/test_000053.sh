#!/usr/bin/env bash
#
# Acceptance test for 000053_create_delphi_narrative_imports.sql and its
# reversal down/000053_drop_delphi_narrative_imports.sql.
#
# Stands up a throwaway postgres:17 (docker run, removed on exit), applies the
# released chain through 000052 with psql -f into a template database, and
# checks, each printed as "PASS <name>":
#   the table (its columns, types, nullability and default; its owner, the
#   queue's owner; its constraints, exactly; no trigger, rule or function of
#   its own; no function definition changes); the grants (the narrative role
#   gains exactly SELECT, and INSERT of every column but imported_at, and
#   nothing else; no other role that is not the table's owner or a superuser
#   holds any privilege on it or a column of it; PUBLIC holds none, and no
#   delphi_ table is granted to PUBLIC); as the narrative role, in one
#   transaction, the admission of a derived job and the insert of its row,
#   read back exactly, an identical insert with ON CONFLICT DO NOTHING adding
#   nothing, a 1 MiB document accepted, and refusals (a second row for a job
#   or a key, a job that does not exist or is of another env, a document over
#   1 MiB or empty, a key that is not 64 lowercase hex, uid 0, a chosen
#   imported_at, UPDATE, DELETE, TRUNCATE); a role with no grant, and the
#   queue executor, refused; a job with an import row cannot be deleted (the
#   foreign key does not cascade); every role that can SELECT the table,
#   through a grant or membership, printed (a report, not a check); the down
#   (refused while a row is stored, changing nothing; afterwards every public
#   function definition and the whole schema dump, grants included, equal a
#   database migrated to 000052); the locks at deploy: while the migration's
#   transaction is held open (it waits at its end until the test releases it,
#   and is asserted still open, holding its lock on delphi_jobs, its table not
#   yet visible, after the last participation statement), the locks a vote, a
#   comment, a participant, a conversation and an account write take (NOWAIT;
#   no vote or comment is written), an UPDATE of a conversation row, and the
#   next-comment reads all answer, a delphi_jobs writer is shown to wait, and
#   the locks the migration holds are printed; and, as production applies
#   migrations, the chain, the up and the down applied by a login that is not
#   a superuser, with no warning and exactly the expected privileges.
#
# Shell rather than jest or pytest because the checks need concurrent
# sessions against one isolated cluster, as test_000052.sh. Needs only docker.
#
# Usage:  bash server/postgres/migrations/test_000053.sh
#   CONTAINER (default polis-test-000053) and PORT (default 48153) may be set.
#   Exit 0 iff every check passes.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONTAINER="${CONTAINER:-polis-test-000053}"
PORT="${PORT:-48153}"
UP="000053_create_delphi_narrative_imports.sql"
DOWN="down/000053_drop_delphi_narrative_imports.sql"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-000053.XXXXXX")"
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

# The released chain through 000052, as the runner executes it: every file in
# release.txt except the three observation-only entries (never executed).
psql_su -d postgres -c "CREATE DATABASE m52" >/dev/null
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000053_*) continue;; esac
  psql_su -d m52 -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_su -d m52 -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f"; }
done < "$HERE/release.txt"
echo "chain applied through 000052"
grep -qx "$UP" "$HERE/release.txt" || fail "release.txt does not list $UP"
newdb() { psql_su -d postgres -c "CREATE DATABASE $1 TEMPLATE m52" >/dev/null; }
up() { psql_su -d "$1" -f - < "$HERE/$UP" >/dev/null; }
down() { psql_su -d "$1" -f - < "$HERE/$DOWN"; }
defs() { scalar "$1" "SELECT p.oid::regprocedure::text||E'\t'||md5(pg_get_functiondef(p.oid)) FROM pg_proc p WHERE p.pronamespace='public'::regnamespace AND p.prokind='f' ORDER BY 1"; }

# Every privilege the narrative role holds on the public schema's tables,
# views, columns, functions and the schema itself, one line each (the
# function of test_000052.sh).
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
SELECT x FROM pg_temp.privs('polis_narrative_api') x ORDER BY 1 COLLATE "C";
SQL
privs() { psql_su -d "$1" -At -f - < "$WORK/privs.sql"; }
# What the up adds to the narrative role: the lines after it that were not
# there before; and none is removed.
EXPECTED_ADDED="$(LC_ALL=C sort <<'EOF'
column delphi_narrative_imports.document INSERT
column delphi_narrative_imports.document SELECT
column delphi_narrative_imports.env INSERT
column delphi_narrative_imports.env SELECT
column delphi_narrative_imports.import_key INSERT
column delphi_narrative_imports.import_key SELECT
column delphi_narrative_imports.imported_at SELECT
column delphi_narrative_imports.job_id INSERT
column delphi_narrative_imports.job_id SELECT
column delphi_narrative_imports.uid INSERT
column delphi_narrative_imports.uid SELECT
table delphi_narrative_imports SELECT
EOF
)"
privs m52 > "$WORK/privs-m52.txt"
added() { privs "$1" > "$WORK/privs-$1.txt"; LC_ALL=C comm -13 "$WORK/privs-m52.txt" "$WORK/privs-$1.txt"; }
removed() { privs "$1" > "$WORK/privs-$1.txt"; LC_ALL=C comm -23 "$WORK/privs-m52.txt" "$WORK/privs-$1.txt"; }
psql_su -d postgres -c "CREATE ROLE t_none NOLOGIN" >/dev/null
# Every role that can SELECT the table, however it can (a superuser, the
# owner, a role that inherits the owner, a grant, a member of a granted role,
# pg_read_all_data), with how; reported, never failed, so a reader can see
# which logins inherit the owner's rights.
readers() { scalar "$1" "SELECT COALESCE(string_agg(r.rolname||' ('||COALESCE(NULLIF(concat_ws(', ',
   CASE WHEN r.rolcanlogin THEN 'login' END,
   CASE WHEN r.rolsuper THEN 'superuser' END,
   CASE WHEN r.rolname='polis_queue_owner' THEN 'owner' WHEN pg_has_role(r.oid,'polis_queue_owner','USAGE') THEN 'inherits polis_queue_owner' END,
   CASE WHEN EXISTS(SELECT 1 FROM pg_class c, aclexplode(c.relacl) x WHERE c.oid='public.delphi_narrative_imports'::regclass AND x.grantee=r.oid AND x.privilege_type='SELECT') THEN 'granted' END,
   CASE WHEN r.rolname<>'polis_narrative_api' AND pg_has_role(r.oid,'polis_narrative_api','USAGE') THEN 'inherits polis_narrative_api' END,
   CASE WHEN NOT r.rolsuper AND pg_has_role(r.oid,'pg_read_all_data','USAGE') THEN 'pg_read_all_data' END),''),'other')||')',', ' ORDER BY r.rolname),'none')
  FROM pg_roles r WHERE r.rolname NOT LIKE 'pg\_%' AND has_table_privilege(r.oid,'public.delphi_narrative_imports','SELECT')"; }

# ---------------------------------------------------------------- the table
newdb t; up t
EXPECTED_COLUMNS="env text NOT NULL, job_id uuid NOT NULL, import_key text NOT NULL, uid integer NOT NULL, document text NOT NULL, imported_at timestamp with time zone NOT NULL DEFAULT clock_timestamp()"
GOT_COLUMNS="$(scalar t "SELECT string_agg(a.attname||' '||format_type(a.atttypid,a.atttypmod)||CASE WHEN a.attnotnull THEN ' NOT NULL' ELSE '' END||COALESCE(' DEFAULT '||pg_get_expr(d.adbin,d.adrelid),''),', ' ORDER BY a.attnum) FROM pg_attribute a LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum WHERE a.attrelid='public.delphi_narrative_imports'::regclass AND a.attnum>0 AND NOT a.attisdropped")"
[ "$GOT_COLUMNS" = "$EXPECTED_COLUMNS" ] || { echo "$GOT_COLUMNS"; fail "the table's columns"; }
[ "$(scalar t "SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid='public.delphi_narrative_imports'::regclass")" = polis_queue_owner ] || fail "the table's owner"
echo "PASS the table: env, job_id, import_key, uid, document (text) and imported_at (default clock_timestamp()), all NOT NULL, owned by polis_queue_owner"

EXPECTED_CONSTRAINTS="delphi_narrative_imports_document_check CHECK (((octet_length(document) >= 1) AND (octet_length(document) <= 1048576)))
delphi_narrative_imports_env_check CHECK ((env <> ''::text))
delphi_narrative_imports_env_job_id_fkey FOREIGN KEY (env, job_id) REFERENCES delphi_jobs(env, job_id)
delphi_narrative_imports_import_key_check CHECK ((import_key ~ '^[0-9a-f]{64}$'::text))
delphi_narrative_imports_import_key_key UNIQUE (import_key)
delphi_narrative_imports_pkey PRIMARY KEY (job_id)
delphi_narrative_imports_uid_check CHECK ((uid > 0))"
GOT_CONSTRAINTS="$(scalar t "SELECT conname||' '||pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='public.delphi_narrative_imports'::regclass ORDER BY conname COLLATE \"C\"")"
[ "$GOT_CONSTRAINTS" = "$EXPECTED_CONSTRAINTS" ] || { echo "$GOT_CONSTRAINTS"; fail "the table's constraints"; }
[ "$(scalar t "SELECT count(*) FROM pg_trigger WHERE tgrelid='public.delphi_narrative_imports'::regclass AND NOT tgisinternal")" = 0 ] || fail "a trigger of its own"
[ "$(scalar t "SELECT count(*) FROM pg_rules WHERE tablename='delphi_narrative_imports'")" = 0 ] || fail "a rule"
[ "$(defs t)" = "$(defs m52)" ] || fail "a function was added or changed"
echo "PASS its constraints, exactly: the job (primary key) and the key (unique), the 64-hex key, uid above 0, a document of 1 to 1048576 bytes, env not empty, and the foreign key (env, job_id) to delphi_jobs, which does not cascade; no trigger, rule or function of its own; no function definition changes"

# --------------------------------------------------------------- the grants
GOT_ADDED="$(added t)"
[ "$GOT_ADDED" = "$EXPECTED_ADDED" ] || { echo "$GOT_ADDED"; fail "what the narrative role gained"; }
[ -z "$(removed t)" ] || { removed t; fail "the narrative role lost a privilege"; }
echo "PASS the narrative role gains exactly SELECT, and INSERT of every column but imported_at, and loses nothing"
# Every other role, except superusers, PostgreSQL's own roles and the
# table's owner (and a role that inherits the owner's rights), holds nothing
# on the table or any of its columns.
OTHERS="$(scalar t "SELECT string_agg(r.rolname,', ' ORDER BY r.rolname) FROM pg_roles r
 WHERE r.rolname NOT IN ('polis_narrative_api','polis_queue_owner') AND r.rolname NOT LIKE 'pg\_%' AND NOT r.rolsuper
  AND NOT pg_has_role(r.oid,'polis_queue_owner','USAGE')
  AND (has_table_privilege(r.oid,'public.delphi_narrative_imports','SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
   OR has_any_column_privilege(r.oid,'public.delphi_narrative_imports','SELECT,INSERT,UPDATE,REFERENCES'))")"
[ -z "$OTHERS" ] || fail "other roles hold privileges on the table: $OTHERS"
echo "owner-equivalent roles (inherit polis_queue_owner): $(scalar t "SELECT COALESCE(string_agg(rolname,', ' ORDER BY rolname),'none') FROM pg_roles WHERE rolname<>'polis_queue_owner' AND NOT rolsuper AND pg_has_role(oid,'polis_queue_owner','USAGE')")"
[ "$(scalar t "SELECT count(*) FROM pg_class c, aclexplode(c.relacl) x WHERE c.oid='public.delphi_narrative_imports'::regclass AND x.grantee=0")" = 0 ] || fail "PUBLIC holds a table privilege"
[ "$(scalar t "SELECT count(*) FROM pg_attribute a, aclexplode(a.attacl) x WHERE a.attrelid='public.delphi_narrative_imports'::regclass AND x.grantee=0")" = 0 ] || fail "PUBLIC holds a column privilege"
# The rule server/__tests__/integration/delphi-job-table.test.ts holds for
# every Delphi and queue table.
[ "$(scalar t "SELECT count(*) FROM pg_class c, aclexplode(c.relacl) x WHERE c.relnamespace='public'::regnamespace AND c.relkind='r' AND (c.relname LIKE 'delphi\_%' OR c.relname LIKE 'polis\_queue\_%') AND x.grantee=0")" = 0 ] || fail "a delphi_ or polis_queue_ table granted to PUBLIC"
echo "PASS no other role (but the owner, roles that inherit it, and superusers) holds any privilege on the table or a column, and PUBLIC holds none; no delphi_ or polis_queue_ table is granted to PUBLIC"
echo "roles that can SELECT the table: $(readers t)"

# ------------------------------------------------------------- behaviour
psql_su -d t -f - > "$WORK/behaviour.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/behaviour.txt"; fail behaviour; }
\set ON_ERROR_STOP 1
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
-- A finished source job (a legacy import: succeeded, sealed digest, no run).
INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,output_manifest_digest)
 SELECT '00000000-0000-0000-0000-0000000000a1','t',max(zid),'full_pipeline','legacy_import','succeeded',sha256('source'::bytea) FROM conversations;
SELECT max(zid) AS z FROM conversations \gset
SELECT max(uid) AS u FROM users \gset
-- Each statement's outcome: 'ok', or the SQLSTATE it raised.
CREATE FUNCTION public.t_state(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;
CREATE TABLE public.t_out(k text PRIMARY KEY, v text);
GRANT ALL ON public.t_out TO PUBLIC;
-- The derived job of one key, admitted as the role (as the route does).
CREATE FUNCTION public.t_admit(k text,z integer) RETURNS uuid LANGUAGE sql AS $f$
 SELECT (public.pd_derived_admit('t',k,'00000000-0000-0000-0000-0000000000a1',z,
  jsonb_build_object('key',k,'source',jsonb_build_object('job_id','00000000-0000-0000-0000-0000000000a1')),repeat('c',40))->>'job_id')::uuid $f$;
SET ROLE polis_narrative_api;
-- One transaction, as the route: admit the derived job, then record who
-- imported it and the document.
BEGIN;
SELECT public.t_admit(repeat('ab',32),:z) AS j1 \gset
INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document)
 VALUES('t',:'j1',repeat('ab',32),:u,'{"results":[{"section":"intro"}]}');
COMMIT;
INSERT INTO public.t_out SELECT 'row', env||' '||(job_id=:'j1')::text||' '||import_key||' '||uid||' '||document||' '||(imported_at IS NOT NULL)::text
 FROM delphi_narrative_imports;
-- The identical insert again, as a retried request would make it.
INSERT INTO public.t_out SELECT 'again', public.t_state(format(
 'INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L) ON CONFLICT DO NOTHING',
 't',:'j1',repeat('ab',32),:u,'{"results":[{"section":"intro"}]}'));
-- Two more admitted jobs: k2 takes exactly 1 MiB; k3 stays without a row.
SELECT public.t_admit(repeat('cd',32),:z) AS j2 \gset
SELECT public.t_admit(repeat('ef',32),:z) AS j3 \gset
INSERT INTO public.t_out SELECT 'one mebibyte', public.t_state(format(
 'INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,repeat(%L,1048576))','t',:'j2',repeat('cd',32),:u,'x'));
INSERT INTO public.t_out SELECT 'refused '||n, public.t_state(q) FROM (VALUES
 ('a second row for a job', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j1',repeat('ef',32),:u,'d')),
 ('a second row for a key', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j3',repeat('ab',32),:u,'d')),
 ('a job that does not exist', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',gen_random_uuid(),repeat('ef',32),:u,'d')),
 ('a job of another env', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','u',:'j3',repeat('ef',32),:u,'d')),
 ('a document over 1 MiB', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,repeat(%L,1048577))','t',:'j3',repeat('ef',32),:u,'x')),
 ('a multibyte document over 1 MiB', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,repeat(chr(233),524289))','t',:'j3',repeat('ef',32),:u)),
 ('an empty document', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j3',repeat('ef',32),:u,'')),
 ('an upper-case key', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j3',repeat('EF',32),:u,'d')),
 ('a short key', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j3',repeat('ef',31),:u,'d')),
 ('uid 0', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,%s,%L)','t',:'j3',repeat('ef',32),0,'d')),
 ('a chosen imported_at', format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document,imported_at) VALUES(%L,%L,%L,%s,%L,now())','t',:'j3',repeat('ef',32),:u,'d')),
 ('update', 'UPDATE delphi_narrative_imports SET uid=uid'),
 ('update of the document', 'UPDATE delphi_narrative_imports SET document=document'),
 ('delete', 'DELETE FROM delphi_narrative_imports'),
 ('truncate', 'TRUNCATE delphi_narrative_imports')
) v(n,q);
RESET ROLE;
-- A role with no grant, and the queue executor (a Delphi worker's read of
-- the table needs a grant of its own, made with that worker's wiring).
SET ROLE t_none;
INSERT INTO public.t_out SELECT 'none select', public.t_state('SELECT 1 FROM delphi_narrative_imports');
INSERT INTO public.t_out SELECT 'none insert', public.t_state(format('INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES(%L,%L,%L,1,%L)','t',:'j3',repeat('ef',32),'d'));
RESET ROLE;
SET ROLE polis_queue_executor;
INSERT INTO public.t_out SELECT 'executor select', public.t_state('SELECT 1 FROM delphi_narrative_imports');
RESET ROLE;
INSERT INTO public.t_out SELECT 'rows', count(*)::text FROM delphi_narrative_imports;
INSERT INTO public.t_out SELECT 'j1', :'j1';
SQL
out() { scalar t "SELECT v FROM t_out WHERE k='$1'"; }
U="$(scalar t "SELECT max(uid) FROM users")"
AB="$(scalar t "SELECT repeat('ab',32)")"
[ "$(out row)" = "t true $AB $U {\"results\":[{\"section\":\"intro\"}]} true" ] || fail "the row read back: $(out row)"
[ "$(out again)" = ok ] && [ "$(scalar t "SELECT count(*) FROM delphi_narrative_imports WHERE job_id='$(out j1)'")" = 1 ] || fail "the identical insert: $(out again)"
echo "PASS as the narrative role, in one transaction, a derived job is admitted and its row inserted; the role reads it back exactly (env, job, key, uid, document, imported_at set); an identical insert with ON CONFLICT DO NOTHING adds nothing"
[ "$(out 'one mebibyte')" = ok ] || fail "a 1 MiB document: $(out 'one mebibyte')"
[ "$(scalar t "SELECT octet_length(document) FROM delphi_narrative_imports WHERE import_key=repeat('cd',32)")" = 1048576 ] || fail "the 1 MiB document's length"
echo "PASS a document of exactly 1 MiB (1048576 bytes) is accepted"
check_refused() { [ "$(out "refused $1")" = "$2" ] || fail "refused $1: got $(out "refused $1"), expected $2"; }
check_refused 'a second row for a job' 23505
check_refused 'a second row for a key' 23505
check_refused 'a job that does not exist' 23503
check_refused 'a job of another env' 23503
check_refused 'a document over 1 MiB' 23514
check_refused 'a multibyte document over 1 MiB' 23514
check_refused 'an empty document' 23514
check_refused 'an upper-case key' 23514
check_refused 'a short key' 23514
check_refused 'uid 0' 23514
check_refused 'a chosen imported_at' 42501
check_refused update 42501
check_refused 'update of the document' 42501
check_refused delete 42501
check_refused truncate 42501
[ "$(scalar t "SELECT count(*) FROM t_out WHERE k LIKE 'refused %'")" = 15 ] || fail "refusal count"
[ "$(out rows)" = 2 ] || fail "rows after the refusals: $(out rows)"
echo "PASS refused, as the narrative role: a second row for a job or a key (unique), a job that does not exist or is of another env (foreign key), a document over 1 MiB in bytes or empty, a key that is not 64 lowercase hex, uid 0 (checks), a chosen imported_at, UPDATE, DELETE and TRUNCATE (no privilege); 15 statements, nothing written"
[ "$(out 'none select')/$(out 'none insert')/$(out 'executor select')" = "42501/42501/42501" ] || fail "other roles: $(out 'none select')/$(out 'none insert')/$(out 'executor select')"
echo "PASS a role with no grant may neither read nor insert, and the queue executor may not read"
# A job with an import row cannot be deleted (the foreign key does not
# cascade, so the record of who imported is never erased silently): a job
# that nothing else names, with a row of its own, is refused deletion.
psql_su -d t >/dev/null <<SQL
INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,output_manifest_digest)
 SELECT '00000000-0000-0000-0000-0000000000a2','t',max(zid),'full_pipeline','legacy_import','succeeded',sha256('other'::bytea) FROM conversations;
INSERT INTO delphi_narrative_imports(env,job_id,import_key,uid,document) VALUES('t','00000000-0000-0000-0000-0000000000a2',repeat('12',32),$U,'d');
SQL
[ "$(scalar t "SELECT count(*) FROM delphi_narrative_imports")" = 3 ] || fail "the delete fixture's row"
GOT_DELETE="$(scalar t "SELECT public.t_state('DELETE FROM delphi_jobs WHERE job_id=''00000000-0000-0000-0000-0000000000a2''')")"
[ "$GOT_DELETE" = 23503 ] || fail "deleting a job with an import row: got $GOT_DELETE, expected 23503"
[ "$(scalar t "SELECT count(*) FROM delphi_narrative_imports")" = 3 ] && [ "$(scalar t "SELECT count(*) FROM delphi_jobs WHERE job_id='00000000-0000-0000-0000-0000000000a2'")" = 1 ] || fail "the job or its row after the refused delete"
echo "PASS a job with an import row cannot be deleted (23503, the foreign key does not cascade); the job and its row stay"

# ---------------------------------------------------------------------- down
# Refused while a row is stored, changing nothing.
if down t >/dev/null 2>"$WORK/down.err"; then fail "down ran while a row is stored"; fi
grep -q "delphi_narrative_imports has rows" "$WORK/down.err" || { cat "$WORK/down.err"; fail "down refusal reason"; }
[ "$(scalar t "SELECT count(*) FROM delphi_narrative_imports")" = 3 ] || fail "the refused down changed the rows"
echo "PASS the down refuses while a row is stored, and changes nothing"
psql_su -d postgres -c "DROP DATABASE t" >/dev/null
newdb f; up f; down f >/dev/null
[ "$(defs f)" = "$(defs m52)" ] || fail "function definitions after down"
[ "$(scalar f "SELECT to_regclass('public.delphi_narrative_imports') IS NULL")" = t ] || fail "the table after down"
[ -z "$(added f)" ] && [ -z "$(removed f)" ] || fail "the narrative role's privileges after down"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only f | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/f.dump"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only m52 | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/m52.dump"
diff -q "$WORK/m52.dump" "$WORK/f.dump" >/dev/null || { diff "$WORK/m52.dump" "$WORK/f.dump" | head -20; fail "schema after down"; }
echo "PASS the down restores every function definition, the narrative role's privileges and the whole schema dump (grants included) of a database migrated to 000052"
up f; down f >/dev/null; [ "$(defs f)" = "$(defs m52)" ] && [ "$(scalar f "SELECT to_regclass('public.delphi_narrative_imports') IS NULL")" = t ] || fail "second round"
echo "PASS up, down, up, down reproduces 000052"
psql_su -d postgres -c "DROP DATABASE f" >/dev/null

# --------------------------------------------------------------------- locks
# A conversation with a comment-priorities math row, so the participation-
# shaped statements below have rows to find (no vote or comment is written).
newdb l
psql_su -d l >/dev/null <<'SQL'
INSERT INTO users DEFAULT VALUES;
INSERT INTO conversations(owner) SELECT max(uid) FROM users;
INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) SELECT min(zid),'test','{"comment-priorities":{}}',0 FROM conversations;
SQL
# The migration's transaction held open after its last statement: its COMMIT
# waits until a session named mig53-release connects (at most 60 s, then it
# fails and nothing commits), while another session takes the locks a vote, a
# comment, a participant, a conversation and an account write take (NOWAIT:
# any conflict is an error, nothing is written), updates the conversation row
# as a vote does (modified), runs the next-comment reads, and shows that a
# delphi_jobs writer would wait, each with a 1 s lock_timeout; that session
# ends by asserting the migration is still in its transaction, holding its
# lock on delphi_jobs, with its table not yet visible, so the statements
# before it ran while the migration was open. The held copy resets its role
# before it waits, so it sees the release session (a role change releases no
# lock).
[ "$(grep -c '^COMMIT;$' "$HERE/$UP")" = 1 ] && [ "$(tail -1 "$HERE/$UP")" = "COMMIT;" ] || fail "the up does not end with its only COMMIT"
sed '$d' "$HERE/$UP" > "$WORK/held.sql"
cat >> "$WORK/held.sql" <<'SQL'
RESET ROLE;
DO $$ BEGIN
 FOR i IN 1..1200 LOOP
  PERFORM pg_stat_clear_snapshot();
  IF EXISTS(SELECT FROM pg_stat_activity WHERE application_name='mig53-release') THEN RETURN; END IF;
  PERFORM pg_sleep(0.05);
 END LOOP;
 RAISE EXCEPTION 'the held migration was never released';
END $$;
COMMIT;
SQL
docker cp "$WORK/held.sql" "$CONTAINER":/tmp/held.sql
docker exec -e PGAPPNAME=mig53 "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d l -f /tmp/held.sql >/dev/null &
MIG=$!
held() { scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig53' AND state='active' AND query LIKE '%mig53-release%'"; }
for _ in $(seq 1 100); do [ "$(held)" = 1 ] && break; sleep 0.1; done
[ "$(held)" = 1 ] || fail "the held migration did not reach its last statement"
psql_su -d l -At <<'SQL' | tee "$WORK/held-locks.txt"
SELECT 'migration holds: '||COALESCE(string_agg(c.relname||' '||l.mode,', ' ORDER BY c.relname,l.mode),'nothing on these tables')
 FROM pg_locks l JOIN pg_class c ON c.oid=l.relation JOIN pg_stat_activity a ON a.pid=l.pid
 WHERE a.application_name='mig53' AND l.granted AND c.relname IN ('votes','comments','participants','conversations','users','math_main',
  'delphi_jobs','delphi_job_aliases','delphi_job_inputs','delphi_entitlements','delphi_result_catalog','polis_queue_jobs');
SQL
if grep -qE '(^|[ ,])(votes|comments|participants|conversations|users) ' "$WORK/held-locks.txt"; then fail "the migration holds a lock on votes, comments, participants, conversations or users"; fi
psql_su -d l -At <<'SQL' | tee "$WORK/participation.txt"
SET lock_timeout='1s'; SET statement_timeout='2s';
BEGIN; LOCK TABLE votes IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE comments IN ROW EXCLUSIVE MODE NOWAIT;
LOCK TABLE participants IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE conversations IN ROW EXCLUSIVE MODE NOWAIT;
LOCK TABLE users IN ROW EXCLUSIVE MODE NOWAIT; ROLLBACK;
UPDATE conversations SET modified=modified WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM (SELECT data->'comment-priorities' FROM math_main WHERE zid=(SELECT min(zid) FROM conversations) AND math_env='test') x;
SELECT count(*) FROM comments WHERE zid=(SELECT min(zid) FROM conversations) AND active;
SELECT count(*) FROM votes WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM delphi_jobs;
SELECT 'participation path answered';
CREATE TEMP TABLE t_w(v text);
DO $$ BEGIN
 BEGIN
  LOCK TABLE delphi_jobs IN ROW EXCLUSIVE MODE NOWAIT;
  INSERT INTO t_w VALUES('no');
 EXCEPTION WHEN lock_not_available THEN INSERT INTO t_w VALUES('yes');
 END;
END $$;
SELECT 'delphi_jobs writer would wait: '||v FROM t_w;
SELECT 'migration still open: '||count(*) FROM pg_stat_activity a
 JOIN pg_locks k ON k.pid=a.pid AND k.granted AND k.relation='public.delphi_jobs'::regclass AND k.mode='ShareRowExclusiveLock'
 WHERE a.application_name='mig53' AND a.state='active' AND a.xact_start IS NOT NULL AND a.query LIKE '%mig53-release%';
SELECT 'table visible: '||count(*) FROM pg_class WHERE relname='delphi_narrative_imports' AND relnamespace='public'::regnamespace;
SQL
grep -qx "participation path answered" "$WORK/participation.txt" || fail "a participation statement waited"
grep -qx "delphi_jobs writer would wait: yes" "$WORK/participation.txt" || fail "a delphi_jobs writer did not wait: the migration's lock is not the one its header states"
grep -qx "migration still open: 1" "$WORK/participation.txt" || fail "the migration's transaction was not open after the participation statements"
grep -qx "table visible: 0" "$WORK/participation.txt" || fail "the migration's table was visible before it committed"
docker exec -e PGAPPNAME=mig53-release "$CONTAINER" psql -X -q -U postgres -d l -c "SELECT pg_sleep(1)" >/dev/null
wait $MIG || fail "the held migration failed"
[ "$(scalar l "SELECT to_regclass('public.delphi_narrative_imports') IS NOT NULL")" = t ] || fail "the held migration did not commit"
echo "PASS while the migration is open (asserted after the last statement: in its transaction, holding SHARE ROW EXCLUSIVE on delphi_jobs, its table not yet visible), vote, comment, participant, conversation and account writes take their locks NOWAIT, a conversation row updates and the next-comment reads answer; only a Delphi job writer waits"
psql_su -d postgres -c "DROP DATABASE l" >/dev/null

# ------------------------------------ as a migrating login without superuser
# Production applies migrations as a login that is not a superuser. A GRANT
# by a login that may not give the privilege only warns and grants nothing (a
# REVOKE likewise), so here the chain through 000052, the up and the down are
# applied by such a login (CREATEROLE, owner of its database, as the Rust
# API's migrated-database tests apply the release), any warning fails, and
# the narrative role's added privileges are compared with the expected list.
# The cluster's roles, the narrative role included, exist from the apply
# above (m52 still holds grants to them, so they are not dropped here).
psql_su -d postgres -c "CREATE ROLE t_migrator LOGIN CREATEROLE" >/dev/null
psql_su -d postgres -c "CREATE DATABASE n OWNER t_migrator" >/dev/null
# A creator holds ADMIN on what it creates, neither inheriting nor SET
# (PostgreSQL 16 and later), so the login is given exactly that on each
# existing role, and the chain's own grants decide the rest, as on a first
# apply (as test_000052.sh).
for r in $(scalar postgres "SELECT rolname FROM pg_roles WHERE NOT rolcanlogin AND rolname NOT LIKE 'pg\_%' AND rolname<>'t_none' ORDER BY 1"); do
  psql_su -d postgres -c "GRANT $r TO t_migrator WITH ADMIN TRUE, INHERIT FALSE, SET FALSE" >/dev/null
done
psql_mig() { docker exec -i "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U t_migrator "$@"; }
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000053_*) continue;; esac
  psql_mig -d n -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_mig -d n -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f as the migrating login"; }
done < "$HERE/release.txt"
[ "$(scalar n "SELECT rolsuper::text||rolcreaterole::text FROM pg_roles WHERE rolname='t_migrator'")" = falsetrue ] || fail "the migrating login is a superuser or lacks CREATEROLE"
privs n > "$WORK/privs-n-before.txt"; DEFS_N="$(defs n)"
psql_mig -d n -f - < "$HERE/$UP" >/dev/null 2>"$WORK/up-mig.err" || { cat "$WORK/up-mig.err"; fail "the up as the migrating login"; }
if grep -q WARNING "$WORK/up-mig.err"; then cat "$WORK/up-mig.err"; fail "the up warned as the migrating login (a GRANT that grants nothing)"; fi
echo "owner: $(scalar n "SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid='public.delphi_narrative_imports'::regclass")"
echo "roles that can SELECT the table (applied as the migrating login): $(readers n)"
privs n > "$WORK/privs-n-after.txt"
GOT_ADDED="$(LC_ALL=C comm -13 "$WORK/privs-n-before.txt" "$WORK/privs-n-after.txt")"
[ "$GOT_ADDED" = "$EXPECTED_ADDED" ] || { echo "$GOT_ADDED"; fail "the narrative role's added privileges after the up as the migrating login"; }
[ -z "$(LC_ALL=C comm -23 "$WORK/privs-n-before.txt" "$WORK/privs-n-after.txt")" ] || fail "the narrative role lost a privilege as the migrating login"
echo "PASS as a migrating login that is not a superuser (CREATEROLE, owner of its database): the up applies with no warning and the narrative role gains exactly the expected privileges"
psql_mig -d n -f - < "$HERE/$DOWN" >/dev/null 2>"$WORK/down-mig.err" || { cat "$WORK/down-mig.err"; fail "the down as the migrating login"; }
if grep -q WARNING "$WORK/down-mig.err"; then cat "$WORK/down-mig.err"; fail "the down warned as the migrating login"; fi
[ "$(scalar n "SELECT to_regclass('public.delphi_narrative_imports') IS NULL")" = t ] || fail "the down as the migrating login left the table"
privs n > "$WORK/privs-n-down.txt"
cmp -s "$WORK/privs-n-before.txt" "$WORK/privs-n-down.txt" && [ "$(defs n)" = "$DEFS_N" ] || fail "the down as the migrating login: privileges or function definitions"
echo "PASS the down, as the same login, applies with no warning, drops the table and restores the narrative role's privileges and every function definition"
echo "ALL CHECKS DONE"
