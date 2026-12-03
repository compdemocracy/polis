# The Polis 2 permission rows

Observable changes: none while off.

`/api/v3/delphi/entitlements` lists, gives and removes rows of `delphi_entitlements`, the table Node's `isDelphiEntitled` reads when `POLIS_DELPHI_ENTITLEMENT=db`. Site administrators only, except `GET ?caller=me`, which tells any signed-in account whether it is one. It has two default-off selectors: `POLIS_API_DELPHI_ENTITLEMENT_WRITES=1` builds the handler, and nginx `RUST_API_ROUTES=delphiEntitlements` sends the path here. Node has no such route, so while either is off the path answers Node's 404, which the CLI reads as "not enabled on this site". The route never hands a request back: every request it receives is answered here.

## Who may call

A caller whose `Authorization: Bearer <OIDC access token>` verifies against `POLIS_API_READ_JWKS_FILE`, `AUTH_ISSUER` and `AUTH_AUDIENCE`, maps to an existing account, and whose uid is in the numeric `ADMIN_UIDS` (strict, as Node's `indexOf`: a string `"2"` confers nothing). Participant tokens are never accepted, however well signed. Cookies are ignored. The route never reads a token claim to decide anything.

## Requests and answers

| Method | Body | Answer |
|---|---|---|
| `GET` | none | `200 {"rows":[{"uid","granted_at","granted_by","source","email"}...],"truncated":false}`, by uid; at most 10,000 rows, `truncated: true` when there were more |
| `GET ?caller=me` | none | `200 {"site_admin": true \| false}`: whether the signed-in caller is in `ADMIN_UIDS`. Any account with a verified access token may ask, only about itself |
| `POST` | `{"uid": 1..2147483647}` or `{"email": "..."}`, and `"source"?: "site_admin" \| "auth0_role"` (default `site_admin`) | `200 {"uid","changed","row"}`; a row already held is returned unchanged with `changed: false`, its source never overwritten |
| `DELETE` | `{"uid": 1..2147483647}` or `{"email": "..."}` | `200 {"uid","changed","row"}`; `changed: false` and `row: null` when there was no row |

An email is resolved to its account only after the caller is known to be a site administrator, so nobody else can learn which emails have accounts. It matches `users.email` as written or in lower case, by the unique index, never by a scan: an account stored with capitals is found only when they are typed as stored. One match is the account; none is 404 and more than one is 409, and neither writes anything. The answer always carries the uid. `users.email` is what the account holds, which its holder can change without confirming it: give by email to someone who already has an account, and compare the uid when it matters.

`?caller=me` lets a client decide what to show. It is never the lock: every list, give and removal checks the caller again.

`granted_by` is always the caller's uid, never anything a body says. Giving and removing are idempotent, so a caller that lost an answer sends the same request again. To change a row's source, remove it and give it again.

Refusals are `failJson` bodies (`{"error":code,"message":code,"status":n}`):

| Status | Code | When |
|---|---|---|
| 400 | `polis_err_delphi_entitlements_bad_request` | any query string but `?caller=me` on GET; GET with a body; POST or DELETE without a JSON content type, empty, over 1024 bytes, any unknown or duplicate field, a uid that is not an integer in range, a malformed email, both a uid and an email or neither, an unknown source; any `Content-Encoding` |
| 401 | `polis_err_delphi_entitlements_auth_required` | no Bearer credential; it does not verify; its subject has no account; a participant token |
| 403 | `polis_err_delphi_entitlements_not_site_admin` | a verified account not in `ADMIN_UIDS` (never for `?caller=me`) |
| 404 | `polis_err_delphi_entitlements_no_account` | POST for a uid with no `users` row (the foreign key refuses it; nothing is written) |
| 404 | `polis_err_delphi_entitlements_no_account_email` | POST or DELETE for an email no account has; nothing is written |
| 409 | `polis_err_delphi_entitlements_email_ambiguous` | POST or DELETE for an email that two accounts match; nothing is written |
| 405 | `polis_err_delphi_entitlements_method` | any method but GET, POST and DELETE (HEAD and OPTIONS included) |
| 500 | `polis_err_delphi_entitlements_read` | the identity or list read failed: a busy pool, a statement timeout, a database error, the route deadline |
| 500 | `polis_err_delphi_entitlements_write` | the write failed in the same ways, a lock wait included |
| 503 | `polis_err_delphi_entitlements_busy` | four requests already in flight |

The order of checks is method, then shape, then the in-flight bound, then identity, then the database: a request's shape is refused before any credential is looked at or any connection borrowed.

## The record of a change

Each POST and DELETE that reaches the database writes one line to standard error:
`{"event":"delphi_entitlement","action":"grant|revoke","uid":…,"by":…,"source":"site_admin|auth0_role"|null,"changed":true|false|null,"outcome":"ok|no_account|error"}`. It never carries an email, a token or a claim. Removing deletes the row, so this line is the only record of who removed a permission. The line is written by the statement's own work, so a write that lands after the route's deadline has passed is still recorded.

## The participation path stays clear

Three pools of one connection each, from `POLIS_API_DELPHI_ENTITLEMENT_DATABASE_URL` (the primary: a grant must be seen at once, never a replica): identity (read-only, 25 ms acquire, 100 ms statements), list (read-only, the same), write (`Pool::writer`, 50 ms acquire, 200 ms statements, 100 ms lock waits). None is a participation pool or the common pool. Each request borrows a pool for one statement at a time, in autocommit (an email is first read on the list pool, by index); nothing holds a connection or a transaction across anything slow, and no lock is taken by hand. The whole request has a 500 ms deadline; at most four are in flight. A grant's foreign keys take `KEY SHARE` on the grantee's and the caller's `users` rows for the statement's milliseconds; no vote, comment or next-comment path changes a `users` key. A failure here can never fail a vote or a comment.

## Checks

Unit tests (in the module) cover every 400 case, the method table, the body limit, the sources, the response shapes through the contract types and the record line. Database tests (`delphi_entitlements_tests.rs`, `db-tests`, a database of their own, made-up uids) cover give, give again, list, remove, remove again; a uid with no account; who is refused with which code; ordering and truncation; failed reads and writes; the in-flight bound; a table held under `ACCESS EXCLUSIVE` failing the route within its bounds while a separate pool answers; and the read-only pools. `conformance/delphi-entitlements-run.sh` sends raw HTTP to Node (404) and to polis-api (every status above) in the isolated stack, and counts the record lines. No Node or schema change is included.
