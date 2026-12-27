/* globals jest */
// The request recorder: every request a component sends, read at the transport.
//   const net = recordRequests({ respond })   // before render; net.restore() after
// It replaces global fetch, which the admin network helper (util/net.js) and the
// components' own fetch calls both go through, and gives the helper a sign-in
// token so its requests are sent (pass token: null for none). Each request is
// kept in net.requests, in the order sent: { method, path, query, url, body,
// rawBody, auth }. body is the parsed JSON body (key order kept), rawBody the
// string sent. respond(request) returns the reply: a plain value is a 200 JSON
// body, reply(status, body) any other status, a promise holds the reply until it
// settles (see deferred()), a throw rejects the fetch. Nothing else is stubbed.
import { setOidcTokenGetter } from './util/net'

const REPLY = Symbol('reply')

export const reply = (status, body = null) => ({ [REPLY]: true, status, body })

export const deferred = () => {
  let resolve
  let reject
  const promise = new Promise((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

const readHeaders = (headers) => {
  const out = {}
  if (!headers) return out
  const entries =
    typeof headers.forEach === 'function' && !Array.isArray(headers)
      ? (() => {
          const list = []
          headers.forEach((value, key) => list.push([key, value]))
          return list
        })()
      : Array.isArray(headers)
        ? headers
        : Object.entries(headers)
  for (const [key, value] of entries) out[key.toLowerCase()] = value
  return out
}

const parseBody = (raw) => {
  if (typeof raw !== 'string') return raw ?? null
  try {
    return JSON.parse(raw)
  } catch {
    return raw
  }
}

const makeResponse = (status, body) => {
  const text =
    body === null || body === undefined
      ? ''
      : typeof body === 'string'
        ? body
        : JSON.stringify(body)
  const response = {
    status,
    ok: status >= 200 && status < 300,
    statusText: String(status),
    headers: { get: (name) => (name.toLowerCase() === 'content-type' ? 'application/json' : null) },
    json: () => Promise.resolve(JSON.parse(text)),
    text: () => Promise.resolve(text),
    clone: () => makeResponse(status, body)
  }
  return response
}

export function recordRequests({ respond = () => ({}), token = 'made-up-access-token' } = {}) {
  const originalFetch = globalThis.fetch
  const requests = []

  globalThis.fetch = jest.fn((input, init = {}) => {
    const href = typeof input === 'string' ? input : input.url
    const url = new URL(href, window.location.href)
    const headers = readHeaders(init.headers)
    const rawBody = init.body ?? null
    const request = {
      method: (init.method || 'GET').toUpperCase(),
      path: url.pathname,
      query: url.search,
      url: url.pathname + url.search,
      body: parseBody(rawBody),
      rawBody,
      auth: headers.authorization || null
    }
    requests.push(request)

    return new Promise((resolve, reject) => {
      const signal = init.signal
      if (signal) {
        const abort = () => {
          const error = new Error('The operation was aborted.')
          error.name = 'AbortError'
          reject(error)
        }
        if (signal.aborted) return abort()
        signal.addEventListener('abort', abort)
      }
      Promise.resolve()
        .then(() => respond(request))
        .then((answer) =>
          answer && answer[REPLY]
            ? makeResponse(answer.status, answer.body)
            : makeResponse(200, answer === undefined ? {} : answer)
        )
        .then(resolve, reject)
    })
  })

  if (token !== null) setOidcTokenGetter(() => Promise.resolve(token))

  return {
    requests,
    // Requests that are not reads.
    writes: () => requests.filter((r) => r.method !== 'GET' && r.method !== 'HEAD'),
    // "METHOD /path?query" for each request, in the order sent.
    lines: () => requests.map((r) => `${r.method} ${r.url}`),
    clear: () => requests.splice(0, requests.length),
    restore: () => {
      globalThis.fetch = originalFetch
      if (token !== null) setOidcTokenGetter(null)
    }
  }
}
