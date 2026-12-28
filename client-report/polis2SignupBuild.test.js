/**
 * @jest-environment node
 */
/* eslint-env node */
// The report bundle's link to the admin console's Polis 2 sign-up screen is
// derived by webpack.common.js from POLIS2_SIGNUP_URL and the admin's own
// texts, with the check the admin build uses; no setting can supply it.
const derivedPath = ({ address, strayPath, strings } = {}) => {
  const saved = { url: process.env.POLIS2_SIGNUP_URL, path: process.env.POLIS2_SIGNUP_PATH };
  if (address === undefined) delete process.env.POLIS2_SIGNUP_URL;
  else process.env.POLIS2_SIGNUP_URL = address;
  if (strayPath === undefined) delete process.env.POLIS2_SIGNUP_PATH;
  else process.env.POLIS2_SIGNUP_PATH = strayPath;
  try {
    let common;
    jest.isolateModules(() => {
      if (strings) {
        jest.doMock("../scripts/polis2-signup.cjs", () => ({
          ...jest.requireActual("../scripts/polis2-signup.cjs"),
          polis2SignupStringsAt: () => strings,
        }));
      }
      common = require("./webpack.common");
    });
    const define = common.plugins.find((p) => p.constructor.name === "DefinePlugin");
    expect(define.definitions).not.toHaveProperty(["process.env.POLIS2_SIGNUP_PATH"]);
    return JSON.parse(define.definitions["process.env.POLIS2_SIGNUP_DERIVED_PATH"]);
  } finally {
    jest.dontMock("../scripts/polis2-signup.cjs");
    for (const [name, value] of [["POLIS2_SIGNUP_URL", saved.url], ["POLIS2_SIGNUP_PATH", saved.path]]) {
      if (value === undefined) delete process.env[name];
      else process.env[name] = value;
    }
  }
};

const ADDRESS = "https://example.invalid/form";
const MADE_UP = { body: "Made-up body for the test.", link: "Made-up link words" };

test("no address: no link, even with the removed path setting", () => {
  expect(derivedPath()).toBeNull();
  expect(derivedPath({ strayPath: "/account/polis2" })).toBeNull();
});

test("an address with the texts as shipped (blank): no link", () => {
  expect(derivedPath({ address: ADDRESS, strayPath: "/account/polis2" })).toBeNull();
});

test.each([
  ["an address that is not http(s)", "javascript:alert(1)", MADE_UP],
  ["a blank body", ADDRESS, { ...MADE_UP, body: " " }],
  ["a blank link", ADDRESS, { ...MADE_UP, link: "" }],
])("%s: no link", (_, address, strings) => {
  expect(derivedPath({ address, strings })).toBeNull();
});

test("an http(s) address and both texts written: the admin console's path", () => {
  expect(derivedPath({ address: ADDRESS, strings: MADE_UP })).toBe("/account/polis2");
});
