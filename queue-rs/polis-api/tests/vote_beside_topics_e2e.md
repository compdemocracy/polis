# Vote writer beside topics

Run this Bash block once from the root of a clean local checkout with the server
dependencies already present, no server environment file, Node 24, Rust, OpenSSL,
curl, nc, shasum and Docker Desktop with host.docker.internal. Use free loopback
ports 29173 through 29178. The two containers are disposable. Only the test login
loses access during the outage. The comparison POST to Node adds a third history
row after the test checks the first two.

```bash
set -eu
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/queue-rs/target}"
(cd queue-rs && cargo build --locked -p polis-api -p polis-migrate --bin polis-api --bin polis-migrate)
L=$(mktemp -d "$CARGO_TARGET_DIR/topics.XXXXXX")
echo "Local test logs in $L"
pg=$(docker run --rm -d -e POSTGRES_HOST_AUTH_METHOD=trust -p 127.0.0.1:29178:5432 postgres:17-alpine)
trap 'for pid in ${rp:-} ${np:-}; do kill "$pid" 2>/dev/null || true; done; docker stop -t 1 "$pg" ${ng:-} >/dev/null' EXIT
for n in {1..30}; do
  docker exec "$pg" pg_isready -h 127.0.0.1 -U postgres >/dev/null && break
  sleep 1
done
docker exec "$pg" createdb -U postgres topics
DATABASE_URL=postgresql://postgres@127.0.0.1:29178/topics?sslmode=disable "$CARGO_TARGET_DIR/debug/polis-migrate" apply --dir server/postgres/migrations
docker exec -i "$pg" psql -X -v ON_ERROR_STOP=1 -U postgres -d topics <<'SQL'
BEGIN;
CREATE ROLE topical_test LOGIN;
GRANT ALL ON ALL TABLES IN SCHEMA public TO topical_test;
GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO topical_test;
INSERT INTO users(uid) VALUES (10),(11),(12);
INSERT INTO conversations(zid,owner,is_active,modified) VALUES (1,10,true,0);
INSERT INTO zinvites(zid,zinvite) VALUES(1,'2topicdemo');
INSERT INTO participants(zid,uid) VALUES(1,10),(1,11),(1,12);
INSERT INTO comments(zid,pid,uid,txt,mod,created) SELECT 1,0,10,CASE WHEN i=2 THEN 'Topic alpha statement' ELSE 'Test comment '||i END,1,10+i FROM generate_series(0,8) i;
INSERT INTO topic_agenda_selections(zid,pid,archetypal_selections) VALUES(1,0,'[{"topic_key":"topic-alpha"}]'::jsonb);
COMMIT;
SELECT pid,uid FROM participants ORDER BY pid;
SQL
export E2E_NGINX_URL=http://127.0.0.1:29173 E2E_NODE_URL=http://127.0.0.1:29174 E2E_RUST_URL=http://127.0.0.1:29175 E2E_DB_URL=postgresql://postgres@127.0.0.1:29178/topics E2E_RUST_ROLE=topical_test E2E_DYNAMO_PORT=29176 E2E_JWT_PRIVATE_PEM=/dev/fd/3
export DATABASE_URL="$E2E_DB_URL" DATABASE_SSL=false MATH_ENV=test TOPICAL_COMMENT_RATIO=1 SHOULD_USE_TRANSLATION_API=false
export POLIS_JWT_ISSUER=e2e-issuer POLIS_JWT_AUDIENCE=e2e-audience
dummy=$(openssl rand -hex 24)
JWT_PRIVATE_KEY=$(openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 2>/dev/null)
JWT_PUBLIC_KEY=$(printf '%s\n' "$JWT_PRIVATE_KEY" | openssl pkey -pubout)
export JWT_PUBLIC_KEY
export TZ=UTC DOMAIN_OVERRIDE=localhost SERVER_LOG_LEVEL=error
export MIXED_NODE_PORT=29174 TS_NODE_PROJECT="$PWD/server/tsconfig.json"
export DYNAMODB_ENDPOINT=http://127.0.0.1:29176 DELPHI_RESULT_BACKEND=dynamodb
export AWS_EC2_METADATA_DISABLED=true AWS_REGION=us-east-1
P="$PWD/file-server/nginx/rust-api"
digest=$(printf '1\n0\n1\n2topicdemo\n' | shasum -a 256 | cut -d' ' -f1)
{
cat <<'NG'
load_module /usr/lib/nginx/modules/ngx_http_js_module.so;
events {}
http {
proxy_http_version 1.0;
log_format compact '$request_method $uri $status $upstream_status'; access_log /dev/stdout compact; error_log /dev/stderr info;
upstream writer_fixture { server host.docker.internal:29175; }

NG
sed -e 's/\${RUST_API_WRITERS_UPSTREAM}/writer_fixture/' -e "s/\${VOTE_CONFIG}/$digest/" "$P/vote-classify.conf.template"
cat <<'NG'
server {
listen 29173;
set $polis_api_target writer_fixture;
set $polis_api_vote_target writer_fixture;
set $polis_api_plain 1;
location / { proxy_set_header Connection close; proxy_pass http://host.docker.internal:29174; }
NG
cat "$P/postVotes.location.conf.template"
sed 's/server:\${API_SERVER_PORT}/host.docker.internal:29174/' "$P/node.location.conf.template"
printf '}\n}\n'
} > "$L/nginx.conf"
export POLIS_API_POST_VOTES_DATABASE_URL=postgresql://topical_test@127.0.0.1:29178/topics
NODE_ENV=production USE_NETWORK_HOST=true POLIS_API_DB_TRANSPORT=loopback POLIS_API_LISTEN=127.0.0.1:29175 POLIS_API_POST_VOTES=1 \
  POLIS_API_POST_VOTES_IDENTITY_NO_WRITE=1 POLIS_API_POST_VOTES_WAIT=1 POLIS_API_POST_VOTES_CONVERSATIONS=2topicdemo "$CARGO_TARGET_DIR/debug/polis-api" > "$L/rust" 2>&1 &
rp=$!
(cd server && JWT_PRIVATE_KEY="$JWT_PRIVATE_KEY" \
  NODE_ENV=test TESTING=true DEV_MODE=false USE_NETWORK_HOST=true \
  AUTH_ISSUER=http://127.0.0.1:29177/ AUTH_AUDIENCE=users AUTH_NAMESPACE=https://pol.is/ JWKS_URI=http://127.0.0.1:29177/jwks \
  AWS_ACCESS_KEY_ID=local AWS_SECRET_ACCESS_KEY="$dummy" LOGIN_CODE_PEPPER="$dummy" ENCRYPTION_PASSWORD_00001="$dummy" \
  SERVICE_URL="$E2E_NODE_URL" STATIC_FILES_HOST=127.0.0.1 STATIC_FILES_PORT=9 \
  exec node ../queue-rs/polis-api/conformance/mixed-identity-node.cjs) > "$L/node" 2>&1 &
np=$!
ng=$(docker run --rm -d -v "$P:/etc/nginx/rust-api-templates:ro" -v "$L/nginx.conf:/etc/nginx/nginx.conf:ro" -p 127.0.0.1:29173:29173 nginx:1.30.7-alpine)
for n in {1..30}; do
  kill -0 "$rp" "$np" || exit 1
  if grep -q MIXED_NODE_READY "$L/node" && curl -sf "$E2E_RUST_URL/health" >/dev/null && nc -z 127.0.0.1 29173; then break; fi
  sleep 1
done
cd queue-rs
cargo test --locked -p polis-api --features db-tests --test vote_beside_topics_e2e -- --ignored \
  3< <(printf '%s\n' "$JWT_PRIVATE_KEY")
```
