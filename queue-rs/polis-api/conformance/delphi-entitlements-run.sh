#!/usr/bin/env bash
# The Polis 2 permission route over raw HTTP, in the isolated generated stack.
# Off: Node, which has no such route, answers 404 (what nginx gives a caller
# when delphiEntitlements is not selected or polis-api is unreachable). On:
# polis-api answers every status of the route's table, with fixture accounts
# from the dev OIDC simulator (admin uid 2 is the only site administrator) and
# made-up grantees. Requires a polis-api image built with the route registered.
# Usage: delphi-entitlements-run.sh [result.json], with unique project and P027 ports.
set -euo pipefail
root=$(cd "$(dirname "$0")/../../.." && pwd)
out=${1:-/dev/stdout}
here="$root/server/characterization"
(cd "$here" && python3 -c 'import os, isolation; isolation.isolated_environment(os.environ)')
export P027_POSTGRES_IMAGE=${P027_POSTGRES_IMAGE:-x54pca2-postgres:local}
compose=(docker compose -f "$here/compose.yml" -f "$root/queue-rs/polis-api/conformance/compose.yml" -f "$root/queue-rs/polis-api/conformance/participant-compose.yml" -f "$root/queue-rs/polis-api/conformance/delphi-entitlements-compose.yml")
if [[ -n $(docker ps -aq --filter "label=com.docker.compose.project=$COMPOSE_PROJECT_NAME") ]]; then
  echo "project $COMPOSE_PROJECT_NAME already has containers" >&2
  exit 1
fi
logs="${out%.json}-services.log"
[[ $out == /dev/stdout ]] && logs=/dev/null
cleanup() { "${compose[@]}" logs --no-color server polis-api >"$logs" 2>&1 || true; "${compose[@]}" --profile seed down -v --remove-orphans >/dev/null 2>&1 || true; }
trap cleanup EXIT INT TERM
ready() {
  for _ in $(seq 60); do
    if "${compose[@]}" exec -T server node -e "fetch('http://localhost:5001/ready',{signal:AbortSignal.timeout(3000)}).then(r=>{if(!r.ok)process.exit(1)}).catch(()=>process.exit(1))" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo "Node readiness deadline" >&2
  return 1
}
"${compose[@]}" up -d --pull never postgres dynamodb file-server oidc-simulator server driver
"${compose[@]}" restart server
ready
"${compose[@]}" exec -T driver node characterization/cli.cjs seed
# seed-comments needs its foreign owner to own a conversation; this run needs
# no math tables, so the light seed stands in for math-seed, as in votes-read.
"${compose[@]}" exec -T driver node /conformance/votes-read-seed.cjs
"${compose[@]}" exec -T driver node characterization/cli.cjs seed-comments
"${compose[@]}" exec -T driver node -e 'fetch("http://server:5001/public-key").then(r=>r.json()).then(v=>require("fs").writeFileSync("/artifacts/participant-public.pem",v.publicKey))'
"${compose[@]}" exec -T driver node -e 'fetch("https://oidc-simulator:3000/.well-known/jwks.json").then(r=>r.json()).then(v=>require("fs").writeFileSync("/artifacts/read-jwks.json",JSON.stringify(v)))'
"${compose[@]}" up -d --pull never polis-api
for _ in $(seq 60); do
  if "${compose[@]}" exec -T driver node -e 'fetch("http://polis-api:5100/health").then(r=>{if(!r.ok)process.exit(1)}).catch(()=>process.exit(1))'; then break; fi
  sleep 1
done

# The replay: one raw request per case, its status and its error code checked.
read -r -d '' replay <<'JS' || true
"use strict";
const net = require("node:net");
const NODE = { host: "server", port: 5000 };
const RUST = { host: "polis-api", port: 5100 };
const PATH = "/api/v3/delphi/entitlements";
function exchange(target, bytes) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(target.port, target.host);
    const chunks = [];
    const timer = setTimeout(() => { socket.destroy(); reject(Error("response deadline")); }, 10000);
    socket.on("connect", () => socket.write(bytes));
    socket.on("data", (b) => chunks.push(b));
    socket.on("end", () => { clearTimeout(timer); resolve(Buffer.concat(chunks)); });
    socket.on("error", (e) => { clearTimeout(timer); reject(e); });
  });
}
function raw(method, target, headers, body) {
  const bytes = Buffer.from(body || "", "latin1");
  let text = `${method} ${target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n`;
  for (const [k, v] of headers) text += `${k}: ${v}\r\n`;
  if (body !== undefined) text += `Content-Length: ${bytes.length}\r\n`;
  return Buffer.concat([Buffer.from(text + "\r\n", "latin1"), bytes]);
}
function parse(buf) {
  const s = buf.toString("latin1");
  const end = s.indexOf("\r\n\r\n");
  const status = Number(s.slice(9, 12));
  let body = s.slice(end + 4);
  try { body = JSON.parse(body); } catch { /* Node's 404 page is HTML */ }
  return { status, body };
}
async function main() {
  const tokens = await fetch("http://server:5001/tokens").then((r) => r.json());
  const admin = ["Authorization", `Bearer ${tokens.admin}`];
  const member = ["Authorization", `Bearer ${tokens["comments-owner-1"]}`];
  const participant = ["Authorization", `Bearer ${tokens.participant}`];
  const json = ["Content-Type", "application/json"];
  const GRANTEE = 200002, ABSENT = 900001;
  const cases = [
    ["off/node-get", NODE, "GET", PATH, [admin], undefined, 404, null],
    ["off/node-post", NODE, "POST", PATH, [admin, json], `{"uid":${GRANTEE}}`, 404, null],
    ["list/empty", RUST, "GET", PATH, [admin], undefined, 200, null, (b) => b.rows.length === 0 && b.truncated === false],
    ["grant/new", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE}}`, 200, null, (b) => b.changed === true && b.row.granted_by === 2 && b.row.source === "site_admin"],
    ["grant/again", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE},"source":"auth0_role"}`, 200, null, (b) => b.changed === false && b.row.source === "site_admin"],
    ["list/one", RUST, "GET", PATH, [admin], undefined, 200, null, (b) => b.rows.length === 1 && b.rows[0].uid === GRANTEE],
    ["grant/no-account", RUST, "POST", PATH, [admin, json], `{"uid":${ABSENT}}`, 404, "polis_err_delphi_entitlements_no_account"],
    ["revoke/held", RUST, "DELETE", PATH, [admin, json], `{"uid":${GRANTEE}}`, 200, null, (b) => b.changed === true && b.row.uid === GRANTEE],
    ["revoke/again", RUST, "DELETE", PATH, [admin, json], `{"uid":${GRANTEE}}`, 200, null, (b) => b.changed === false && b.row === null],
    ["caller/off", NODE, "GET", PATH + "?caller=me", [admin], undefined, 404, null],
    ["caller/admin", RUST, "GET", PATH + "?caller=me", [admin], undefined, 200, null, (b) => JSON.stringify(b) === '{"site_admin":true}'],
    ["caller/member", RUST, "GET", PATH + "?caller=me", [member], undefined, 200, null, (b) => JSON.stringify(b) === '{"site_admin":false}'],
    ["caller/none", RUST, "GET", PATH + "?caller=me", [], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["caller/participant", RUST, "GET", PATH + "?caller=me", [participant], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["email/no-account", RUST, "POST", PATH, [admin, json], '{"email":"nobody@example.invalid"}', 404, "polis_err_delphi_entitlements_no_account_email"],
    ["email/not-site-admin", RUST, "POST", PATH, [member, json], '{"email":"nobody@example.invalid"}', 403, "polis_err_delphi_entitlements_not_site_admin"],
    ["bad/query", RUST, "GET", PATH + "?uid=1", [admin], undefined, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/get-body", RUST, "GET", PATH, [admin, json], "{}", 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/content-type", RUST, "POST", PATH, [admin, ["Content-Type", "text/plain"]], `{"uid":${GRANTEE}}`, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/uid-and-email", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE},"email":"fixture@example.invalid"}`, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/unknown-field", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE},"granted_by":2}`, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/uid-zero", RUST, "DELETE", PATH, [admin, json], `{"uid":0}`, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/source", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE},"source":"admin"}`, 400, "polis_err_delphi_entitlements_bad_request"],
    ["bad/over-limit", RUST, "POST", PATH, [admin, json], `{"uid":${GRANTEE}}` + " ".repeat(1024), 400, "polis_err_delphi_entitlements_bad_request"],
    ["auth/none", RUST, "GET", PATH, [], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["auth/unverified", RUST, "GET", PATH, [["Authorization", "Bearer not-a-token"]], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["auth/participant", RUST, "GET", PATH, [participant], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["auth/cookie-only", RUST, "GET", PATH, [["Cookie", "token2=fixture"]], undefined, 401, "polis_err_delphi_entitlements_auth_required"],
    ["auth/not-site-admin-get", RUST, "GET", PATH, [member], undefined, 403, "polis_err_delphi_entitlements_not_site_admin"],
    ["auth/not-site-admin-post", RUST, "POST", PATH, [member, json], `{"uid":${GRANTEE}}`, 403, "polis_err_delphi_entitlements_not_site_admin"],
    ["method/put", RUST, "PUT", PATH, [admin, json], `{"uid":${GRANTEE}}`, 405, "polis_err_delphi_entitlements_method"],
    ["method/head", RUST, "HEAD", PATH, [admin], undefined, 405, null],
  ];
  const results = [];
  for (const [id, target, method, path, headers, body, status, code, check] of cases) {
    const got = parse(await exchange(target, raw(method, path, headers, body)));
    const codeOk = code === null || (got.body && got.body.error === code);
    const checkOk = !check || (typeof got.body === "object" && check(got.body));
    results.push({ id, status: got.status, expected: status, ok: got.status === status && codeOk && checkOk });
  }
  // Busy: five at once while four are allowed; at least one is 503 only if
  // they overlap, so this records rather than requires it.
  const burst = await Promise.all(Array.from({ length: 12 }, () => exchange(RUST, raw("GET", PATH, [admin]))));
  const burstStatuses = burst.map((b) => parse(b).status);
  const failures = results.filter((r) => !r.ok);
  const summary = { cases: results.length, failures, burst: burstStatuses, results };
  console.log(JSON.stringify(summary, null, 2));
  if (failures.length || burstStatuses.some((s) => s !== 200 && s !== 503)) process.exitCode = 1;
}
main().catch((e) => { console.error(e.stack); process.exitCode = 2; });
JS
"${compose[@]}" exec -T driver node -e "$replay" >"$out"
# The record of a change: one line per write that reached the database
# (grant/new, grant/again, grant/no-account, revoke/held, revoke/again), and
# none carries an email.
lines=$("${compose[@]}" logs --no-color polis-api 2>&1 | grep '"event":"delphi_entitlement"' || true)
count=$(printf '%s\n' "$lines" | grep -c '"event"' || true)
if [[ $count -ne 5 ]] || printf '%s' "$lines" | grep -q '@'; then
  echo "expected 5 record lines without an email, found $count" >&2
  exit 1
fi
