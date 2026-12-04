// Copyright (C) 2012-present, The Authors. This program is free software: you can redistribute it and/or  modify it under the terms of the GNU Affero General Public License, version 3, as published by the Free Software Foundation. This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU Affero General Public License for more details. You should have received a copy of the GNU Affero General Public License along with this program.  If not, see <http://www.gnu.org/licenses/>.

// Whether the signed-in account has Polis 2, as the server answers it.
//
// The console asks the server's GET /api/v3/delphi/me once per signed-in
// account per page load, and never reads the sign-in token itself. That route
// answers through the same function the routes that start Polis 2 work use,
// so a control shown here is a control the server will honour.
//
// Four states:
//   'loading'  signed in, the answer is not in yet: Polis 2 controls hidden,
//              and the "not enabled" branches hidden too
//   'yes'      200 with delphi_entitled true: Polis 2 controls shown
//   'no'       200 with delphi_entitled false, no access token, or 401:
//              controls hidden, the "not enabled" branches shown as before
//   'unknown'  anything else (network error, the 10 s abort, any other
//              status, a body that is not the expected JSON): controls
//              hidden, POLIS2_UNKNOWN_TEXT in place of the "not enabled"
//              branches
//
// The answer is kept in memory only, never in browser storage.

import { createContext, useContext, useEffect, useRef, useState } from 'react'
import PropTypes from 'prop-types'

import PolisNet from './net'
import URLs from './url'
import { reportClientFetch } from './clientErrors'
import { useUser } from './auth'

export const POLIS2_LOADING = 'loading'
export const POLIS2_YES = 'yes'
export const POLIS2_NO = 'no'
export const POLIS2_UNKNOWN = 'unknown'

export const POLIS2_UNKNOWN_TEXT =
  'Polis 2 access could not be checked. Reload the page to try again.'

const DELPHI_ME_PATH = '/api/v3/delphi/me'
const REQUEST_TIMEOUT_MS = 10000

// What a failed check means. This is the one place that decides it: every
// failure below returns through here, and every call site only reads the
// state. Today a failure is 'unknown' (controls hidden, the line shown).
const whenTheCheckFails = () => POLIS2_UNKNOWN

const TIMED_OUT = {}

const askTheServer = async (token, fetchImpl, signal) => {
  const response = await fetchImpl(URLs.urlPrefix + DELPHI_ME_PATH.slice(1), {
    method: 'GET',
    headers: { Authorization: `Bearer ${token}` },
    cache: 'no-store',
    signal
  })
  if (response.status === 401) return POLIS2_NO
  if (response.status !== 200) return whenTheCheckFails()
  let body
  try {
    body = await response.json()
  } catch (error) {
    reportClientFetch(error, DELPHI_ME_PATH)
    return whenTheCheckFails()
  }
  if (body && body.delphi_entitled === true) return POLIS2_YES
  if (body && body.delphi_entitled === false) return POLIS2_NO
  return whenTheCheckFails()
}

// The pure part: one request, one answer. It never rejects.
export async function fetchPolis2Access(getToken, fetchImpl = fetch) {
  let token
  try {
    token = await getToken()
  } catch {
    return whenTheCheckFails()
  }
  if (!token) return POLIS2_NO

  const controller = typeof AbortController === 'function' ? new AbortController() : null
  let timer = null
  const deadline = new Promise((resolve) => {
    timer = setTimeout(() => {
      if (controller) controller.abort()
      resolve(TIMED_OUT)
    }, REQUEST_TIMEOUT_MS)
  })
  try {
    const answer = await Promise.race([
      askTheServer(token, fetchImpl, controller ? controller.signal : undefined),
      deadline
    ])
    return answer === TIMED_OUT ? whenTheCheckFails() : answer
  } catch {
    return whenTheCheckFails()
  } finally {
    clearTimeout(timer)
  }
}

// Outside a provider nothing is shown, as while the answer loads.
const Polis2AccessContext = createContext(POLIS2_LOADING)

export const Polis2AccessProvider = ({ children }) => {
  const userContext = useUser()
  const uid = userContext?.user?.uid
  const signedIn = uid !== undefined && uid !== null
  const [answer, setAnswer] = useState({ uid: null, value: POLIS2_LOADING })
  // The request for the current account, so that a re-run of the effect for
  // the same account never sends a second one.
  const asked = useRef({ uid: null, promise: null })

  useEffect(() => {
    if (!signedIn) {
      asked.current = { uid: null, promise: null }
      return undefined
    }
    if (asked.current.uid !== uid || !asked.current.promise) {
      asked.current = { uid, promise: fetchPolis2Access(PolisNet.getAccessTokenSilentlySPA) }
    }
    let current = true
    asked.current.promise.then((value) => {
      if (current) setAnswer({ uid, value })
    })
    return () => {
      current = false
    }
  }, [uid, signedIn])

  // An answer given for another account is never shown.
  const value = signedIn && answer.uid === uid ? answer.value : POLIS2_LOADING
  return <Polis2AccessContext.Provider value={value}>{children}</Polis2AccessContext.Provider>
}

Polis2AccessProvider.propTypes = {
  children: PropTypes.node.isRequired
}

export const usePolis2Access = () => useContext(Polis2AccessContext)
