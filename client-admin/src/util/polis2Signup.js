import polis2SignupStrings from '../strings/polis2Signup'

// Under /account, which the proxy and the server already send to the admin
// page, so a reload or a direct link reaches it.
export const POLIS2_SIGNUP_PATH = '/account/polis2'

// The sign-up address comes only from the deployment setting
// POLIS2_SIGNUP_URL, fixed into the bundle at build time. Unset, empty, or
// anything other than an http(s) address counts as unset.
export const polis2SignupAddress = (value = process.env.POLIS2_SIGNUP_URL) => {
  if (typeof value !== 'string') return null
  const address = value.trim()
  if (!address) return null
  let parsed
  try {
    parsed = new URL(address)
  } catch {
    return null
  }
  return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? address : null
}

const written = (text) => (typeof text === 'string' ? text.trim() : '')

// The screen and its navigation item exist only when the address is set and
// both of its texts are written; otherwise null.
export const polis2Signup = (
  value = process.env.POLIS2_SIGNUP_URL,
  strings = polis2SignupStrings
) => {
  const address = polis2SignupAddress(value)
  const body = written(strings?.body)
  const link = written(strings?.link)
  if (!address || !body || !link) return null
  return { address, body, link }
}
