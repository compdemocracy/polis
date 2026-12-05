/**
 * The import uses the same configured permission source as the generation
 * routes. Conflicting claims and rows distinguish all three modes. Requests
 * stop before reading a CSV; the owner tests cover the import itself.
 */
import {
  afterEach,
  beforeEach,
  describe,
  expect,
  jest,
  test,
} from "@jest/globals";

const ZID = 7;
const OWNER_UID = 1;
const OTHER_UID = 3;

const mockQuery = jest.fn<(sql: string, params?: unknown[]) => Promise<any>>();
const mockQueryReadOnly =
  jest.fn<(sql: string, params?: unknown[]) => Promise<any>>();
const mockS3Send = jest.fn<(command: any) => Promise<any>>();
const mockSqsSend = jest.fn<(command: any) => Promise<any>>();

jest.mock("@aws-sdk/client-s3", () => ({
  S3Client: jest.fn().mockImplementation(() => ({
    send: (command: unknown) => mockS3Send(command),
  })),
  PutObjectCommand: class {
    constructor(public input: unknown) {}
  },
}));
jest.mock("@aws-sdk/client-sqs", () => ({
  SendMessageCommand: class {
    constructor(public input: unknown) {}
  },
}));
jest.mock("../../src/utils/sqs", () => ({
  sqsClient: { send: (command: unknown) => mockSqsSend(command) },
}));
jest.mock("../../src/db/pg-query", () => ({
  __esModule: true,
  default: {
    queryP: (sql: string, params?: unknown[]) => mockQuery(sql, params),
    queryP_readOnly: (sql: string, params?: unknown[]) =>
      mockQueryReadOnly(sql, params),
  },
}));
jest.mock("../../src/utils/logger", () => ({
  __esModule: true,
  default: {
    info: jest.fn(),
    debug: jest.fn(),
    warn: jest.fn(),
    error: jest.fn(),
    log: jest.fn(),
  },
}));
jest.mock("../../src/config", () => ({
  __esModule: true,
  default: {
    ...(jest.requireActual("../../src/config") as { default: object }).default,
    adminUIDs: "[]",
  },
}));
jest.mock("../../src/server-helpers", () => ({}));
jest.mock("../../src/nextComment", () => ({}));
jest.mock("../../src/user", () => ({}));

import { DELPHI_ENTITLEMENT_READ } from "../../src/routes/delphi/entitlement";
import Config from "../../src/config";
import { handle_POST_votes_bulk } from "../../src/routes/votes";

const DEFAULT_SOURCE = Config.delphiEntitlement;
let granted: Set<number>;

async function post(p: Record<string, unknown>) {
  const res: any = { statusCode: 200, body: undefined };
  res.status = (code: number) => {
    res.statusCode = code;
    return res;
  };
  res.json = (payload: unknown) => {
    res.body = payload;
    return res;
  };
  await handle_POST_votes_bulk({ p: { zid: ZID, ...p }, body: {} } as any, res);
  return { status: res.statusCode, body: res.body };
}

beforeEach(() => {
  jest.clearAllMocks();
  granted = new Set();
  mockQuery.mockImplementation(async (sql: string, params) => {
    if (sql === DELPHI_ENTITLEMENT_READ)
      return granted.has(Number(params?.[0])) ? [{ "?column?": 1 }] : [];
    if (sql.includes("SELECT owner FROM conversations"))
      return [{ owner: OWNER_UID }];
    throw new Error(`unexpected query: ${sql}`);
  });
  mockQueryReadOnly.mockRejectedValue(new Error("no replica read expected"));
});

afterEach(() => {
  (Config as { delphiEntitlement: string }).delphiEntitlement = DEFAULT_SOURCE;
  expect(mockQueryReadOnly).not.toHaveBeenCalled();
  expect(mockS3Send).not.toHaveBeenCalled();
  expect(mockSqsSend).not.toHaveBeenCalled();
});

describe.each(["claim", "claim_or_db", "db"])(
  "POLIS_DELPHI_ENTITLEMENT=%s",
  (source) => {
    beforeEach(() => {
      (Config as { delphiEntitlement: string }).delphiEntitlement = source;
    });

    test.each([
      [false, false],
      [false, true],
      [true, false],
      [true, true],
    ])(
      "claim=%p, row=%p: the configured source decides",
      async (claim, row) => {
        if (row) granted.add(OWNER_UID);
        const entitled =
          source === "claim" ? claim : source === "db" ? row : claim || row;
        const reply = await post({ uid: OWNER_UID, delphiEnabled: claim });
        const error = entitled
          ? "polis_err_param_missing_csv_votes"
          : "polis_err_votes_bulk_delphi_disabled";
        const status = entitled ? 400 : 403;
        expect(reply).toEqual({
          status,
          body: { error, message: error, status },
        });
        const reads: unknown[][] = [];
        if (source === "db" || (source === "claim_or_db" && !claim))
          reads.push([DELPHI_ENTITLEMENT_READ, [OWNER_UID]]);
        if (entitled)
          reads.push([
            "SELECT owner FROM conversations WHERE zid = ($1);",
            [ZID],
          ]);
        expect(mockQuery.mock.calls).toEqual(reads);
      }
    );

    test("an entitled non-owner is still refused before the CSV", async () => {
      granted.add(OTHER_UID);
      const reply = await post({ uid: OTHER_UID, delphiEnabled: true });
      expect(reply.status).toBe(403);
      expect(reply.body.error).toBe(
        "polis_err_votes_bulk_not_conversation_owner"
      );
    });
  }
);

test.each([undefined, false, 0, "", null, true, 1, "yes", {}])(
  "default claim mode preserves truthiness and the exact reply for %p without a row read",
  async (delphiEnabled) => {
    expect(DEFAULT_SOURCE).toBe("claim");
    granted.add(OWNER_UID);
    const reply = await post({ uid: OWNER_UID, delphiEnabled });
    const status = delphiEnabled ? 400 : 403;
    const error = delphiEnabled
      ? "polis_err_param_missing_csv_votes"
      : "polis_err_votes_bulk_delphi_disabled";
    expect(reply).toEqual({ status, body: { error, message: error, status } });
    expect(
      mockQuery.mock.calls.every(([sql]) => sql !== DELPHI_ENTITLEMENT_READ)
    ).toBe(true);
  }
);

test("db: revoking a row takes effect on the next request with the same claim", async () => {
  (Config as { delphiEntitlement: string }).delphiEntitlement = "db";
  granted.add(OWNER_UID);
  const caller = { uid: OWNER_UID, delphiEnabled: true };
  expect((await post(caller)).body.error).toBe(
    "polis_err_param_missing_csv_votes"
  );
  granted.delete(OWNER_UID);
  expect((await post(caller)).body.error).toBe(
    "polis_err_votes_bulk_delphi_disabled"
  );
});

test.each(["claim_or_db", "db"])(
  "%s: a failed permission read answers 500 without falling back to the claim",
  async (source) => {
    (Config as { delphiEntitlement: string }).delphiEntitlement = source;
    mockQuery.mockRejectedValue(new Error("generated database failure"));
    const reply = await post({
      uid: OWNER_UID,
      delphiEnabled: source === "db",
    });
    const error = "polis_err_post_votes_bulk";
    expect(reply).toEqual({
      status: 500,
      body: { error, message: error, status: 500 },
    });
    expect(mockQuery.mock.calls).toEqual([
      [DELPHI_ENTITLEMENT_READ, [OWNER_UID]],
    ]);
  }
);
