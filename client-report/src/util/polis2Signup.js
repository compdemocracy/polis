// The path of the admin console's Polis 2 sign-up screen, or null.
//
// POLIS2_SIGNUP_PATH is a build input of this report bundle, fixed in at build
// time (webpack.common.js), as AUTH_ISSUER is. It is set only where the admin
// console's screen is on: its address set and its texts written. Unset (the
// default), empty, or anything other than a path on this site counts as unset.
export const polis2SignupPath = (value = process.env.POLIS2_SIGNUP_PATH) => {
  if (typeof value !== "string") return null;
  const path = value.trim();
  if (!path.startsWith("/") || path.startsWith("//") || path.includes("\\")) return null;
  return path;
};
