// The admin console's conditional diagnostic write, POST /api/v3/clientErrors,
// read at both of its transports. As in the page (public/index.html, built by
// webpack.config.js from util/clientErrorReporter.js), the prelude is installed
// before any application module, over recording transports: navigator.sendBeacon,
// and the fetch the prelude keeps as its original (its fallback when the beacon
// is refused). The application's own fetch calls then go through the prelude's
// wrapper, as in a browser. Each test gets a fresh install, removed afterwards,
// and starts clean even when the test before it failed or ran out of budget.
//
// What this cannot show: jsdom fires no unhandledrejection event, so each
// rejection Jest records is dispatched as the browser would dispatch it; and
// frames in jsdom are file paths, which the reporter drops, so stacks are empty
// here where a browser's carry bundle locations (which can separate signatures).
import fs from 'fs'
import path from 'path'
import { act, cleanup, configure, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

jest.mock('react-oidc-context', () => ({
  useAuth: () => require('./test-utils').mockAuth
}))

const clientErrorPrelude = require('../../scripts/client-error-prelude.cjs')

const BUILD = '0123456789abcdef0123456789abcdef01234567'
const PRELUDE = clientErrorPrelude(
  path.join(__dirname, 'util/clientErrorReporter.js'),
  'admin',
  BUILD
)
const ENDPOINT = 'http://localhost/api/v3/clientErrors'
const TEXT = 'text/plain;charset=UTF-8'
// A Blob's type is the type given, in lower case.
const BLOB_TEXT = 'text/plain;charset=utf-8'
const NOW = 1767000000000
const CREATE = 'Create report link'
const USER = { uid: 4242, email: 'owner@example.invalid' }
const ROWS = [{ report_id: 'r-made-up-1', modified: String(NOW - 3600000), mod_level: -2 }]

// The server, as far as the Reports screen and its shell need one.
const answers =
  ({ whoami = { ops: false }, list = ROWS, create = { report_id: 'r-made-up-new' } } = {}) =>
  (request) => {
    switch (`${request.method} ${request.path}`) {
      case 'GET /api/v3/users':
        return USER
      case 'GET /api/v3/delphi/me':
        return { delphi_entitled: false }
      case 'GET /api/v3/ops/whoami':
        return whoami
      case 'GET /api/v3/conversations':
        return {
          conversation_id: 'convA',
          topic: 'A made-up topic',
          is_active: true,
          is_mod: true,
          is_owner: true,
          treevite_enabled: false
        }
      case 'GET /api/v3/reports':
        return list
      case 'POST /api/v3/reports':
        return create
      case 'POST /api/v3/clientErrors':
        return { status: 202, body: null }
      default:
        return { status: 404, body: null }
    }
  }
const refused = (status) => ({ status, body: { error: 'made-up' } })

// The first require of the application's module tree (transformed, and
// instrumented under coverage) is the one costly step of this file. It runs in
// the first test that renders, the clean load, under that test's own install, so
// that what the import sends is recorded and checked with the render and pagehide;
// that test has the wide load budget. Each other test, and each of Testing
// Library's waits, has a wide budget too, so a box loaded by other suites does not
// fail them.
const LOAD_BUDGET_MS = 120000
const TEST_BUDGET_MS = 30000
const RESET_BUDGET_MS = 60000
jest.setTimeout(TEST_BUDGET_MS)
configure({ asyncUtilTimeout: 10000 })

const response = (status, body) => {
  const text = body === null || body === undefined ? '' : JSON.stringify(body)
  return {
    status,
    ok: status >= 200 && status < 300,
    statusText: String(status),
    headers: { get: (name) => (name.toLowerCase() === 'content-type' ? 'application/json' : null) },
    json: () => Promise.resolve(JSON.parse(text)),
    text: () => Promise.resolve(text),
    clone: () => response(status, body)
  }
}

let sent // every fetch that reached the transport: { method, path, url, auth, rawBody, init }
let beacons // every beacon attempt: { url, type, blob, accepted }
let held // the reporter's delayed flushes, held: the delay of each
let installed // what install() replaced, to put back

// The recording transports, then the prelude over them, as the document does.
// Each install records into its own lists, so that nothing left over from an
// earlier install can add to the running test's.
const install = ({ respond, beacon = () => true }) => {
  const record = { sent: [], beacons: [], held: [] }
  sent = record.sent
  beacons = record.beacons
  held = record.held
  window.sessionStorage.clear()
  jest.spyOn(Date, 'now').mockReturnValue(NOW)
  const before = {
    fetch: window.fetch,
    setTimeout: window.setTimeout,
    error: console.error,
    warn: console.warn,
    open: XMLHttpRequest.prototype.open,
    send: XMLHttpRequest.prototype.send
  }
  window.fetch = (input, init = {}) => {
    const url = new URL(typeof input === 'string' ? input : input.url, window.location.href)
    const headers = init.headers || {}
    const request = {
      method: (init.method || 'GET').toUpperCase(),
      path: url.pathname,
      url: url.href,
      auth: headers.Authorization || headers.authorization || null,
      rawBody: init.body ?? null,
      init
    }
    record.sent.push(request)
    return Promise.resolve()
      .then(() => respond(request))
      .then((answer) =>
        answer && typeof answer.status === 'number' && 'body' in answer
          ? response(answer.status, answer.body)
          : response(200, answer)
      )
  }
  Object.defineProperty(window.navigator, 'sendBeacon', {
    configurable: true,
    writable: true,
    value: (url, blob) => {
      const attempt = { url, type: blob.type, blob, accepted: false }
      record.beacons.push(attempt)
      attempt.accepted = beacon()
      return attempt.accepted
    }
  })
  // The reporter's own delayed flush (a repeat waits for it, or for pagehide) is
  // held and recorded, not left to the wall clock: on a loaded box it could fire
  // between a test's steps, and one left by an earlier install could fire into a
  // later test. The tests assert what is sent at once and what is sent at pagehide.
  window.setTimeout = function (callback, delay, ...rest) {
    if (/\bat schedule \(eval at /.test(new Error().stack)) {
      record.held.push(delay)
      return -record.held.length
    }
    return before.setTimeout.call(this, callback, delay, ...rest)
  }
  // Quiet consoles under the prelude; it wraps them as it wraps the browser's.
  console.error = jest.fn()
  console.warn = jest.fn()
  // Listeners the prelude adds, so that they can be removed afterwards.
  const listeners = []
  const track = (target) => {
    const add = target.addEventListener
    target.addEventListener = function (name, callback, capture) {
      listeners.push([target, name, callback, capture])
      return add.call(this, name, callback, capture)
    }
  }
  track(window)
  track(document)
  new Function(PRELUDE)()
  delete window.addEventListener
  delete document.addEventListener
  // React's act() warnings exist only under a test runner; a browser has none.
  const reported = console.error
  console.error = function (...args) {
    if (typeof args[0] === 'string' && args[0].includes('not wrapped in act')) return
    return reported.apply(this, args)
  }
  installed = { before, listeners }
}

const uninstall = () => {
  if (!installed) return
  const { before, listeners } = installed
  installed = null
  listeners.forEach(([target, name, callback, capture]) =>
    target.removeEventListener(name, callback, capture)
  )
  window.fetch = before.fetch
  window.setTimeout = before.setTimeout
  console.error = before.error
  console.warn = before.warn
  XMLHttpRequest.prototype.open = before.open
  XMLHttpRequest.prototype.send = before.send
  delete window.navigator.sendBeacon
  delete window.__polisClientErrorReporters
  window.sessionStorage.clear()
}

let App
let rootReducer
let theme
let setOidcTokenGetter
let resetOpsAccessForTests
let mockAuth

// Application modules load after the first prelude, as the bundle loads after
// the document's inline script.
const loadApplication = () => {
  if (App) return
  process.env = {
    ...process.env,
    POLIS_BUILD_INFO: { version_display: '0.0.0+test', commit: BUILD, distance: 0 }
  }
  ;({ setOidcTokenGetter } = require('./util/net'))
  ;({ resetOpsAccessForTests } = require('./components/ops/useOpsAccess'))
  ;({ mockAuth } = require('./test-utils'))
  rootReducer = require('./reducers').default
  theme = require('./theme').default
  App = require('./app').default
}

const renderReports = (options) => {
  install(options)
  loadApplication()
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
  setOidcTokenGetter(() => Promise.resolve('made-up-access-token'))
  window.history.pushState({}, 'Test page', '/m/convA/reports')
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={configureStore({ reducer: rootReducer })}>
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </Provider>
    </ThemeUIProvider>
  )
}

// A test whose budget runs out goes on running: its waits can still find the
// next test's screen, and its act() scopes can overlap the next test's, which
// React reports with console.error, to the next test's reporter. So each body is
// recorded, and the next test starts only once it has settled.
// And a rejection that its screen raises after it has ended is recorded by Jest
// against the next test: those are marked handled before the next test starts.
let previous = { settled: true, resolved: true, done: Promise.resolve() }
const isolated = (body) =>
  function (...args) {
    const run = Promise.resolve().then(() => body.apply(this, args))
    const state = { settled: false, resolved: false }
    state.done = run
      .then(
        () => {
          state.resolved = true
        },
        () => {}
      )
      .finally(() => {
        state.settled = true
      })
    previous = state
    return run
  }
// The tests below use this it(), which runs each body through isolated().
const jestIt = globalThis.it
const it = (name, body, budget) => jestIt(name, isolated(body), budget)
it.each = (table) => (name, body, budget) => jestIt.each(table)(name, isolated(body), budget)

const reset = () => {
  cleanup()
  if (setOidcTokenGetter) setOidcTokenGetter(null)
  uninstall()
  jest.restoreAllMocks()
  sent = []
  beacons = []
  held = []
  window.sessionStorage.clear()
}

beforeEach(async () => {
  const before = previous
  const ranOut = !before.settled
  await before.done
  if (ranOut || !before.resolved) {
    await settle()
    const recorded = recordedRejections()
    recorded.forEach((_, promise) => promise.catch(() => {}))
    recorded.clear()
  }
  reset()
}, RESET_BUDGET_MS)

afterEach(reset)

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))

const readBlob = (blob) =>
  new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result)
    reader.onerror = () => reject(reader.error)
    reader.readAsText(blob)
  })

const pagehide = async () => {
  await act(async () => {
    window.dispatchEvent(new Event('pagehide'))
  })
}

// The unhandled rejections Jest has recorded for the running test, by promise.
const recordedRejections = () => {
  const key = Object.getOwnPropertySymbols(globalThis).find(
    (s) => s.description === 'JEST_STATE_SYMBOL'
  )
  return globalThis[key].currentlyRunningTest.unhandledRejectionErrorByPromise
}

// jsdom fires no unhandledrejection event. Each rejection Jest has recorded for
// the running test is dispatched to the window with its reason, as a browser
// does, then handled so that the test can go on. Returns the messages.
const dispatchUnhandledRejections = async () => {
  await settle()
  await settle()
  const recorded = recordedRejections()
  const entries = Array.from(recorded.entries())
  await act(async () => {
    for (const [, reason] of entries) {
      const event = new Event('unhandledrejection')
      event.reason = reason
      window.dispatchEvent(event)
    }
  })
  entries.forEach(([promise]) => promise.catch(() => {}))
  recorded.clear()
  await settle()
  return entries.map(([, reason]) => reason.message)
}

// One report as the reporter serializes it, key order and types included.
const report = (fields) => {
  const data = {
    client: 'admin',
    build: BUILD,
    page: '/m/:id/reports',
    kind: fields.kind,
    message: fields.message,
    stack: '',
    resource: fields.resource || '',
    method: fields.method || '',
    status: fields.status || 0,
    duration_ms: 0,
    signature: '',
    count: fields.count || 1
  }
  data.signature = window.PolisClientErrors.signature(data)
  expect(data.signature).toMatch(/^[0-9a-f]{16}$/)
  return JSON.stringify(data)
}

// The reports' bodies, in the order sent, from each transport.
const beaconBodies = () => Promise.all(beacons.map((b) => readBlob(b.blob)))
const fallbacks = () => sent.filter((r) => r.path === '/api/v3/clientErrors')

// A delivered beacon: the endpoint, a text blob, accepted.
const expectBeacons = async (bodies, accepted) => {
  expect(beacons.map((b) => [b.url, b.type, b.accepted])).toEqual(
    bodies.map(() => [ENDPOINT, BLOB_TEXT, accepted])
  )
  expect(await beaconBodies()).toEqual(bodies)
}

// The fallback: a POST through the prelude's original fetch, with exactly these
// options, no sign-in, no query.
const expectFallbacks = (bodies) => {
  expect(fallbacks()).toEqual(
    bodies.map((body) => ({
      method: 'POST',
      path: '/api/v3/clientErrors',
      url: ENDPOINT,
      auth: null,
      rawBody: body,
      init: {
        method: 'POST',
        body,
        headers: { 'Content-Type': TEXT },
        credentials: 'omit',
        referrerPolicy: 'no-referrer',
        redirect: 'error',
        keepalive: true
      }
    }))
  )
}

const WHOAMI_404 = {
  kind: 'fetch',
  message: 'HTTP 404',
  resource: '/api/v3/ops/whoami',
  method: 'GET',
  status: 404
}

describe('POST /api/v3/clientErrors', () => {
  it('the document runs the prelude first: the admin reporter, before any stylesheet or bundle', () => {
    const html = fs.readFileSync(path.join(__dirname, '../public/index.html'), 'utf8')
    const prelude = html.indexOf(
      '<script><%= htmlWebpackPlugin.options.clientErrorPrelude %></script>'
    )
    expect(prelude).toBeGreaterThan(-1)
    expect(prelude).toBeLessThan(html.indexOf('<link'))
    expect(html.indexOf('<script')).toBe(prelude)
    const config = fs.readFileSync(path.join(__dirname, '../webpack.config.js'), 'utf8')
    expect(config).toContain(
      "clientErrorPrelude: clientErrorPrelude(path.join(__dirname, 'src/util/clientErrorReporter.js'), 'admin', buildInfo.commit)"
    )
  })

  // The first test that renders: one install records from the application's
  // import through the render to pagehide, so a report sent while the modules load
  // fails it as one sent later would.
  it(
    'a screen that loads with every read answered sends no report, also at pagehide',
    async () => {
      expect(App).toBeUndefined()
      renderReports({ respond: answers() })
      await screen.findByText(CREATE)
      await settle()
      await pagehide()
      // The bodies first, so that a failure shows what was reported.
      expect(await beaconBodies()).toEqual([])
      expect(beacons).toEqual([])
      expect(fallbacks()).toEqual([])
      expect(sent.map((r) => `${r.method} ${r.path}`).sort()).toEqual(
        [
          'GET /api/v3/conversations',
          'GET /api/v3/delphi/me',
          'GET /api/v3/ops/whoami',
          'GET /api/v3/reports',
          'GET /api/v3/users'
        ].sort()
      )
    },
    LOAD_BUDGET_MS
  )

  it("the shell's refused Operations read (404) is reported once, by an accepted beacon", async () => {
    renderReports({ respond: answers({ whoami: refused(404) }) })
    await screen.findByText(CREATE)
    await settle()
    await expectBeacons([report(WHOAMI_404)], true)
    expect(fallbacks()).toEqual([])
    await pagehide()
    await expectBeacons([report(WHOAMI_404)], true)
    expect(fallbacks()).toEqual([])
  })

  it.each([
    ['is refused', () => false],
    [
      'throws',
      () => {
        throw new TypeError('made-up beacon failure')
      }
    ]
  ])('when the beacon %s, the same report is sent once by the fallback POST', async (_, beacon) => {
    renderReports({ respond: answers({ whoami: refused(404) }), beacon })
    await screen.findByText(CREATE)
    await settle()
    expect(beacons.map((b) => [b.url, b.type, b.accepted])).toEqual([[ENDPOINT, BLOB_TEXT, false]])
    expect(await beaconBodies()).toEqual([report(WHOAMI_404)])
    expectFallbacks([report(WHOAMI_404)])
    await pagehide()
    expect(beacons).toHaveLength(1)
    expectFallbacks([report(WHOAMI_404)])
  })

  it("Reports' refused list read: the read, the first console error and the rejection at once, the repeat console error at pagehide", async () => {
    renderReports({ respond: answers({ list: refused(500) }) })
    await waitFor(() => expect(sent.filter((r) => r.path === '/api/v3/reports')).toHaveLength(1))
    await settle()
    const fetchReport = report({
      kind: 'fetch',
      message: 'HTTP 500',
      resource: '/api/v3/reports',
      method: 'GET',
      status: 500
    })
    const consoleReport = report({ kind: 'console_error', message: 'Error' })
    await expectBeacons([fetchReport, consoleReport], true)
    expect(await dispatchUnhandledRejections()).toEqual([
      expect.stringContaining(
        'GET http://localhost/api/v3/reports?conversation_id=convA failed with status 500'
      )
    ])
    const rejectionReport = report({ kind: 'unhandledrejection', message: 'Error' })
    await expectBeacons([fetchReport, consoleReport, rejectionReport], true)
    await pagehide()
    await expectBeacons(
      [
        fetchReport,
        consoleReport,
        rejectionReport,
        report({ kind: 'console_error', message: 'Error', count: 1 })
      ],
      true
    )
    expect(fallbacks()).toEqual([])
    // The repeat armed the reporter's delayed flush once; pagehide sent it instead.
    expect(held).toEqual([1000])
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
  })

  it("Reports' refused creation, twice, with the beacon refused: each first report by the fallback at once, the repeats' counts at pagehide", async () => {
    renderReports({ respond: answers({ create: refused(500) }), beacon: () => false })
    await screen.findByText(CREATE)
    await settle()
    expect(beacons).toEqual([])
    const fetchReport = report({
      kind: 'fetch',
      message: 'HTTP 500',
      resource: '/api/v3/reports',
      method: 'POST',
      status: 500
    })
    const consoleReport = report({ kind: 'console_error', message: 'Error' })
    const rejectionReport = report({ kind: 'unhandledrejection', message: 'Error' })

    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() =>
      expect(sent.filter((r) => r.method === 'POST' && r.path === '/api/v3/reports')).toHaveLength(
        1
      )
    )
    await settle()
    expect(await dispatchUnhandledRejections()).toEqual([
      expect.stringContaining('POST http://localhost/api/v3/reports failed with status 500')
    ])
    expectFallbacks([fetchReport, consoleReport, rejectionReport])

    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() =>
      expect(sent.filter((r) => r.method === 'POST' && r.path === '/api/v3/reports')).toHaveLength(
        2
      )
    )
    await settle()
    expect(await dispatchUnhandledRejections()).toHaveLength(1)
    // Repeats of a signature wait; nothing more is sent before pagehide.
    expectFallbacks([fetchReport, consoleReport, rejectionReport])
    expect(held).toEqual([1000])

    await pagehide()
    const repeats = [
      report({ ...JSON.parse(fetchReport), count: 1 }),
      report({ kind: 'console_error', message: 'Error', count: 1 }),
      report({ kind: 'unhandledrejection', message: 'Error', count: 1 })
    ]
    expectFallbacks([fetchReport, consoleReport, rejectionReport, ...repeats])
    expect(
      beacons.every((b) => b.url === ENDPOINT && b.type === BLOB_TEXT && b.accepted === false)
    ).toBe(true)
    expect(await beaconBodies()).toEqual([fetchReport, consoleReport, rejectionReport, ...repeats])
  })
})
