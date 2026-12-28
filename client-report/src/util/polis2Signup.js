// The path of the admin console's Polis 2 sign-up screen, or null.
//
// Not a setting. webpack.common.js derives it at build time from the same check
// the admin console uses to register the screen (scripts/polis2-signup.cjs):
// the screen's path when POLIS2_SIGNUP_URL is an http(s) address and both of
// the screen's texts are written, otherwise null.
export const polis2SignupPath = (derived = process.env.POLIS2_SIGNUP_DERIVED_PATH) =>
  typeof derived === "string" && derived ? derived : null;
