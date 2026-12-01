// Tests of the "user merge" post-login Action (user-merge.mjs), run with
// node:test and no dependency: `node --test triggers/user-merge.test.mjs` from
// oidc-simulator/. The Action's own source is evaluated as Auth0 runs it (a
// CommonJS body with `exports` and `require`), with axios and the auth0
// Management client replaced by fakes, so nothing leaves the process.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import vm from "node:vm";

const source = await readFile(new URL("./user-merge.mjs", import.meta.url), "utf8");
const NS = "https://pol.is/";

function account(id, { verified, name, provider = "auth0" } = {}) {
  return {
    user_id: `${provider}|${id}`,
    email: "person@example.invalid",
    email_verified: verified,
    name: name ?? id,
    identities: [{ provider, user_id: id }],
  };
}

/** The Action, loaded fresh with fakes; `calls` records what it asked for. */
function load({ users = [], tokenFails = false, lookupFails = false } = {}) {
  const calls = { token: 0, lookups: 0, links: [] };
  const axios = {
    post: async () => {
      calls.token += 1;
      if (tokenFails) throw new Error("token request refused");
      return { data: { access_token: "generated-management-token" } };
    },
  };
  class ManagementClient {
    constructor() {
      this.usersByEmail = {
        getByEmail: async () => {
          calls.lookups += 1;
          if (lookupFails) throw new Error("lookup failed");
          return { data: users };
        },
      };
      this.users = {
        link: async ({ id }, { user_id, provider }) => {
          calls.links.push({ primary: id, secondary: user_id, provider });
        },
      };
    }
  }
  const modules = { axios, auth0: { ManagementClient } };
  const sandbox = {
    exports: {},
    require: (name) => {
      if (!(name in modules)) throw new Error(`unexpected module ${name}`);
      return modules[name];
    },
    console: { log() {} },
  };
  vm.runInNewContext(source, sandbox, { filename: "user-merge.mjs" });
  return { handler: sandbox.exports.onExecutePostLogin, calls };
}

/** Runs the Action for a sign-in by `user`; the access-token claims, in order. */
async function signIn(handler, user) {
  const claims = [];
  const event = {
    user,
    secrets: { CLIENT_ID: "generated-client", CLIENT_SECRET: "generated-secret" },
    authorization: { roles: [] },
  };
  const api = { accessToken: { setCustomClaim: (key, value) => claims.push([key, value]) } };
  await handler(event, api);
  return claims;
}

const claimsOf = (user, verified) => [
  [`${NS}email`, user.email],
  [`${NS}name`, user.name],
  [`${NS}email_verified`, verified],
];

test("one account: no join, its own claims", async () => {
  const me = account("only", { verified: true, name: "Only" });
  const { handler, calls } = load({ users: [me] });
  assert.deepEqual(await signIn(handler, me), claimsOf(me, true));
  assert.equal(calls.lookups, 1);
  assert.deepEqual(calls.links, []);
});

test("two accounts, both confirmed: joined, claims from the primary", async () => {
  const signedIn = account("new", { verified: true, name: "New", provider: "google-oauth2" });
  const primary = account("old", { verified: true, name: "Old" });
  const { handler, calls } = load({ users: [signedIn, primary] });
  assert.deepEqual(await signIn(handler, signedIn), claimsOf(primary, true));
  assert.deepEqual(calls.links, [
    { primary: primary.user_id, secondary: signedIn.user_id, provider: "google-oauth2" },
  ]);
});

for (const [label, signedInVerified, primaryVerified] of [
  ["the signed-in account unconfirmed", false, true],
  ["the other account unconfirmed", true, false],
  ["the signed-in account's flag missing", undefined, true],
  ["the signed-in account's flag not a boolean", "true", true],
]) {
  test(`two accounts, ${label}: not joined, claims from the signed-in account`, async () => {
    const signedIn = account("new", { verified: signedInVerified, name: "New" });
    const primary = account("old", { verified: primaryVerified, name: "Old" });
    const { handler, calls } = load({ users: [signedIn, primary] });
    assert.deepEqual(await signIn(handler, signedIn), claimsOf(signedIn, signedInVerified === true));
    assert.deepEqual(calls.links, []);
  });
}

test("the management token request fails: claims still set", async () => {
  const me = account("only", { verified: false, name: "Only" });
  const { handler, calls } = load({ users: [me, account("other", { verified: true })], tokenFails: true });
  assert.deepEqual(await signIn(handler, me), claimsOf(me, false));
  assert.equal(calls.token, 1);
  assert.equal(calls.lookups, 0);
  assert.deepEqual(calls.links, []);
});

test("the lookup fails: claims still set", async () => {
  const me = account("only", { verified: true, name: "Only" });
  const { handler, calls } = load({ users: [me], lookupFails: true });
  assert.deepEqual(await signIn(handler, me), claimsOf(me, true));
  assert.equal(calls.lookups, 1);
  assert.deepEqual(calls.links, []);
});
