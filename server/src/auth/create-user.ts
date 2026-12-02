import type { PoolClient } from "pg";
import _ from "underscore";
import { generateTokenP } from "./generate-token";
import Config from "../config";
import logger from "../utils/logger";
import pg from "../db/pg-query";

function generateAndRegisterZinvite(
  zid: number,
  generateShort: any,
  client?: PoolClient
) {
  let len = 10;
  if (generateShort) {
    len = 6;
  }
  return generateTokenP(len, false).then(function (zinvite: string) {
    const sql =
      "INSERT INTO zinvites (zid, zinvite, created, uuid) VALUES ($1, $2, default, gen_random_uuid());";
    const params = [zid, zinvite];
    return (client ? client.query(sql, params) : pg.queryP(sql, params)).then(
      function (_rows: any) {
        return zinvite;
      }
    );
  });
}

async function createAnonUser(): Promise<number> {
  return new Promise((resolve, reject) => {
    pg.query(
      "INSERT INTO users (created) VALUES (default) RETURNING uid;",
      [],
      function (err: any, results: { rows: { uid: number }[] }) {
        if (err || !results || !results.rows || !results.rows.length) {
          logger.error("polis_err_create_empty_user", err);
          reject(new Error("polis_err_create_empty_user"));
          return;
        }
        resolve(results.rows[0].uid);
      }
    );
  });
}

/**
 * A sign-in that has no mapping yet carries the email address of an existing
 * account, and its token does not say that address is confirmed. The account
 * is not given to it, and nothing has been written when this is thrown.
 */
class EmailUnconfirmedError extends Error {
  readonly code = "polis_err_email_unconfirmed";
  constructor() {
    super("polis_err_email_unconfirmed");
    this.name = "EmailUnconfirmedError";
  }
}

/**
 * Whether the token says its email address is confirmed: the namespaced claim
 * (`<namespace>email_verified`) when the token carries one, otherwise the
 * standard `email_verified` claim. Only the boolean `true` counts. A missing
 * claim is treated as not confirmed, as is any other value (a string "true"
 * among them).
 */
function emailConfirmed(oidcUser: any, namespace: string | null): boolean {
  const namespaced = namespace
    ? oidcUser[`${namespace}email_verified`]
    : undefined;
  const claim = namespaced !== undefined ? namespaced : oidcUser.email_verified;
  return claim === true;
}

/**
 * Get or create a user ID based on OIDC subject (sub)
 * This function handles the OIDC → local user mapping using the oidc_user_mappings table
 * Uses database-level upsert operations to handle race conditions more robustly
 *
 * A subject that already has a mapping gets its account with one indexed
 * read. A new subject whose email no account has gets a new account. A new
 * subject whose email an existing account has is given that account only when
 * its token says the address is confirmed (`emailConfirmed`); otherwise
 * EmailUnconfirmedError is thrown and nothing is written.
 */
async function getOrCreateUserIDFromOidcSub(
  oidcSub: string,
  oidcUser: any,
  retryCount = 0
): Promise<number> {
  const maxRetries = 3;
  const retryDelay = 100 + Math.random() * 200; // 100-300ms jitter

  // Extract email from either standard claims or custom namespace claims
  const namespace = Config.authNamespace;
  const email = oidcUser.email || oidcUser[`${namespace}email`];
  const name =
    oidcUser.name || oidcUser[`${namespace}name`] || oidcUser.nickname;

  // Validate required fields upfront
  if (!email) {
    throw new Error(
      `OIDC user missing email. Sub: ${oidcSub}, User: ${JSON.stringify(
        oidcUser
      )}`
    );
  }

  const displayName = name || oidcUser.nickname || email.split("@")[0];
  const username = oidcUser.nickname || email.split("@")[0];

  // Use a single transaction to handle the entire user creation/mapping process
  // This prevents race conditions by ensuring atomicity
  try {
    const result = await pg.withTransaction(async (client) => {
      const mapping = await client.query(
        "SELECT uid FROM oidc_user_mappings WHERE oidc_sub = $1",
        [oidcSub]
      );
      if (mapping.rows.length > 0) return mapping.rows[0].uid;

      // A new account when no account has this email. On a conflict nothing
      // is written here: the existing account is decided on below.
      const created = await client.query(
        `INSERT INTO users (email, hname, username, is_owner, created)
         VALUES ($1, $2, $3, $4, now_as_millis())
         ON CONFLICT (email) DO NOTHING
         RETURNING uid`,
        [email, displayName, username, true]
      );
      if (created.rows.length > 0) {
        const newUid = created.rows[0].uid;
        await client.query(
          "INSERT INTO oidc_user_mappings (oidc_sub, uid, created) VALUES ($1, $2, now_as_millis()) ON CONFLICT (oidc_sub) DO NOTHING",
          [oidcSub, newUid]
        );
        return newUid;
      }

      // An existing account has this email. Read under READ COMMITTED after
      // the conflict, so a concurrent first sign-in by this same subject is
      // seen with its mapping.
      const existing = await client.query(
        `SELECT u.uid, m.oidc_sub
           FROM users u LEFT JOIN oidc_user_mappings m ON m.uid = u.uid
          WHERE u.email = $1`,
        [email]
      );
      if (!existing.rows.length)
        throw new Error("Failed to create or find user");
      if (existing.rows[0].oidc_sub === oidcSub) {
        logger.info(
          `Mapping already exists for OIDC sub ${oidcSub}: uid ${existing.rows[0].uid}`
        );
        return existing.rows[0].uid;
      }
      if (!emailConfirmed(oidcUser, namespace)) {
        logger.warn(
          `polis_err_email_unconfirmed: a new OIDC sub ${oidcSub} carries the email of local user ${existing.rows[0].uid}; its token does not say the email is confirmed. Nothing written.`
        );
        throw new EmailUnconfirmedError();
      }

      // Confirmed: the account takes this sign-in, and its names, as before.
      const user = await client.query(
        "UPDATE users SET hname = $2, username = $3 WHERE uid = $1 RETURNING uid",
        [existing.rows[0].uid, displayName, username]
      );
      if (!user.rows.length) throw new Error("Failed to create or find user");
      const uid = user.rows[0].uid;
      const existingMapping = await client.query(
        "SELECT oidc_sub FROM oidc_user_mappings WHERE uid = $1",
        [uid]
      );
      if (existingMapping.rows.length > 0) {
        const existingOidcSub = existingMapping.rows[0].oidc_sub;
        if (existingOidcSub === oidcSub) {
          logger.info(
            `Mapping already exists for OIDC sub ${oidcSub}: uid ${uid}`
          );
          return uid;
        }
        // A new sign-in whose email is confirmed takes this account, as before.
        logger.warn(
          `Local user ${uid} (${email}) was mapped to old OIDC sub ${existingOidcSub}. Overwriting with new mapping for ${oidcSub}.`
        );
        await client.query(
          "DELETE FROM oidc_user_mappings WHERE oidc_sub = $1 OR uid = $2",
          [oidcSub, uid]
        );
        await client.query(
          "INSERT INTO oidc_user_mappings (oidc_sub, uid, created) VALUES ($1, $2, now_as_millis())",
          [oidcSub, uid]
        );
      } else {
        await client.query(
          "INSERT INTO oidc_user_mappings (oidc_sub, uid, created) VALUES ($1, $2, now_as_millis()) ON CONFLICT (oidc_sub) DO NOTHING",
          [oidcSub, uid]
        );
      }
      return uid;
    });

    return result;
  } catch (error: any) {
    if (error instanceof EmailUnconfirmedError) throw error;
    logger.error(
      `Failed to get or create user for OIDC sub ${oidcSub}:`,
      error
    );

    // Handle specific constraint violations with retry logic
    if (error.code === "23505") {
      // Handle oidc_user_mappings primary key constraint violation
      if (error.constraint === "oidc_user_mappings_pkey") {
        if (retryCount < maxRetries) {
          logger.warn(
            `OIDC mapping constraint violation (attempt ${retryCount + 1}/${
              maxRetries + 1
            }), retrying after ${retryDelay}ms for sub: ${oidcSub}`
          );

          // Wait with jitter to reduce collision probability
          await new Promise((resolve) => setTimeout(resolve, retryDelay));

          // Retry with incremented count
          return getOrCreateUserIDFromOidcSub(
            oidcSub,
            oidcUser,
            retryCount + 1
          );
        } else {
          // Max retries exceeded, try to find existing mapping
          logger.error(
            `Max retries exceeded for OIDC sub ${oidcSub}, attempting final lookup`
          );

          try {
            const finalResult = await new Promise<number>((resolve, reject) => {
              pg.query_readOnly(
                "SELECT uid FROM oidc_user_mappings WHERE oidc_sub = $1",
                [oidcSub],
                (err: any, results: { rows: any[] }) => {
                  if (err) return reject(err);
                  if (!results.rows.length) {
                    return reject(
                      new Error(
                        `OIDC mapping not found after retries for sub: ${oidcSub}`
                      )
                    );
                  }
                  logger.info(
                    `Found existing mapping after retries for OIDC sub ${oidcSub}: uid ${results.rows[0].uid}`
                  );
                  resolve(results.rows[0].uid);
                }
              );
            });
            return finalResult;
          } catch (lookupError) {
            logger.error(
              `Final lookup failed for OIDC sub ${oidcSub}:`,
              lookupError
            );
            throw new Error(
              `Unable to create or find user mapping for OIDC sub: ${oidcSub}. This may be due to high concurrency. Please try again.`
            );
          }
        }
      }

      // Handle other constraint violations (users_email_key, oidc_user_mappings_uid_key)
      else if (
        error.constraint === "users_email_key" ||
        error.constraint === "oidc_user_mappings_uid_key"
      ) {
        logger.warn(
          `Constraint violation detected for ${email}, attempting recovery...`
        );

        try {
          // Try to find the existing user and handle mapping conflicts
          const recoveryResult = await new Promise<number>(
            (resolve, reject) => {
              pg.query_readOnly(
                "SELECT uid FROM users WHERE LOWER(email) = LOWER($1)",
                [email],
                (err: any, results: { rows: any[] }) => {
                  if (err) return reject(err);
                  if (!results.rows.length) {
                    return reject(
                      new Error(
                        `User with email ${email} not found during recovery`
                      )
                    );
                  }

                  const uid = results.rows[0].uid;

                  // Check if there's already a mapping for this uid
                  pg.query_readOnly(
                    "SELECT oidc_sub FROM oidc_user_mappings WHERE uid = $1",
                    [uid],
                    (
                      mappingCheckErr: any,
                      mappingCheckResult: { rows: any[] }
                    ) => {
                      if (mappingCheckErr) return reject(mappingCheckErr);

                      if (mappingCheckResult.rows.length > 0) {
                        const existingOidcSub =
                          mappingCheckResult.rows[0].oidc_sub;
                        if (existingOidcSub === oidcSub) {
                          // Mapping already exists for this oidc_sub
                          logger.info(
                            `Recovery: mapping already exists for OIDC sub ${oidcSub}: uid ${uid}`
                          );
                          resolve(uid);
                        } else if (!emailConfirmed(oidcUser, namespace)) {
                          // The account is not given to an unconfirmed
                          // sign-in here either.
                          reject(new EmailUnconfirmedError());
                        } else {
                          // Different mapping exists - this is expected with test data
                          logger.warn(
                            `Recovery: uid ${uid} already mapped to ${existingOidcSub}, not creating new mapping for ${oidcSub}`
                          );
                          resolve(uid);
                        }
                      } else if (!emailConfirmed(oidcUser, namespace)) {
                        reject(new EmailUnconfirmedError());
                      } else {
                        // No mapping exists, create one
                        pg.query(
                          "INSERT INTO oidc_user_mappings (oidc_sub, uid, created) VALUES ($1, $2, now_as_millis()) ON CONFLICT (oidc_sub) DO NOTHING",
                          [oidcSub, uid],
                          (mappingErr: any) => {
                            if (mappingErr) return reject(mappingErr);
                            logger.info(
                              `Recovery successful: linked existing user ${uid} to OIDC sub ${oidcSub}`
                            );
                            resolve(uid);
                          }
                        );
                      }
                    }
                  );
                }
              );
            }
          );

          return recoveryResult;
        } catch (recoveryError) {
          if (recoveryError instanceof EmailUnconfirmedError) {
            logger.warn(
              `polis_err_email_unconfirmed: recovery for OIDC sub ${oidcSub} refused; nothing written.`
            );
            throw recoveryError;
          }
          logger.error("Recovery attempt failed:", recoveryError);
          throw new Error(
            `Unable to create or find user for email: ${email}. Original error: ${error.message}, Recovery error: ${recoveryError}`
          );
        }
      }
    }

    // Re-throw other errors
    throw error;
  }
}

export {
  createAnonUser,
  EmailUnconfirmedError,
  generateAndRegisterZinvite,
  getOrCreateUserIDFromOidcSub,
};
