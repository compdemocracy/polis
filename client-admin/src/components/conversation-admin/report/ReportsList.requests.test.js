// The Reports screen's requests, read at the transport: a page load, each
// creation gesture and each role change send exactly what this screen's code
// sends. The expected values are the code's own: POST /api/v3/reports with
// { conversation_id, mod_level }, mod_level the number -2 until the select is
// changed and then the select's string value; one list read per page load and
// one per resolved creation; nothing on a failed creation or a failed read.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter, MemoryRouter, Route, Routes } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../../../test-utils'
import { recordRequests, reply, deferred } from '../../../test-request-recorder'
import { resetOpsAccessForTests } from '../../ops/useOpsAccess'
import rootReducer from '../../../reducers'
import { RECEIVE_CONVERSATION_DATA, RECEIVE_USER } from '../../../actions'
import { UserProvider } from '../../../util/auth'
import { ConversationDataProvider } from '../../../util/conversation_data'
import { Polis2AccessProvider } from '../../../util/polis2Access'
import ReportsList from './ReportsList'
import theme from '../../../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const USER = { uid: 4242, email: 'owner@example.invalid' }
const CREATE = 'Create report link'
const LIST = 'GET /api/v3/reports?conversation_id=convA'
const SHELL = [
  'GET /api/v3/delphi/me',
  'GET /api/v3/ops/whoami',
  'GET /api/v3/users',
  'GET /api/v3/conversations?conversation_id=convA'
]

const ROWS = [
  { report_id: 'r-made-up-1', modified: String(Date.now() - 3600000), mod_level: -2 },
  { report_id: 'r-made-up-2', modified: String(Date.now() - 7200000), mod_level: 0 }
]

// The server, as far as this screen needs one. list and create may be a value,
// reply(status), a function of the request (for a held or changing answer).
const answers =
  ({
    entitled = false,
    list = ROWS,
    create = { report_id: 'r-made-up-new' },
    conversation = {}
  } = {}) =>
  (request) => {
    const pick = (answer) => (typeof answer === 'function' ? answer(request) : answer)
    switch (`${request.method} ${request.path}`) {
      case 'GET /api/v3/users':
        return USER
      case 'GET /api/v3/delphi/me':
        return { delphi_entitled: entitled }
      case 'GET /api/v3/ops/whoami':
        return reply(404)
      case 'GET /api/v3/conversations':
        return {
          conversation_id: 'convA',
          topic: 'A made-up topic',
          is_active: true,
          is_mod: true,
          is_owner: true,
          treevite_enabled: false,
          ...conversation
        }
      case 'GET /api/v3/reports':
        return pick(list)
      case 'POST /api/v3/reports':
        return pick(create)
      default:
        return reply(404)
    }
  }

let net
let store
let App
const originalEnv = process.env

beforeAll(() => {
  process.env = {
    ...originalEnv,
    POLIS_BUILD_INFO: { version_display: '0.0.0+test', commit: 'abc1234', distance: 0 }
  }
  App = require('../../../app').default
})

afterAll(() => {
  process.env = originalEnv
})

// The real application at the Reports address: store, router, network helper,
// conversation frame and permission check, nothing stood in.
const renderAt = (route, options) => {
  net = recordRequests({ respond: answers(options) })
  window.history.pushState({}, 'Test page', route)
  store = configureStore({ reducer: rootReducer })
  return render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </Provider>
    </ThemeUIProvider>
  )
}

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
const sent = () => [...net.lines()].sort()
const count = (line) => net.lines().filter((l) => l === line).length
const posts = () => net.requests.filter((r) => r.method === 'POST')
const TOKEN = 'Bearer made-up-access-token'

// Everything sent since the last clear is one creation: exactly one POST
// /api/v3/reports with no query, the sign-in token and exactly
// { conversation_id, mod_level } (mod_level of the type given), then exactly
// one list read, signed in and without a body.
const expectOneCreation = (mod_level) => {
  const sentBody = { conversation_id: 'convA', mod_level }
  expect(net.lines()).toEqual(['POST /api/v3/reports', LIST])
  const [post, list] = net.requests
  expect(post).toEqual({
    method: 'POST',
    path: '/api/v3/reports',
    query: '',
    url: '/api/v3/reports',
    body: sentBody,
    rawBody: JSON.stringify(sentBody),
    auth: TOKEN
  })
  expect(Object.keys(post.body)).toEqual(['conversation_id', 'mod_level'])
  expect(typeof post.body.mod_level).toBe(typeof mod_level)
  expect(list.auth).toBe(TOKEN)
  expect(list.rawBody).toBeNull()
}

const loaded = async (options) => {
  renderAt('/m/convA/reports', options)
  await screen.findByText(CREATE)
  await settle()
}

// Jest fails a test on an unhandled rejection, and this screen's code leaves
// one for each failed request (its promises have no rejection handler). This
// reads the rejections Jest has recorded for the running test, returns their
// messages, and then handles them, so that a test asserts them instead of
// failing on them.
const takeUnhandledRejections = async () => {
  await settle()
  await settle()
  const key = Object.getOwnPropertySymbols(globalThis).find(
    (s) => s.description === 'JEST_STATE_SYMBOL'
  )
  const recorded = globalThis[key].currentlyRunningTest.unhandledRejectionErrorByPromise
  const messages = Array.from(recorded.values(), (error) => error.message)
  Array.from(recorded.keys()).forEach((promise) => promise.catch(() => {}))
  await settle()
  return messages
}

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
  jest.spyOn(console, 'error').mockImplementation(() => {})
  jest.spyOn(console, 'warn').mockImplementation(() => {})
})

afterEach(() => {
  net.restore()
  jest.restoreAllMocks()
})

describe('a page load', () => {
  it('reads the list once, with the sign-in token, and writes nothing', async () => {
    await loaded()
    expect(sent()).toEqual([...SHELL, LIST].sort())
    const list = net.requests.find((r) => r.path === '/api/v3/reports')
    expect(list.auth).toBe(TOKEN)
    expect(list.body).toBeNull()
    expect(net.writes()).toEqual([])
  })

  it('shows the create control before the rows, both at once', async () => {
    await loaded()
    const create = screen.getByText(CREATE)
    const rows = screen.getAllByTestId('report-list-item')
    expect(rows).toHaveLength(2)
    expect(create.compareDocumentPosition(rows[0]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(create).toBeEnabled()
  })

  it('opening and closing a row sends nothing', async () => {
    await loaded()
    net.clear()
    const row = screen.getAllByTestId('report-list-item')[0]
    fireEvent.click(row)
    expect(screen.getByText('Report URLs')).toBeInTheDocument()
    fireEvent.click(row)
    expect(screen.queryByText('Report URLs')).not.toBeInTheDocument()
    await settle()
    expect(net.requests).toEqual([])
  })
})

describe('creating a report', () => {
  it('without Polis 2 sends the number -2 once, then reads the list once', async () => {
    await loaded({ entitled: false })
    expect(screen.queryByRole('combobox')).not.toBeInTheDocument()
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    expectOneCreation(-2)
  })

  it('with Polis 2 and the select untouched sends the number -2', async () => {
    await loaded({ entitled: true })
    expect(screen.getByRole('combobox')).toHaveValue('-2')
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    expectOneCreation(-2)
  })

  it.each([
    [['-1'], '-1'],
    [['0'], '0'],
    [['-2'], '-2'],
    [['-1', '-2'], '-2'],
    [['0', '-1'], '-1']
  ])('with Polis 2, after choosing %j, sends the string %s', async (choices, expected) => {
    await loaded({ entitled: true })
    const select = screen.getByRole('combobox')
    for (const value of choices) fireEvent.change(select, { target: { value } })
    expect(net.writes()).toEqual([])
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    expectOneCreation(expected)
    expect(typeof posts()[0].body.mod_level).toBe('string')
  })

  it('each choice is read at the click: two creations send the two values in order', async () => {
    await loaded({ entitled: true })
    const select = screen.getByRole('combobox')
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    fireEvent.change(select, { target: { value: '0' } })
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(2))
    expect(posts().map((p) => p.body.mod_level)).toEqual([-2, '0'])
  })

  it('a second click while the first is outstanding sends a second POST; each resolved one reads the list', async () => {
    const held = []
    await loaded({
      create: () => {
        const d = deferred()
        held.push(d)
        return d.promise
      }
    })
    net.clear()
    const button = screen.getByText(CREATE)
    fireEvent.click(button)
    fireEvent.click(button)
    await waitFor(() => expect(posts()).toHaveLength(2))
    expect(button).toBeEnabled()
    expect(count(LIST)).toBe(0)
    await act(async () => held[0].resolve({ report_id: 'r-made-up-a' }))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await act(async () => held[1].resolve({ report_id: 'r-made-up-b' }))
    await waitFor(() => expect(count(LIST)).toBe(2))
    await settle()
    expect(posts().map((p) => p.rawBody)).toEqual([
      JSON.stringify({ conversation_id: 'convA', mod_level: -2 }),
      JSON.stringify({ conversation_id: 'convA', mod_level: -2 })
    ])
  })

  it('a refused POST reads nothing more, shows nothing new and leaves the control enabled', async () => {
    await loaded({ create: reply(500, { error: 'made-up' }) })
    const before = document.body.textContent
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(posts()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/reports'])
    expect(document.body.textContent).toBe(before)
    expect(screen.getByText(CREATE)).toBeEnabled()
    expect(await takeUnhandledRejections()).toEqual([
      expect.stringContaining('POST http://localhost/api/v3/reports failed with status 500')
    ])
  })

  it('a failed network for the POST reads nothing more', async () => {
    await loaded({
      create: () => {
        throw new TypeError('Failed to fetch')
      }
    })
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(posts()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/reports'])
    expect(await takeUnhandledRejections()).toEqual(['Failed to fetch'])
  })

  it('a failed refresh after a creation keeps the rows already shown, with no message', async () => {
    let reads = 0
    await loaded({
      list: () => {
        reads += 1
        return reads === 1 ? ROWS : reply(500, { error: 'made-up' })
      }
    })
    const before = document.body.textContent
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/reports', LIST])
    expect(screen.getAllByTestId('report-list-item')).toHaveLength(2)
    expect(document.body.textContent).toBe(before)
    expect(await takeUnhandledRejections()).toEqual([
      expect.stringContaining(
        'GET http://localhost/api/v3/reports?conversation_id=convA failed with status 500'
      )
    ])
  })

  it('a resolved refresh replaces the rows with the new list', async () => {
    let reads = 0
    await loaded({
      list: () => {
        reads += 1
        return reads === 1
          ? ROWS
          : [...ROWS, { report_id: 'r-made-up-3', modified: String(Date.now()), mod_level: -1 }]
      }
    })
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(screen.getAllByTestId('report-list-item')).toHaveLength(3))
    expect(screen.getAllByTestId('report-list-item')[0]).toHaveTextContent('Report ID: r-made-up-3')
  })
})

describe('a failed list read', () => {
  it('on 500 leaves the loading line, with no create control and no write', async () => {
    renderAt('/m/convA/reports', { list: reply(500, { error: 'made-up' }) })
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    await settle()
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
    expect(screen.queryByText(CREATE)).not.toBeInTheDocument()
    expect(count(LIST)).toBe(1)
    expect(net.writes()).toEqual([])
    expect(await takeUnhandledRejections()).toEqual([
      expect.stringContaining('failed with status 500')
    ])
  })

  it('on 403 is read once more by the network helper, then leaves the loading line', async () => {
    renderAt('/m/convA/reports', { list: reply(403, { error: 'made-up' }) })
    await waitFor(() => expect(count(LIST)).toBe(2), { timeout: 3000 })
    await settle()
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
    expect(screen.queryByText(CREATE)).not.toBeInTheDocument()
    expect(net.writes()).toEqual([])
    expect(await takeUnhandledRejections()).toEqual([
      expect.stringContaining('failed with status 403')
    ])
  })

  it('an empty list shows the create control and no rows', async () => {
    await loaded({ list: [] })
    expect(screen.queryAllByTestId('report-list-item')).toHaveLength(0)
    expect(screen.getByText(CREATE)).toBeEnabled()
  })
})

describe('Polis 2 access in an open row', () => {
  it('without Polis 2 shows the external link, unchanged, and sends nothing', async () => {
    await loaded({ entitled: false })
    net.clear()
    fireEvent.click(screen.getAllByTestId('report-list-item')[0])
    const link = screen.getByText('Discover more with Delphi - advanced data analysis and AI')
    expect(link).toHaveAttribute('href', 'https://pro.pol.is/')
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).toHaveAttribute('rel', 'noreferrer')
    expect(screen.getByText('Analysis & Insights:')).toBeInTheDocument()
    await settle()
    expect(net.requests).toEqual([])
  })

  it('with Polis 2 shows the six report links, each opening a new tab', async () => {
    await loaded({ entitled: true })
    fireEvent.click(screen.getAllByTestId('report-list-item')[0])
    const panel = screen.getByText('Report URLs').parentElement
    const links = within(panel).getAllByRole('link')
    expect(links.map((a) => a.getAttribute('href'))).toEqual(
      [
        'report',
        'exportReport',
        'topicReport',
        'topicsVizReport',
        'topicStats',
        'topicMapNarrativeReport'
      ].map((kind) => expect.stringMatching(new RegExp(`${kind}/r-made-up-1$`)))
    )
    for (const a of links) {
      expect(a).toHaveAttribute('target', '_blank')
      expect(a).toHaveAttribute('rel', 'noreferrer')
    }
  })
})

describe('role changes while the screen is open', () => {
  it('losing and regaining the role sends no request and keeps the rows', async () => {
    await loaded()
    net.clear()
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_mod: false, is_owner: false } })
    })
    await settle()
    expect(screen.getAllByTestId('report-list-item')).toHaveLength(2)
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_mod: true } })
    })
    await settle()
    expect(net.requests).toEqual([])
  })
})

// The screen alone, with the real store, providers and network helper, so that
// the role can arrive after it is mounted.
describe('the role arriving after the screen is mounted', () => {
  const mount = ({ stored = 'convA' } = {}) => {
    net = recordRequests({ respond: answers() })
    store = configureStore({ reducer: rootReducer })
    store.dispatch({ type: RECEIVE_USER, data: USER })
    store.dispatch({
      type: RECEIVE_CONVERSATION_DATA,
      data: { conversation_id: stored, is_mod: false, is_owner: false }
    })
    render(
      <ThemeUIProvider theme={theme}>
        <Provider store={store}>
          <UserProvider>
            <ConversationDataProvider>
              <Polis2AccessProvider>
                <MemoryRouter initialEntries={['/m/convA/reports']}>
                  <Routes>
                    <Route path="/m/:conversation_id/reports" element={<ReportsList />} />
                  </Routes>
                </MemoryRouter>
              </Polis2AccessProvider>
            </ConversationDataProvider>
          </UserProvider>
        </Provider>
      </ThemeUIProvider>
    )
  }

  it('reads nothing without the role, once when it arrives, and not again when it changes', async () => {
    mount()
    await settle()
    expect(count(LIST)).toBe(0)
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_mod: true } })
    })
    await screen.findByText(CREATE)
    await settle()
    expect(count(LIST)).toBe(1)
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_mod: false, is_owner: true } })
    })
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_owner: false } })
    })
    await settle()
    expect(count(LIST)).toBe(1)
    expect(net.writes()).toEqual([])
  })

  it('reads and creates with the conversation in the address, not the one in the store', async () => {
    mount({ stored: 'convStale' })
    await settle()
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_mod: true } })
    })
    await screen.findByText(CREATE)
    await settle()
    expect(net.lines().filter((l) => l.includes('/api/v3/reports'))).toEqual([LIST])
    net.clear()
    fireEvent.click(screen.getByText(CREATE))
    await waitFor(() => expect(count(LIST)).toBe(1))
    await settle()
    expectOneCreation(-2)
  })

  it('an owner without the moderator flag reads once', async () => {
    mount()
    await settle()
    act(() => {
      store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { is_owner: true } })
    })
    await screen.findByText(CREATE)
    await settle()
    expect(count(LIST)).toBe(1)
  })
})
