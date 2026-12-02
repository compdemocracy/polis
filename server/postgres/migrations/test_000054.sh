#!/usr/bin/env bash
#
# Acceptance test for 000054_add_narrative_credentials.sql and its reversal
# down/000054_drop_narrative_credentials.sql.
#
# Stands up a throwaway postgres:17 (docker run, removed on exit), applies the
# released chain through 000052 with psql -f into a template database, and
# checks, each printed as "PASS <name>":
#   the new role (no login, no attribute, marked as created by this file, a
#   member of nothing); the two tables' columns, types and nullability; their
#   CHECKs (a revoked key holds no ciphertext, an active key holds some, the
#   hint is one to four characters, the ceiling is positive, names are
#   lowercase shapes, not lists); the privileges each role gains, compared with
#   a role that has none and with the narrative role before the file: exactly
#   the ones granted here and nothing else; as polis_narrative_api: a key is
#   added, listed without its ciphertext, revoked with its ciphertext set to
#   NULL, an event added, and everything else refused (reading the ciphertext,
#   changing the key's owner, provider, hint or ceiling, deleting a key,
#   reading, changing or deleting an event, votes, comments, participants,
#   users); as polis_narrative_worker: the ciphertext read, a key marked dead,
#   an event added, and everything else refused (changing the ciphertext,
#   adding or deleting a key, reading, changing or deleting an event, votes,
#   comments, participants, users); deleting an account deletes its keys and
#   keeps its events with no account named; no function definition changes;
#   the down (refused while a key or an event is stored; afterwards every
#   public function definition and the whole schema dump equal a database
#   migrated to 000052; a role that existed before is kept, with the grants
#   revoked); the locks at deploy: while the migration's transaction is held
#   open (it waits at its end until the test releases it, and is asserted still
#   open, its lock on users held and its tables not yet visible, after the
#   last participation statement), the locks a vote, a comment, a participant
#   and a conversation write take (NOWAIT; no vote or comment is written), a
#   participant insert, an UPDATE of a conversation row and the next-comment
#   reads all answer, and a write to users waits, as the header says; beside an
#   open transaction that wrote users, the file gives up after its 200 ms
#   lock_timeout with nothing changed; and, as production applies migrations,
#   the chain, the up and the down applied by a login that is not a
#   superuser, with no warning and exactly the expected privileges.
#
# Shell rather than jest or pytest because the checks need concurrent
# sessions against one isolated cluster, as test_000052.sh. Needs only docker.
#
# Usage:  bash server/postgres/migrations/test_000054.sh
#   CONTAINER (default polis-test-000054) and PORT (default 48154) may be set.
#   Exit 0 iff every check passes.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONTAINER="${CONTAINER:-polis-test-000054}"
PORT="${PORT:-48154}"
UP="000054_add_narrative_credentials.sql"
DOWN="down/000054_drop_narrative_credentials.sql"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/test-000054.XXXXXX")"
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
# release.txt except the three observation-only entries (never executed) and
# this file.
psql_su -d postgres -c "CREATE DATABASE m52" >/dev/null
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000054_*) continue;; esac
  psql_su -d m52 -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_su -d m52 -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f"; }
done < "$HERE/release.txt"
echo "chain applied through 000052"
grep -qx "$UP" "$HERE/release.txt" || fail "release.txt does not list $UP"
[ "$(scalar m52 "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_api'")" = 1 ] || fail "000052's role is missing from the chain"
newdb() { psql_su -d postgres -c "CREATE DATABASE $1 TEMPLATE m52" >/dev/null; }
up() { psql_su -d "$1" -f - < "$HERE/$UP" >/dev/null; }
down() { psql_su -d "$1" -f - < "$HERE/$DOWN"; }
defs() { scalar "$1" "SELECT p.oid::regprocedure::text||E'\t'||md5(pg_get_functiondef(p.oid)) FROM pg_proc p WHERE p.pronamespace='public'::regnamespace AND p.prokind='f' ORDER BY 1"; }

# Every privilege a role holds on the public schema's tables, views, columns,
# functions, sequences and the schema itself, one line each. Compared with a
# role that was granted nothing, what is left is what has been granted.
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
SELECT x FROM (SELECT x FROM pg_temp.privs(:'r') x EXCEPT SELECT x FROM pg_temp.privs('t_none') x) s ORDER BY x COLLATE "C";
SQL
privs() { psql_su -d "$1" -At -v r="$2" -f - < "$WORK/privs.sql"; }
psql_su -d postgres -c "CREATE ROLE t_none NOLOGIN" >/dev/null
EXPECTED_WORKER="column narrative_credential_events.actor INSERT
column narrative_credential_events.created_at INSERT
column narrative_credential_events.credential_id INSERT
column narrative_credential_events.event INSERT
column narrative_credential_events.event_id INSERT
column narrative_credential_events.job_id INSERT
column narrative_credential_events.provider_request_id INSERT
column narrative_credential_events.uid INSERT
column narrative_credentials.created_at SELECT
column narrative_credentials.credential_id SELECT
column narrative_credentials.hint SELECT
column narrative_credentials.monthly_ceiling_cents SELECT
column narrative_credentials.owner_uid SELECT
column narrative_credentials.provider SELECT
column narrative_credentials.sealed SELECT
column narrative_credentials.sealing_key_ref SELECT
column narrative_credentials.status SELECT
column narrative_credentials.status UPDATE
column narrative_credentials.status_at SELECT
column narrative_credentials.status_at UPDATE
table narrative_credential_events INSERT
table narrative_credentials SELECT"
# What polis_narrative_api gains: every line it holds after the file that it
# did not hold before. Note: no "narrative_credentials.sealed SELECT".
EXPECTED_API_GAIN="column narrative_credential_events.actor INSERT
column narrative_credential_events.created_at INSERT
column narrative_credential_events.credential_id INSERT
column narrative_credential_events.event INSERT
column narrative_credential_events.event_id INSERT
column narrative_credential_events.job_id INSERT
column narrative_credential_events.provider_request_id INSERT
column narrative_credential_events.uid INSERT
column narrative_credentials.created_at INSERT
column narrative_credentials.created_at SELECT
column narrative_credentials.credential_id INSERT
column narrative_credentials.credential_id SELECT
column narrative_credentials.hint INSERT
column narrative_credentials.hint SELECT
column narrative_credentials.monthly_ceiling_cents INSERT
column narrative_credentials.monthly_ceiling_cents SELECT
column narrative_credentials.owner_uid INSERT
column narrative_credentials.owner_uid SELECT
column narrative_credentials.provider INSERT
column narrative_credentials.provider SELECT
column narrative_credentials.sealed INSERT
column narrative_credentials.sealed UPDATE
column narrative_credentials.sealing_key_ref INSERT
column narrative_credentials.sealing_key_ref SELECT
column narrative_credentials.status INSERT
column narrative_credentials.status SELECT
column narrative_credentials.status UPDATE
column narrative_credentials.status_at INSERT
column narrative_credentials.status_at SELECT
column narrative_credentials.status_at UPDATE
table narrative_credential_events INSERT
table narrative_credentials INSERT"
api_gain() { comm -13 <(privs m52 polis_narrative_api | LC_ALL=C sort) <(privs "$1" polis_narrative_api | LC_ALL=C sort); }
api_loss() { comm -23 <(privs m52 polis_narrative_api | LC_ALL=C sort) <(privs "$1" polis_narrative_api | LC_ALL=C sort); }

# ---------------------------------------------------------------- the role
newdb t; up t
[ "$(scalar t "SELECT rolcanlogin::text||rolsuper::text||rolcreaterole::text||rolcreatedb::text||rolreplication::text||rolbypassrls::text||rolinherit::text FROM pg_roles WHERE rolname='polis_narrative_worker'")" = falsefalsefalsefalsefalsefalsetrue ] \
  || fail "polis_narrative_worker is not a plain role without login"
[ "$(scalar t "SELECT shobj_description(oid,'pg_authid') FROM pg_roles WHERE rolname='polis_narrative_worker'")" = "created by migration 000054_add_narrative_credentials" ] \
  || fail "the role is not marked as created by this file"
[ "$(scalar t "SELECT count(*) FROM pg_auth_members m JOIN pg_roles r ON r.oid=m.member OR r.oid=m.roleid WHERE r.rolname='polis_narrative_worker'")" = 0 ] \
  || fail "the role is a member of a role, or has a member"
echo "PASS polis_narrative_worker exists without login or any attribute, marked as this file's, a member of nothing"

# ---------------------------------------------------------------- the tables
COLS="$(scalar t "SELECT string_agg(table_name||'.'||column_name||' '||udt_name||' '||is_nullable,E'\n' ORDER BY table_name,ordinal_position) FROM information_schema.columns WHERE table_schema='public' AND table_name IN ('narrative_credentials','narrative_credential_events')")"
[ "$COLS" = "narrative_credential_events.event_id int8 NO
narrative_credential_events.credential_id uuid NO
narrative_credential_events.uid int4 YES
narrative_credential_events.event text NO
narrative_credential_events.actor text NO
narrative_credential_events.job_id uuid YES
narrative_credential_events.provider_request_id text YES
narrative_credential_events.created_at timestamptz NO
narrative_credentials.credential_id uuid NO
narrative_credentials.owner_uid int4 NO
narrative_credentials.provider text NO
narrative_credentials.sealed bytea YES
narrative_credentials.sealing_key_ref text NO
narrative_credentials.hint text NO
narrative_credentials.status text NO
narrative_credentials.monthly_ceiling_cents int4 NO
narrative_credentials.created_at timestamptz NO
narrative_credentials.status_at timestamptz NO" ] || { echo "$COLS"; fail "the tables' columns"; }
[ "$(scalar t "SELECT count(*) FROM information_schema.columns WHERE table_schema='public' AND table_name IN ('narrative_credentials','narrative_credential_events') AND udt_name='bytea'")" = 1 ] \
  || fail "a bytea column other than sealed"
[ "$(scalar t "SELECT string_agg(conrelid::regclass::text||' '||confrelid::regclass::text||' '||confdeltype::text,',' ORDER BY conrelid::regclass::text) FROM pg_constraint WHERE contype='f' AND conrelid IN ('public.narrative_credentials'::regclass,'public.narrative_credential_events'::regclass)")" \
  = "narrative_credential_events users n,narrative_credentials users c" ] || fail "the foreign keys: a key's owner cascades, an event's account is set null, nothing references the keys"
[ "$(scalar t "SELECT count(*) FROM pg_trigger WHERE NOT tgisinternal AND tgrelid IN ('public.narrative_credentials'::regclass,'public.narrative_credential_events'::regclass)")/$(scalar t "SELECT count(*) FROM pg_rewrite WHERE ev_class IN ('public.narrative_credentials'::regclass,'public.narrative_credential_events'::regclass)")" = 0/0 ] \
  || fail "a trigger or a rule on the new tables"
echo "PASS the two tables: their columns, types and nullability; sealed is the only bytea; a key's owner cascades on delete, an event's account is set null, nothing references the keys (the history outlives them); no trigger or rule"

psql_su -d t -At -f - > "$WORK/checks.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/checks.txt"; fail checks; }
\set ON_ERROR_STOP 1
INSERT INTO users DEFAULT VALUES;
SELECT max(uid) AS u FROM users \gset
CREATE FUNCTION pg_temp.t_check(q text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN false; EXCEPTION WHEN check_violation THEN RETURN true; END $$;
CREATE TEMP TABLE t_c(q text, refused boolean);
INSERT INTO t_c SELECT q, pg_temp.t_check(q) FROM unnest(ARRAY[
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'',''k'',''abcd'',''revoked'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',NULL,''k'',''abcd'',''active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'',''k'',''abcde'',''active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'',''k'','''',''active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'',''k'',''abcd'',''active'',0)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''Anthropic'',''\x01'',''k'',''abcd'',''active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'',''k'',''abcd'',''Active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x'',''k'',''abcd'',''active'',10)',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),'||:u||',''anthropic'',''\x01'','''',''abcd'',''active'',10)',
 'INSERT INTO narrative_credential_events(credential_id,uid,event,actor) VALUES(gen_random_uuid(),'||:u||',''Added'',''owner'')',
 'INSERT INTO narrative_credential_events(credential_id,uid,event,actor) VALUES(gen_random_uuid(),'||:u||',''added'',''the owner'')',
 'INSERT INTO narrative_credential_events(credential_id,uid,event,actor,provider_request_id) VALUES(gen_random_uuid(),'||:u||',''added'',''owner'','''')'
]) q;
-- Accepted: a provider and a status this file never names (no list).
INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents)
 VALUES(gen_random_uuid(),:u,'openrouter','\x01','k','wxyz','paused_out_of_funds',10);
SELECT 'not refused: '||q FROM t_c WHERE NOT refused;
SELECT 'refused: '||count(*) FROM t_c WHERE refused;
SQL
if grep -q '^not refused' "$WORK/checks.txt"; then cat "$WORK/checks.txt"; fail "a CHECK"; fi
grep -qx 'refused: 12' "$WORK/checks.txt" || { cat "$WORK/checks.txt"; fail "CHECK count"; }
echo "PASS the CHECKs refuse a revoked key holding ciphertext, an active key without it, empty ciphertext, a hint of five characters or none, a ceiling of 0, an empty sealing key reference, names that are not lowercase shapes, an empty provider request id (12 statements); a provider and a status the file never names are accepted"

# ----------------------------------------------------------- privileges
GOT="$(privs t polis_narrative_worker)"
[ "$GOT" = "$EXPECTED_WORKER" ] || { echo "$GOT"; fail "polis_narrative_worker's privileges beyond a role with none"; }
echo "PASS polis_narrative_worker's privileges are exactly: SELECT on narrative_credentials (sealed included), UPDATE (status, status_at) of it, INSERT on narrative_credential_events; nothing else"
GOT="$(api_gain t)"
[ "$GOT" = "$EXPECTED_API_GAIN" ] || { echo "$GOT"; fail "what polis_narrative_api gains"; }
[ -z "$(api_loss t)" ] || { api_loss t; fail "polis_narrative_api lost a privilege"; }
echo "PASS polis_narrative_api gains exactly: INSERT on narrative_credentials, UPDATE (status, status_at, sealed), SELECT of every column but sealed, INSERT on narrative_credential_events; it loses nothing"
# PostgreSQL's built-in pg_read_all_data reads every table; any login a
# deployment grants it (or makes superuser) can read the ciphertext too, which
# is why the sealing key, not the database, is what keeps a key closed.
READERS="$(scalar t "SELECT string_agg(rolname,',' ORDER BY rolname) FROM pg_roles r WHERE NOT r.rolsuper AND r.rolname NOT LIKE 'pg\_%' AND has_column_privilege(r.oid,'public.narrative_credentials','sealed','SELECT')")"
[ "$READERS" = polis_narrative_worker ] || fail "roles that read the ciphertext: $READERS"
echo "PASS no role but polis_narrative_worker may read the ciphertext (beside a superuser and PostgreSQL's built-in pg_read_all_data, which read every table)"

# ------------------------------------------------------------- behaviour
psql_su -d t -f - > "$WORK/behaviour.txt" 2>&1 <<'SQL' || { tail -25 "$WORK/behaviour.txt"; fail behaviour; }
\set ON_ERROR_STOP 1
INSERT INTO users DEFAULT VALUES;
SELECT max(uid) AS u FROM users \gset
INSERT INTO conversations(owner) VALUES(:u);
CREATE FUNCTION public.t_refused(q text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN EXECUTE q; RETURN false; EXCEPTION WHEN insufficient_privilege THEN RETURN true; END $$;
CREATE TABLE public.t_out(k text PRIMARY KEY, v text);
GRANT ALL ON public.t_out TO PUBLIC;
-- The narrative routes: add two keys, list them, revoke one, add events.
SET ROLE polis_narrative_api;
INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents)
 VALUES('00000000-0000-0000-0000-0000000000c1',:u,'anthropic','\xc1c1','kms:test','ab12','active',25),
       ('00000000-0000-0000-0000-0000000000c2',:u,'anthropic','\xc2c2','kms:test','cd34','active',25);
INSERT INTO narrative_credential_events(credential_id,uid,event,actor)
 VALUES('00000000-0000-0000-0000-0000000000c1',:u,'added','owner'),('00000000-0000-0000-0000-0000000000c2',:u,'added','owner');
INSERT INTO public.t_out SELECT 'api list', string_agg(provider||' '||hint||' '||status||' '||monthly_ceiling_cents,';' ORDER BY credential_id)
 FROM narrative_credentials WHERE owner_uid=:u;
UPDATE narrative_credentials SET status='revoked',sealed=NULL,status_at=clock_timestamp()
 WHERE credential_id='00000000-0000-0000-0000-0000000000c1' AND owner_uid=:u;
INSERT INTO narrative_credential_events(credential_id,uid,event,actor) VALUES('00000000-0000-0000-0000-0000000000c1',:u,'revoked','owner');
INSERT INTO public.t_out SELECT 'refused api '||q, public.t_refused(q)::text FROM unnest(ARRAY[
 'SELECT sealed FROM narrative_credentials LIMIT 1',
 'SELECT * FROM narrative_credentials LIMIT 1',
 'SELECT 1 FROM narrative_credentials WHERE sealed IS NOT NULL',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),1,''anthropic'',''\x01'',''k'',''abcd'',''active'',1) RETURNING sealed',
 'UPDATE narrative_credentials SET owner_uid=owner_uid',
 'UPDATE narrative_credentials SET provider=provider',
 'UPDATE narrative_credentials SET hint=hint',
 'UPDATE narrative_credentials SET monthly_ceiling_cents=monthly_ceiling_cents',
 'UPDATE narrative_credentials SET sealing_key_ref=sealing_key_ref',
 'DELETE FROM narrative_credentials',
 'TRUNCATE narrative_credentials',
 'SELECT 1 FROM narrative_credential_events LIMIT 1',
 'UPDATE narrative_credential_events SET event=event',
 'DELETE FROM narrative_credential_events',
 'TRUNCATE narrative_credential_events',
 'SELECT 1 FROM votes LIMIT 1',
 'SELECT 1 FROM comments LIMIT 1',
 'SELECT 1 FROM participants LIMIT 1',
 'SELECT 1 FROM users LIMIT 1',
 'LOCK TABLE votes IN ROW EXCLUSIVE MODE',
 'LOCK TABLE users IN ROW EXCLUSIVE MODE'
]) q;
RESET ROLE;
-- The narrative worker: read the ciphertext, mark a key dead, add an event.
SET ROLE polis_narrative_worker;
INSERT INTO public.t_out SELECT 'worker read', string_agg(status||' '||COALESCE(encode(sealed,'hex'),'null'),';' ORDER BY credential_id)
 FROM narrative_credentials WHERE owner_uid=:u;
UPDATE narrative_credentials SET status='dead',status_at=clock_timestamp() WHERE credential_id='00000000-0000-0000-0000-0000000000c2';
INSERT INTO narrative_credential_events(credential_id,uid,event,actor,job_id,provider_request_id)
 VALUES('00000000-0000-0000-0000-0000000000c2',:u,'rejected','worker','00000000-0000-0000-0000-0000000000d1','req_test');
INSERT INTO public.t_out SELECT 'refused worker '||q, public.t_refused(q)::text FROM unnest(ARRAY[
 'UPDATE narrative_credentials SET sealed=NULL',
 'UPDATE narrative_credentials SET owner_uid=owner_uid',
 'UPDATE narrative_credentials SET hint=hint',
 'INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents) VALUES(gen_random_uuid(),1,''anthropic'',''\x01'',''k'',''abcd'',''active'',1)',
 'DELETE FROM narrative_credentials',
 'TRUNCATE narrative_credentials',
 'SELECT 1 FROM narrative_credential_events LIMIT 1',
 'UPDATE narrative_credential_events SET event=event',
 'DELETE FROM narrative_credential_events',
 'SELECT 1 FROM votes LIMIT 1',
 'SELECT 1 FROM comments LIMIT 1',
 'SELECT 1 FROM participants LIMIT 1',
 'SELECT 1 FROM users LIMIT 1',
 'SELECT 1 FROM conversations LIMIT 1',
 'SELECT 1 FROM delphi_jobs LIMIT 1',
 'LOCK TABLE votes IN ROW EXCLUSIVE MODE'
]) q;
RESET ROLE;
INSERT INTO public.t_out SELECT 'after', string_agg(status||' '||COALESCE(encode(sealed,'hex'),'null'),';' ORDER BY credential_id) FROM narrative_credentials WHERE owner_uid=:u;
INSERT INTO public.t_out SELECT 'events', string_agg(credential_id::text||' '||event||' '||actor||' '||COALESCE(job_id::text,'-')||' '||COALESCE(provider_request_id,'-'),';' ORDER BY event_id) FROM narrative_credential_events;
-- Deleting the account deletes its keys and keeps its events, with no account named.
DELETE FROM conversations WHERE owner=:u;
DELETE FROM users WHERE uid=:u;
INSERT INTO public.t_out SELECT 'deleted keys', count(*)::text FROM narrative_credentials WHERE owner_uid=:u;
INSERT INTO public.t_out SELECT 'deleted events', count(*)||' '||count(uid)||' '||count(DISTINCT credential_id) FROM narrative_credential_events;
SQL
out() { scalar t "SELECT v FROM t_out WHERE k='$1'"; }
[ "$(out 'api list')" = "anthropic ab12 active 25;anthropic cd34 active 25" ] || fail "the routes' list: $(out 'api list')"
[ "$(out 'worker read')" = "revoked null;active c2c2" ] || fail "the worker's read: $(out 'worker read')"
[ "$(out after)" = "revoked null;dead c2c2" ] || fail "after: $(out after)"
[ "$(out events)" = "00000000-0000-0000-0000-0000000000c1 added owner - -;00000000-0000-0000-0000-0000000000c2 added owner - -;00000000-0000-0000-0000-0000000000c1 revoked owner - -;00000000-0000-0000-0000-0000000000c2 rejected worker 00000000-0000-0000-0000-0000000000d1 req_test" ] \
  || fail "events: $(out events)"
echo "PASS as polis_narrative_api: two keys added, listed (provider, hint, status, ceiling) without their ciphertext, one revoked with its ciphertext set to NULL, events added; as polis_narrative_worker: the ciphertext of the active key read, the key marked dead, an event added with its job and provider request id"
NOT_REFUSED="$(scalar t "SELECT string_agg(k,E'\n') FROM t_out WHERE k LIKE 'refused %' AND v<>'true'")"
[ -z "$NOT_REFUSED" ] || { echo "$NOT_REFUSED"; fail "a role was not refused"; }
[ "$(scalar t "SELECT count(*) FROM t_out WHERE k LIKE 'refused api %'")/$(scalar t "SELECT count(*) FROM t_out WHERE k LIKE 'refused worker %'")" = 21/16 ] || fail "refusal count"
echo "PASS polis_narrative_api is refused reading the ciphertext (directly, through SELECT *, a WHERE or RETURNING), changing a key's owner, provider, hint, ceiling or sealing key, deleting or truncating keys, reading, changing or deleting events, votes, comments, participants and users (21 statements); polis_narrative_worker is refused changing the ciphertext, owner or hint, adding, deleting or truncating keys, reading, changing or deleting events, votes, comments, participants, users, conversations and delphi_jobs (16 statements)"
[ "$(out 'deleted keys')" = 0 ] && [ "$(out 'deleted events')" = "4 0 2" ] || fail "account deletion: $(out 'deleted keys') / $(out 'deleted events')"
echo "PASS deleting an account deletes its keys and keeps its four events, credential ids kept, with no account named"

# ------------------------------------------- functions changed, and nothing else
newdb f; up f
[ "$(defs f)" = "$(defs m52)" ] || fail "a function definition changed"
echo "PASS no function definition changes"

# ---------------------------------------------------------------------- down
psql_su -d postgres -c "DROP DATABASE t" >/dev/null
newdb h; up h
psql_su -d h >/dev/null <<'SQL'
INSERT INTO users DEFAULT VALUES;
INSERT INTO narrative_credentials(credential_id,owner_uid,provider,sealed,sealing_key_ref,hint,status,monthly_ceiling_cents)
 SELECT gen_random_uuid(),max(uid),'anthropic','\x01','k','abcd','active',1 FROM users;
SQL
if down h >/dev/null 2>"$WORK/down.err"; then fail "down ran while a key is stored"; fi
grep -q "narrative_credentials holds a key" "$WORK/down.err" || { cat "$WORK/down.err"; fail "down refusal reason (key)"; }
psql_su -d h -c "DELETE FROM narrative_credentials; INSERT INTO narrative_credential_events(credential_id,event,actor) VALUES(gen_random_uuid(),'added','owner')" >/dev/null
if down h >/dev/null 2>"$WORK/down.err"; then fail "down ran while an event is stored"; fi
grep -q "narrative_credential_events holds an event" "$WORK/down.err" || { cat "$WORK/down.err"; fail "down refusal reason (event)"; }
[ "$(scalar h "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_worker'")/$(scalar h "SELECT count(*) FROM narrative_credential_events")" = 1/1 ] || fail "a refused down changed something"
echo "PASS the down refuses while a key is stored, and while an event is stored, and changes nothing"
psql_su -d postgres -c "DROP DATABASE h" >/dev/null
down f >/dev/null
[ "$(defs f)" = "$(defs m52)" ] || fail "function definitions after down"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only f | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/f.dump"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only m52 | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/m52.dump"
diff -q "$WORK/m52.dump" "$WORK/f.dump" >/dev/null || { diff "$WORK/m52.dump" "$WORK/f.dump" | head -20; fail "schema after down"; }
[ "$(scalar f "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_worker'")" = 0 ] || fail "role after down"
echo "PASS the down restores every function definition and the whole schema dump (grants included) of a database migrated to 000052, and drops the role"
up f; down f >/dev/null; [ "$(defs f)" = "$(defs m52)" ] || fail "second round"
docker exec "$CONTAINER" pg_dump -U postgres --schema-only f | grep -Ev 'restrict [A-Za-z0-9]+$' > "$WORK/f.dump"
diff -q "$WORK/m52.dump" "$WORK/f.dump" >/dev/null || fail "schema after the second round"
echo "PASS up, down, up, down reproduces 000052"
psql_su -d postgres -c "DROP DATABASE f" >/dev/null
# A role that existed before the up is kept by the down, with none of the
# up's grants; only a role the up created (and marked) is dropped.
psql_su -d postgres -c "CREATE ROLE polis_narrative_worker NOLOGIN" >/dev/null
newdb g; up g
[ "$(privs g polis_narrative_worker)" = "$EXPECTED_WORKER" ] || fail "grants to a role that existed before"
down g >/dev/null
[ "$(scalar g "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_worker'")" = 1 ] || fail "down dropped a role it did not create"
[ -z "$(privs g polis_narrative_worker)" ] || { privs g polis_narrative_worker; fail "grants left on a kept role"; }
[ "$(scalar g "SELECT has_schema_privilege('polis_narrative_worker','public','USAGE')::text")" = "$(scalar g "SELECT has_schema_privilege('t_none','public','USAGE')::text")" ] || fail "schema grant left on a kept role"
echo "PASS the down keeps a role that existed before, with none of the up's grants"
psql_su -d postgres -c "DROP DATABASE g" >/dev/null; psql_su -d postgres -c "DROP ROLE polis_narrative_worker" >/dev/null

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
# waits until a session named mig54-release connects (at most 60 s, then it
# fails and nothing commits), while another session takes the locks a vote, a
# comment, a participant and a conversation write take (NOWAIT: any conflict
# is an error, nothing is written), inserts a participant (rolled back),
# updates the conversation row as a vote does (modified) and runs the
# next-comment reads, each with a 1 s lock_timeout; that session ends by
# asserting the migration is still in its transaction, holding its lock on
# users, with its tables not yet visible, so the statements before it ran
# while the migration was open. A write to users is then found to wait
# (NOWAIT refused), as the header says.
[ "$(grep -c '^COMMIT;$' "$HERE/$UP")" = 1 ] && [ "$(tail -1 "$HERE/$UP")" = "COMMIT;" ] || fail "the up does not end with its only COMMIT"
sed '$d' "$HERE/$UP" > "$WORK/held.sql"
cat >> "$WORK/held.sql" <<'SQL'
DO $$ BEGIN
 FOR i IN 1..1200 LOOP
  PERFORM pg_stat_clear_snapshot();
  IF EXISTS(SELECT FROM pg_stat_activity WHERE application_name='mig54-release') THEN RETURN; END IF;
  PERFORM pg_sleep(0.05);
 END LOOP;
 RAISE EXCEPTION 'the held migration was never released';
END $$;
COMMIT;
SQL
docker cp "$WORK/held.sql" "$CONTAINER":/tmp/held.sql
docker exec -e PGAPPNAME=mig54 "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U postgres -d l -f /tmp/held.sql >/dev/null &
MIG=$!
held() { scalar l "SELECT count(*) FROM pg_stat_activity WHERE application_name='mig54' AND state='active' AND query LIKE '%mig54-release%'"; }
for _ in $(seq 1 100); do [ "$(held)" = 1 ] && break; sleep 0.1; done
[ "$(held)" = 1 ] || fail "the held migration did not reach its last statement"
psql_su -d l -At <<'SQL' | tee "$WORK/held-locks.txt"
SELECT 'migration holds: '||COALESCE(string_agg(c.relname||' '||l.mode,', ' ORDER BY c.relname,l.mode),'nothing on these tables')
 FROM pg_locks l JOIN pg_class c ON c.oid=l.relation JOIN pg_stat_activity a ON a.pid=l.pid
 WHERE a.application_name='mig54' AND c.relname IN ('votes','votes_latest_unique','comments','participants','conversations','users','math_main',
  'delphi_jobs','delphi_entitlements','zinvites');
SQL
if grep -qE '(^|[ ,])(votes|votes_latest_unique|comments|participants|conversations|math_main|zinvites) ' "$WORK/held-locks.txt"; then fail "the migration holds a lock on a participation table"; fi
grep -q 'users ShareRowExclusiveLock' "$WORK/held-locks.txt" || fail "the migration does not hold the lock on users its header names"
psql_su -d l -At <<'SQL' | tee "$WORK/participation.txt"
SET lock_timeout='1s'; SET statement_timeout='2s';
BEGIN; LOCK TABLE votes IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE comments IN ROW EXCLUSIVE MODE NOWAIT;
LOCK TABLE participants IN ROW EXCLUSIVE MODE NOWAIT; LOCK TABLE conversations IN ROW EXCLUSIVE MODE NOWAIT; ROLLBACK;
BEGIN; INSERT INTO participants(uid,zid) SELECT max(uid),min(zid) FROM users, conversations; ROLLBACK;
UPDATE conversations SET modified=modified WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM (SELECT data->'comment-priorities' FROM math_main WHERE zid=(SELECT min(zid) FROM conversations) AND math_env='test') x;
SELECT count(*) FROM comments WHERE zid=(SELECT min(zid) FROM conversations) AND active;
SELECT count(*) FROM votes WHERE zid=(SELECT min(zid) FROM conversations);
SELECT count(*) FROM users;
SELECT 'participation path answered';
SELECT 'migration still open: '||count(*) FROM pg_stat_activity a
 JOIN pg_locks k ON k.pid=a.pid AND k.granted AND k.relation='public.users'::regclass AND k.mode='ShareRowExclusiveLock'
 WHERE a.application_name='mig54' AND a.state='active' AND a.xact_start IS NOT NULL AND a.query LIKE '%mig54-release%';
SELECT 'tables visible: '||count(*) FROM pg_class WHERE relname IN ('narrative_credentials','narrative_credential_events');
SQL
grep -qx "participation path answered" "$WORK/participation.txt" || fail "a participation statement waited"
grep -qx "migration still open: 1" "$WORK/participation.txt" || fail "the migration's transaction was not open after the participation statements"
grep -qx "tables visible: 0" "$WORK/participation.txt" || fail "the migration's tables were visible before it committed"
psql_su -d l -At <<'SQL' > "$WORK/users-write.txt"
SELECT CASE WHEN EXISTS(SELECT FROM pg_locks k JOIN pg_stat_activity a ON a.pid=k.pid WHERE a.application_name='mig54' AND k.granted
 AND k.relation='public.users'::regclass AND k.mode='ShareRowExclusiveLock') THEN 'held' ELSE 'not held' END;
CREATE FUNCTION pg_temp.t_users_write() RETURNS text LANGUAGE plpgsql AS $$
BEGIN LOCK TABLE users IN ROW EXCLUSIVE MODE NOWAIT; RETURN 'users write did not wait';
EXCEPTION WHEN lock_not_available THEN RETURN 'users write waits'; END $$;
BEGIN; SELECT pg_temp.t_users_write(); ROLLBACK;
SQL
[ "$(head -1 "$WORK/users-write.txt")" = held ] && grep -qx 'users write waits' "$WORK/users-write.txt" \
  || { cat "$WORK/users-write.txt"; fail "a write to users did not wait for the open migration, as the header says it does"; }
docker exec -e PGAPPNAME=mig54-release "$CONTAINER" psql -X -q -U postgres -d l -c "SELECT pg_sleep(1)" >/dev/null
wait $MIG || fail "the held migration failed"
[ "$(scalar l "SELECT count(*) FROM pg_class WHERE relname IN ('narrative_credentials','narrative_credential_events')")" = 2 ] || fail "the held migration did not commit"
echo "PASS while the migration is open (asserted after the last statement: in its transaction, holding SHARE ROW EXCLUSIVE on users, its tables not yet visible), vote, comment, participant and conversation writes take their locks NOWAIT, a participant is inserted, a conversation row updates, the next-comment reads and a read of users answer, and a write to users waits for it, as the header says"
psql_su -d postgres -c "DROP DATABASE l" >/dev/null
psql_su -d postgres -c "DROP ROLE polis_narrative_worker" >/dev/null

# Beside an open transaction that wrote users (a first sign-in, say), the file
# gives up after its 200 ms lock_timeout with nothing changed.
newdb w
docker exec -e PGAPPNAME=t-users-writer "$CONTAINER" psql -X -q -U postgres -d w -c "BEGIN" -c "INSERT INTO users DEFAULT VALUES" -c "SELECT pg_sleep(8)" -c "ROLLBACK" >/dev/null &
WRITER=$!
for _ in $(seq 1 100); do [ "$(scalar w "SELECT count(*) FROM pg_stat_activity WHERE application_name='t-users-writer' AND query LIKE '%pg_sleep%'")" = 1 ] && break; sleep 0.1; done
[ "$(scalar w "SELECT count(*) FROM pg_stat_activity WHERE application_name='t-users-writer' AND query LIKE '%pg_sleep%'")" = 1 ] || fail "the users writer did not start"
T0=$(date +%s)
if psql_su -d w -f - < "$HERE/$UP" >/dev/null 2>"$WORK/timeout.err"; then fail "the up applied beside an open writer of users"; fi
T1=$(date +%s)
grep -q 'lock timeout' "$WORK/timeout.err" || { cat "$WORK/timeout.err"; fail "the up failed for another reason"; }
[ $((T1 - T0)) -le 2 ] || fail "the up waited $((T1 - T0)) s beside an open writer of users"
[ "$(scalar w "SELECT count(*) FROM pg_class WHERE relname IN ('narrative_credentials','narrative_credential_events')")/$(scalar w "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_worker'")" = 0/0 ] \
  || fail "the up left something behind after its lock timeout"
wait $WRITER || true
echo "PASS beside an open transaction that wrote users, the up gives up on its 200 ms lock_timeout (at most 2 s end to end, psql included) with nothing changed: no table, no role"
up w
[ "$(scalar w "SELECT count(*) FROM pg_class WHERE relname IN ('narrative_credentials','narrative_credential_events')")" = 2 ] || fail "the up after the writer"
echo "PASS once the writer has finished, the up applies"
psql_su -d postgres -c "DROP DATABASE w" >/dev/null
psql_su -d postgres -c "DROP ROLE polis_narrative_worker" >/dev/null

# ------------------------------------ as a migrating login without superuser
# Production applies migrations as a login that is not a superuser. A GRANT
# by a login that may not give the privilege only warns and grants nothing (a
# REVOKE likewise), so here the chain through 000052, the up and the down are
# applied by such a login (CREATEROLE, owner of its database), any warning
# fails, and each role's privileges are compared with the expected lists.
psql_su -d postgres -c "CREATE ROLE t_migrator LOGIN CREATEROLE" >/dev/null
psql_su -d postgres -c "CREATE DATABASE n OWNER t_migrator" >/dev/null
for r in $(scalar postgres "SELECT rolname FROM pg_roles WHERE NOT rolcanlogin AND rolname NOT LIKE 'pg\_%' AND rolname<>'t_none' ORDER BY 1"); do
  psql_su -d postgres -c "GRANT $r TO t_migrator WITH ADMIN TRUE, INHERIT FALSE, SET FALSE" >/dev/null
done
psql_mig() { docker exec -i "$CONTAINER" psql -X -q -v ON_ERROR_STOP=1 -U t_migrator "$@"; }
while read -r f; do
  case "$f" in ''|'#'*|000004_*|000005_*|000007_*|000054_*) continue;; esac
  psql_mig -d n -f - < "$HERE/$f" >/dev/null 2>&1 || { psql_mig -d n -f - < "$HERE/$f" 2>&1 | tail -5; fail "chain file $f as the migrating login"; }
done < "$HERE/release.txt"
[ "$(scalar n "SELECT rolsuper::text||rolcreaterole::text FROM pg_roles WHERE rolname='t_migrator'")" = falsetrue ] || fail "the migrating login is a superuser or lacks CREATEROLE"
echo "owners: $(scalar n "SELECT string_agg(c.relname||'='||pg_get_userbyid(c.relowner),', ' ORDER BY c.relname) FROM pg_class c WHERE c.oid IN ('public.users'::regclass)")"
DEFS_N="$(defs n)"
privs n polis_narrative_api | LC_ALL=C sort > "$WORK/api-before-n.txt"
psql_mig -d n -f - < "$HERE/$UP" >/dev/null 2>"$WORK/up-mig.err" || { cat "$WORK/up-mig.err"; fail "the up as the migrating login"; }
if grep -q WARNING "$WORK/up-mig.err"; then cat "$WORK/up-mig.err"; fail "the up warned as the migrating login (a GRANT that grants nothing)"; fi
[ "$(scalar n "SELECT pg_get_userbyid(relowner) FROM pg_class WHERE oid='public.narrative_credentials'::regclass")" = t_migrator ] || fail "the tables' owner"
[ "$(privs n polis_narrative_worker)" = "$EXPECTED_WORKER" ] || { privs n polis_narrative_worker; fail "the worker role's privileges after the up as the migrating login"; }
[ "$(comm -13 "$WORK/api-before-n.txt" <(privs n polis_narrative_api | LC_ALL=C sort))" = "$EXPECTED_API_GAIN" ] || fail "the narrative role's gain after the up as the migrating login"
echo "PASS as a migrating login that is not a superuser (CREATEROLE, owner of its database): the up applies with no warning, the tables are its own, and both roles hold exactly the expected privileges"
psql_mig -d n -f - < "$HERE/$DOWN" >/dev/null 2>"$WORK/down-mig.err" || { cat "$WORK/down-mig.err"; fail "the down as the migrating login"; }
if grep -q WARNING "$WORK/down-mig.err"; then cat "$WORK/down-mig.err"; fail "the down warned as the migrating login (a REVOKE that revokes nothing)"; fi
[ "$(scalar n "SELECT count(*) FROM pg_roles WHERE rolname='polis_narrative_worker'")" = 0 ] || fail "the down as the migrating login left the role"
[ "$(defs n)" = "$DEFS_N" ] || fail "the down as the migrating login: function definitions"
[ "$(privs n polis_narrative_api | LC_ALL=C sort)" = "$(cat "$WORK/api-before-n.txt")" ] || fail "the down as the migrating login: the narrative role's privileges"
echo "PASS the down, as the same login, applies with no warning, drops the role and restores every function definition and the narrative role's privileges"
echo "ALL CHECKS DONE"
