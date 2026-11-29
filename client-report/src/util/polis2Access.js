// Whether the signed-in account may start Polis 2 work, asked of the server.
//
// The server decides this (GET /api/v3/delphi/me answers from the same check
// the routes that start Polis 2 work use), so the page never reads the answer
// out of the sign-in token itself. A control shown here is a control the server
// will honour.
//
// One request per signed-in token per page load: the answer is kept in memory
// for that token and asked again only when the token changes (sign-out, sign-in,
// a renewed token). Never retried on a timer and never written to
// localStorage or sessionStorage.

import { useEffect, useState } from "react";
import URLs from "./url";
import { reportClientFetch } from "./clientErrors";

export const POLIS2_LOADING = "loading";
export const POLIS2_YES = "yes";
export const POLIS2_NO = "no";
export const POLIS2_UNKNOWN = "unknown";

export const POLIS2_UNKNOWN_TEXT =
  "Polis 2 access could not be checked. Reload the page to try again.";

const ME_PATH = "api/v3/delphi/me";
const TIMEOUT_MS = 10000;

// A check that did not get an answer: a network error, the 10 s abort, any
// status other than 200 or 401, a body that is not JSON, a missing or
// non-boolean field.
const FAILED = "failed";

// What a failed check means for the page. This is the one place that decides
// it: today a failure hides the Polis 2 controls and the page says why
// (POLIS2_UNKNOWN). Every failure reaches the page through this function, with
// the token in hand, so a different ruling is a change here alone.
// eslint-disable-next-line no-unused-vars
function whenCheckFailed(authToken) {
  return POLIS2_UNKNOWN;
}

function fromBody(text) {
  let body;
  try {
    body = JSON.parse(text);
  } catch (error) {
    reportClientFetch(error, "/" + ME_PATH);
    return FAILED;
  }
  if (body && typeof body.delphi_entitled === "boolean") {
    return body.delphi_entitled ? POLIS2_YES : POLIS2_NO;
  }
  return FAILED;
}

// The pure part: one request, one answer, never throws.
//   no token        -> "no", and no request is sent
//   200 + true      -> "yes"
//   200 + false     -> "no"
//   401             -> "no"
//   anything else   -> whenCheckFailed: "unknown"
export async function fetchPolis2Access(authToken, fetchImpl = fetch) {
  if (!authToken) return POLIS2_NO;

  const controller =
    typeof AbortController === "function" ? new AbortController() : null;
  let timer;
  const timedOut = new Promise((resolve) => {
    timer = setTimeout(() => {
      if (controller) controller.abort();
      resolve(FAILED);
    }, TIMEOUT_MS);
  });

  const answered = (async () => {
    try {
      const response = await fetchImpl(URLs.urlPrefix + ME_PATH, {
        method: "GET",
        headers: { Authorization: `Bearer ${authToken}` },
        credentials: "omit",
        ...(controller && { signal: controller.signal }),
      });
      if (response.status === 401) return POLIS2_NO;
      if (response.status !== 200) return FAILED;
      return fromBody(await response.text());
    } catch {
      return FAILED;
    }
  })();

  let answer;
  try {
    answer = await Promise.race([answered, timedOut]);
  } finally {
    clearTimeout(timer);
  }
  return answer === FAILED ? whenCheckFailed(authToken) : answer;
}

// The answer for each token asked this page load, so a remounted component
// does not ask again.
const asked = new Map();

function askOnce(authToken) {
  if (!asked.has(authToken)) asked.set(authToken, fetchPolis2Access(authToken));
  return asked.get(authToken);
}

// The state for the page to follow: "loading" until the answer is in, then
// "yes", "no" or "unknown". No token is "no" at once, with no request. The
// answer is held with the token it belongs to, so after a sign-out or a new
// token the page never shows the previous token's answer, not even for one
// render.
export function usePolis2Access(authToken) {
  const [held, setHeld] = useState({ token: undefined, answer: POLIS2_NO });

  useEffect(() => {
    if (!authToken) return undefined;
    let current = true;
    askOnce(authToken).then((answer) => {
      if (current) setHeld({ token: authToken, answer });
    });
    return () => {
      current = false;
    };
  }, [authToken]);

  if (!authToken) return POLIS2_NO;
  return held.token === authToken ? held.answer : POLIS2_LOADING;
}
