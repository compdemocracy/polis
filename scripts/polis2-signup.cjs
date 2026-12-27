// The admin console's Polis 2 sign-up screen: its path, and the one check of
// whether it is on. Both builds use this file: the admin bundle shows the
// screen and its navigation item only when polis2Signup() returns a value, and
// the report bundle's webpack config derives the report's link from the same
// check (polis2SignupReportPath), so the report never links to the screen
// where the admin console has not registered it. Pure: no process.env here;
// each caller passes the address and the texts.

// Under /account, which the proxy and the server already send to the admin
// page, so a reload or a direct link reaches it.
const POLIS2_SIGNUP_PATH = '/account/polis2';

// The sign-up address comes only from the deployment setting
// POLIS2_SIGNUP_URL, fixed in at build time. Unset, empty, or anything other
// than an http(s) address counts as unset.
const polis2SignupAddress = (value) => {
  if (typeof value !== 'string') return null;
  const address = value.trim();
  if (!address) return null;
  let parsed;
  try {
    parsed = new URL(address);
  } catch {
    return null;
  }
  return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? address : null;
};

const written = (text) => (typeof text === 'string' ? text.trim() : '');

// The screen is on only when the address is set and both of its texts
// (client-admin/src/strings/polis2Signup.js) are written; otherwise null.
const polis2Signup = (value, strings) => {
  const address = polis2SignupAddress(value);
  const body = written(strings && strings.body);
  const link = written(strings && strings.link);
  if (!address || !body || !link) return null;
  return { address, body, link };
};

// What the report bundle is given: the screen's path where it is on, else null.
const polis2SignupReportPath = (value, strings) =>
  polis2Signup(value, strings) ? POLIS2_SIGNUP_PATH : null;

// The admin console's texts, read at build time by a build that is not the
// admin's own (the report's webpack config). Loaded with Node's own require
// (process.getBuiltinModule), not the caller's: the file is an ES module, which
// Node loads and a test runner's require may not. A build that cannot see the file gets null, which
// means no link.
const polis2SignupStringsAt = (file) => {
  const nodeRequire = process.getBuiltinModule('node:module').createRequire(__filename);
  try {
    const loaded = nodeRequire(file);
    return (loaded && loaded.default) || loaded || null;
  } catch (error) {
    if (error && error.code === 'MODULE_NOT_FOUND') return null;
    throw error;
  }
};

module.exports = {
  POLIS2_SIGNUP_PATH,
  polis2Signup,
  polis2SignupAddress,
  polis2SignupReportPath,
  polis2SignupStringsAt,
};
