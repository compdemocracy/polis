/** A new sign-in is given an existing account by email only when its token
 * says the address is confirmed. getOrCreateUserIDFromOidcSub runs on every
 * request that carries an identity-provider token, signed-in votes and
 * comments among them, so the mapped case must stay as it was: one indexed
 * read, nothing written.
 *
 * Claim objects are passed directly; no identity provider is involved.
 * Generated data only. Needs DATABASE_URL (superuser, migrated); see
 * scripts/test-delphi-result-reads.sh. */
import { randomUUID } from "crypto";
import { Client } from "pg";

// The namespace is read when the server's config loads, so it is set first.
process.env.AUTH_NAMESPACE = process.env.AUTH_NAMESPACE || "https://pol.is/";
const NS = process.env.AUTH_NAMESPACE;
// eslint-disable-next-line @typescript-eslint/no-var-requires
const createUser = require("../../src/auth/create-user");
// eslint-disable-next-line @typescript-eslint/no-var-requires
const pgQuery = require("../../src/db/pg-query").default;
const { getOrCreateUserIDFromOidcSub, EmailUnconfirmedError } = createUser;

let db: Client;
const run = randomUUID().slice(0, 8);
let n = 0;
const fresh = (label: string) => `${label}-${run}-${++n}`;

type Account = { uid: number; email: string };
type State = { hname: string; username: string; subs: string[]; users: number };

/** An existing account, optionally mapped to a subject. */
async function existingAccount(sub?: string): Promise<Account> {
  const email = `${fresh("owner")}@example.invalid`;
  const uid = (
    await db.query(
      "INSERT INTO users (email, hname, username, is_owner) VALUES ($1, 'Owner', 'owner', true) RETURNING uid",
      [email]
    )
  ).rows[0].uid;
  if (sub) {
    await db.query("INSERT INTO oidc_user_mappings (oidc_sub, uid) VALUES ($1, $2)", [sub, uid]);
  }
  return { uid, email };
}

async function state(account: Account): Promise<State> {
  const user = (await db.query("SELECT hname, username FROM users WHERE uid = $1", [account.uid])).rows[0];
  const subs = (
    await db.query("SELECT oidc_sub FROM oidc_user_mappings WHERE uid = $1 ORDER BY oidc_sub", [account.uid])
  ).rows.map((r) => r.oidc_sub);
  const users = (await db.query("SELECT count(*)::int AS n FROM users WHERE email = $1", [account.email])).rows[0].n;
  return { hname: user.hname, username: user.username, subs, users };
}

async function mappingOf(sub: string): Promise<number | undefined> {
  return (await db.query("SELECT uid FROM oidc_user_mappings WHERE oidc_sub = $1", [sub])).rows[0]?.uid;
}

/** A newcomer's claims for `email`, with the given confirmed-email claims. */
function claims(email: string, confirmation: Record<string, unknown>) {
  return { email, name: "Newcomer", nickname: "newcomer", ...confirmation };
}

beforeAll(async () => {
  db = new Client({ connectionString: process.env.DATABASE_URL });
  await db.connect();
});
afterAll(async () => {
  await db?.end();
});
afterEach(() => jest.restoreAllMocks());

test("a mapped subject gets its account, unchanged, whatever its claims say", async () => {
  const sub = fresh("mapped");
  const account = await existingAccount(sub);
  const before = await state(account);
  for (const confirmation of [{}, { email_verified: false }, { [`${NS}email_verified`]: false }]) {
    expect(await getOrCreateUserIDFromOidcSub(sub, claims(account.email, confirmation))).toBe(account.uid);
  }
  expect(await state(account)).toEqual(before);
});

test("a mapped subject is one read in one transaction, with no write", async () => {
  const sub = fresh("mapped-read");
  const account = await existingAccount(sub);
  const statements: string[] = [];
  const original = pgQuery.withTransaction;
  jest.spyOn(pgQuery, "withTransaction").mockImplementation((callback: any) =>
    original((client: any) =>
      callback({
        query: (sql: string, params: unknown[]) => {
          statements.push(sql);
          return client.query(sql, params);
        },
      })
    )
  );
  expect(await getOrCreateUserIDFromOidcSub(sub, claims(account.email, {}))).toBe(account.uid);
  expect(statements).toEqual(["SELECT uid FROM oidc_user_mappings WHERE oidc_sub = $1"]);
});

test("a new subject whose email no account has gets a new account, confirmed or not", async () => {
  for (const confirmation of [{}, { email_verified: false }, { [`${NS}email_verified`]: true }]) {
    const sub = fresh("new");
    const email = `${fresh("new")}@example.invalid`;
    const uid = await getOrCreateUserIDFromOidcSub(sub, claims(email, confirmation));
    expect(await mappingOf(sub)).toBe(uid);
    const row = (await db.query("SELECT email, hname, username, is_owner FROM users WHERE uid = $1", [uid])).rows[0];
    expect(row).toEqual({ email, hname: "Newcomer", username: "newcomer", is_owner: true });
  }
});

test.each([
  ["namespaced", { [`${NS}email_verified`]: true }],
  ["standard", { email_verified: true }],
])("an existing account goes to a new subject whose email is confirmed (%s claim), replacing its old mapping", async (_label, confirmation) => {
  const oldSub = fresh("old");
  const account = await existingAccount(oldSub);
  const newSub = fresh("confirmed");
  expect(await getOrCreateUserIDFromOidcSub(newSub, claims(account.email, confirmation))).toBe(account.uid);
  expect(await state(account)).toEqual({ hname: "Newcomer", username: "newcomer", subs: [newSub], users: 1 });
});

test("an existing account with no mapping goes to a confirmed new subject", async () => {
  const account = await existingAccount();
  const newSub = fresh("confirmed-unmapped");
  expect(
    await getOrCreateUserIDFromOidcSub(newSub, claims(account.email, { [`${NS}email_verified`]: true }))
  ).toBe(account.uid);
  expect((await state(account)).subs).toEqual([newSub]);
});

const UNCONFIRMED: Array<[string, Record<string, unknown>]> = [
  ["claim missing", {}],
  ["standard claim false", { email_verified: false }],
  ["namespaced claim false", { [`${NS}email_verified`]: false }],
  ["namespaced false beside standard true", { [`${NS}email_verified`]: false, email_verified: true }],
  ["namespaced null", { [`${NS}email_verified`]: null }],
  ["a string, not a boolean", { email_verified: "true" }],
];

test.each(UNCONFIRMED)("an existing, mapped account is refused to a new subject (%s); nothing is written", async (_label, confirmation) => {
  const oldSub = fresh("old");
  const account = await existingAccount(oldSub);
  const before = await state(account);
  const newSub = fresh("unconfirmed");
  await expect(getOrCreateUserIDFromOidcSub(newSub, claims(account.email, confirmation))).rejects.toBeInstanceOf(
    EmailUnconfirmedError
  );
  expect(await state(account)).toEqual(before);
  expect(before.subs).toEqual([oldSub]);
  expect(await mappingOf(newSub)).toBeUndefined();
});

test.each(UNCONFIRMED)("an existing account with no mapping is refused to a new subject (%s); nothing is written", async (_label, confirmation) => {
  const account = await existingAccount();
  const before = await state(account);
  const newSub = fresh("unconfirmed-unmapped");
  await expect(getOrCreateUserIDFromOidcSub(newSub, claims(account.email, confirmation))).rejects.toBeInstanceOf(
    EmailUnconfirmedError
  );
  expect(await state(account)).toEqual(before);
  expect(await mappingOf(newSub)).toBeUndefined();
});

test("one new subject signing in twice at once gets one new account, without a refusal", async () => {
  const sub = fresh("parallel");
  const email = `${fresh("parallel")}@example.invalid`;
  const [a, b] = await Promise.all([
    getOrCreateUserIDFromOidcSub(sub, claims(email, { email_verified: false })),
    getOrCreateUserIDFromOidcSub(sub, claims(email, { email_verified: false })),
  ]);
  expect(a).toBe(b);
  expect(await mappingOf(sub)).toBe(a);
});

describe("the recovery path after a uniqueness conflict", () => {
  const conflict = () =>
    jest
      .spyOn(pgQuery, "withTransaction")
      .mockRejectedValueOnce(Object.assign(new Error("duplicate key"), { code: "23505", constraint: "users_email_key" }));

  test.each([
    ["mapped", true],
    ["unmapped", false],
  ])("an unconfirmed new subject is refused an existing %s account; nothing is written", async (_label, mapped) => {
    const account = await existingAccount(mapped ? fresh("old") : undefined);
    const before = await state(account);
    const newSub = fresh("recovery-unconfirmed");
    conflict();
    await expect(getOrCreateUserIDFromOidcSub(newSub, claims(account.email, {}))).rejects.toBeInstanceOf(
      EmailUnconfirmedError
    );
    expect(await state(account)).toEqual(before);
    expect(await mappingOf(newSub)).toBeUndefined();
  });

  test("a confirmed new subject is given an existing unmapped account, as before", async () => {
    const account = await existingAccount();
    const newSub = fresh("recovery-confirmed");
    conflict();
    expect(
      await getOrCreateUserIDFromOidcSub(newSub, claims(account.email, { [`${NS}email_verified`]: true }))
    ).toBe(account.uid);
    expect(await mappingOf(newSub)).toBe(account.uid);
  });

  test("the subject already mapped to the account gets it, unconfirmed or not", async () => {
    const sub = fresh("recovery-same");
    const account = await existingAccount(sub);
    conflict();
    expect(await getOrCreateUserIDFromOidcSub(sub, claims(account.email, {}))).toBe(account.uid);
  });
});
