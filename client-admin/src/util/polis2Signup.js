import polis2SignupStrings from '../strings/polis2Signup'
import polis2SignupShared from '../../../scripts/polis2-signup.cjs'

// The path and the check live in scripts/polis2-signup.cjs, which the report
// build also uses to decide whether its link to this screen exists.
export const POLIS2_SIGNUP_PATH = polis2SignupShared.POLIS2_SIGNUP_PATH

// The sign-up address comes only from the deployment setting
// POLIS2_SIGNUP_URL, fixed into the bundle at build time. Unset, empty, or
// anything other than an http(s) address counts as unset.
export const polis2SignupAddress = (value = process.env.POLIS2_SIGNUP_URL) =>
  polis2SignupShared.polis2SignupAddress(value)

// The screen and its navigation item exist only when the address is set and
// both of its texts are written; otherwise null.
export const polis2Signup = (
  value = process.env.POLIS2_SIGNUP_URL,
  strings = polis2SignupStrings
) => polis2SignupShared.polis2Signup(value, strings)
