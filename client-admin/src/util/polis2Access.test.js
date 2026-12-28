import fs from 'fs'
import path from 'path'
import PropTypes from 'prop-types'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { MemoryRouter } from 'react-router-dom'
import { act, render, screen, waitFor } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import PolisNet from './net'
import { reportClientFetch } from './clientErrors'
import { UserProvider } from './auth'
import * as conversationDataUtils from './conversation_data'
import {
  POLIS2_LOADING,
  POLIS2_NO,
  POLIS2_UNKNOWN,
  POLIS2_UNKNOWN_TEXT,
  POLIS2_YES,
  Polis2AccessProvider,
  fetchPolis2Access,
  usePolis2Access
} from './polis2Access'
import TopicModeration from '../components/conversation-admin/topic-moderation'
import polis2SignupStrings from '../strings/polis2Signup'
import theme from '../theme'

jest.mock('./net', () => ({
  __esModule: true,
  default: { getAccessTokenSilentlySPA: jest.fn() }
}))

jest.mock('./clientErrors', () => ({
  reportClientFetch: jest.fn()
}))

jest.mock('../components/conversation-admin/topic-moderation/TopicTree', () => {
  return function TopicTree() {
    return <div data-testid="topic-tree">TopicTree</div>
  }
})
jest.mock('../components/conversation-admin/topic-moderation/ProximityVisualization', () => {
  return function ProximityVisualization() {
    return <div>ProximityVisualization</div>
  }
})
jest.mock('../components/conversation-admin/topic-moderation/TopicStats', () => {
  return function TopicStats() {
    return <div>TopicStats</div>
  }
})
jest.mock('../components/conversation-admin/topic-moderation/TopicDetail', () => {
  return function TopicDetail() {
    return <div>TopicDetail</div>
  }
})

const MADE_UP_TOKEN = 'made-up-access-token'
const MADE_UP_UID = 4242
const OTHER_MADE_UP_UID = 4343

const token = () => Promise.resolve(MADE_UP_TOKEN)
const jsonResponse = (status, body) => ({
  status,
  json: () => Promise.resolve(body)
})

// A fetch whose one answer the test gives later.
const deferredFetch = () => {
  const calls = []
  const fetchMock = jest.fn(
    (url, init) =>
      new Promise((resolve, reject) => {
        calls.push({ url, init, resolve, reject })
      })
  )
  return { fetchMock, calls }
}

describe('fetchPolis2Access', () => {
  it('asks GET /api/v3/delphi/me with the bearer token', async () => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(200, { delphi_entitled: true })))
    await fetchPolis2Access(token, fetchMock)
    expect(fetchMock).toHaveBeenCalledTimes(1)
    const [url, init] = fetchMock.mock.calls[0]
    expect(url).toMatch(/\/api\/v3\/delphi\/me$/)
    expect(url.startsWith(`${document.location.protocol}//${document.location.host}/`)).toBe(true)
    expect(init.method).toBe('GET')
    expect(init.headers.Authorization).toBe(`Bearer ${MADE_UP_TOKEN}`)
  })

  it("is 'yes' on 200 with delphi_entitled true", async () => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(200, { delphi_entitled: true })))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_YES)
  })

  it("is 'no' on 200 with delphi_entitled false", async () => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(200, { delphi_entitled: false })))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_NO)
  })

  it("is 'no' with no access token, and sends no request", async () => {
    const fetchMock = jest.fn()
    await expect(fetchPolis2Access(() => Promise.resolve(null), fetchMock)).resolves.toBe(
      POLIS2_NO
    )
    await expect(fetchPolis2Access(() => Promise.resolve(undefined), fetchMock)).resolves.toBe(
      POLIS2_NO
    )
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("is 'no' on 401", async () => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(401, {})))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_NO)
  })

  it("is 'unknown' on a network error", async () => {
    const fetchMock = jest.fn(() => Promise.reject(new TypeError('Failed to fetch')))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_UNKNOWN)
  })

  it.each([403, 404, 500, 502, 503, 304])("is 'unknown' on status %i", async (status) => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(status, { delphi_entitled: true })))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_UNKNOWN)
  })

  it("is 'unknown' on a body that is not JSON, and reports it", async () => {
    const fetchMock = jest.fn(() =>
      Promise.resolve({
        status: 200,
        json: () => Promise.reject(new SyntaxError('Unexpected token <'))
      })
    )
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_UNKNOWN)
    expect(reportClientFetch).toHaveBeenCalledWith(expect.any(SyntaxError), '/api/v3/delphi/me')
  })

  it.each([
    ['missing', {}],
    ['a string', { delphi_entitled: 'true' }],
    ['null', { delphi_entitled: null }],
    ['a number', { delphi_entitled: 0 }]
  ])("is 'unknown' when the field is %s", async (_label, body) => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(200, body)))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_UNKNOWN)
  })

  it("is 'unknown' when the body is null", async () => {
    const fetchMock = jest.fn(() => Promise.resolve(jsonResponse(200, null)))
    await expect(fetchPolis2Access(token, fetchMock)).resolves.toBe(POLIS2_UNKNOWN)
  })

  it("is 'unknown' when the token getter throws", async () => {
    const fetchMock = jest.fn()
    await expect(
      fetchPolis2Access(() => Promise.reject(new Error('made-up token failure')), fetchMock)
    ).resolves.toBe(POLIS2_UNKNOWN)
    expect(fetchMock).not.toHaveBeenCalled()
  })

  it("aborts after 10 s and is 'unknown'", async () => {
    jest.useFakeTimers()
    try {
      const { fetchMock, calls } = deferredFetch()
      const answer = fetchPolis2Access(token, fetchMock)
      for (let tick = 0; tick < 10 && calls.length === 0; tick++) {
        await Promise.resolve()
      }
      expect(calls).toHaveLength(1)
      expect(calls[0].init.signal.aborted).toBe(false)
      jest.advanceTimersByTime(9999)
      expect(calls[0].init.signal.aborted).toBe(false)
      jest.advanceTimersByTime(1)
      await expect(answer).resolves.toBe(POLIS2_UNKNOWN)
      expect(calls[0].init.signal.aborted).toBe(true)
    } finally {
      jest.useRealTimers()
    }
  })
})

const userStore = (uid) =>
  configureStore({
    reducer: (state = { user: { user: uid === null ? null : { uid }, loading: false } }, action) =>
      action.type === 'made-up/setUid'
        ? { user: { user: action.uid === null ? null : { uid: action.uid }, loading: false } }
        : state
  })

const ShowAccess = ({ name }) => {
  const access = usePolis2Access()
  return <div data-testid={`access-${name}`}>{access}</div>
}

ShowAccess.propTypes = {
  name: PropTypes.string.isRequired
}

const renderWithProvider = (store, children) =>
  render(
    <Provider store={store}>
      <UserProvider>
        <Polis2AccessProvider>{children}</Polis2AccessProvider>
      </UserProvider>
    </Provider>
  )

describe('Polis2AccessProvider', () => {
  let originalFetch

  beforeEach(() => {
    jest.clearAllMocks()
    originalFetch = global.fetch
    PolisNet.getAccessTokenSilentlySPA.mockResolvedValue(MADE_UP_TOKEN)
  })

  afterEach(() => {
    global.fetch = originalFetch
  })

  it("is 'loading' outside a provider", () => {
    render(<ShowAccess name="alone" />)
    expect(screen.getByTestId('access-alone')).toHaveTextContent(POLIS2_LOADING)
  })

  it('sends no request when there is no uid', async () => {
    const { fetchMock } = deferredFetch()
    global.fetch = fetchMock
    renderWithProvider(userStore(null), <ShowAccess name="a" />)
    await act(async () => {})
    expect(fetchMock).not.toHaveBeenCalled()
    expect(PolisNet.getAccessTokenSilentlySPA).not.toHaveBeenCalled()
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_LOADING)
  })

  it('sends one request for several components, and they all get the answer', async () => {
    const { fetchMock, calls } = deferredFetch()
    global.fetch = fetchMock
    renderWithProvider(
      userStore(MADE_UP_UID),
      <>
        <ShowAccess name="a" />
        <ShowAccess name="b" />
        <ShowAccess name="c" />
      </>
    )
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_LOADING)
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: true })))
    for (const name of ['a', 'b', 'c']) {
      expect(screen.getByTestId(`access-${name}`)).toHaveTextContent(POLIS2_YES)
    }
    expect(fetchMock).toHaveBeenCalledTimes(1)
  })

  it('asks again when the uid changes, and never shows the old answer for the new account', async () => {
    const { fetchMock, calls } = deferredFetch()
    global.fetch = fetchMock
    const store = userStore(MADE_UP_UID)
    renderWithProvider(store, <ShowAccess name="a" />)
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: true })))
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_YES)

    act(() => {
      store.dispatch({ type: 'made-up/setUid', uid: OTHER_MADE_UP_UID })
    })
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_LOADING)
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2))
    await act(async () => calls[1].resolve(jsonResponse(200, { delphi_entitled: false })))
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_NO)
  })

  it('asks again after sign-out and sign-in', async () => {
    const { fetchMock, calls } = deferredFetch()
    global.fetch = fetchMock
    const store = userStore(MADE_UP_UID)
    renderWithProvider(store, <ShowAccess name="a" />)
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: true })))

    act(() => {
      store.dispatch({ type: 'made-up/setUid', uid: null })
    })
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_LOADING)
    act(() => {
      store.dispatch({ type: 'made-up/setUid', uid: MADE_UP_UID })
    })
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(2))
  })

  it("is 'unknown' when the request fails", async () => {
    const { fetchMock, calls } = deferredFetch()
    global.fetch = fetchMock
    renderWithProvider(userStore(MADE_UP_UID), <ShowAccess name="a" />)
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].reject(new TypeError('Failed to fetch')))
    expect(screen.getByTestId('access-a')).toHaveTextContent(POLIS2_UNKNOWN)
  })
})

describe('topic moderation follows the server answer', () => {
  let originalFetch
  // The sign-up screen is on in these tests unless one turns it off, so the
  // link's absence below is not merely the screen being off.
  const signupLink = () => screen.queryByRole('link', { name: 'Polis 2' })
  const savedAddress = process.env.POLIS2_SIGNUP_URL
  const setSignup = (address, body, link) => {
    if (address === undefined) delete process.env.POLIS2_SIGNUP_URL
    else process.env.POLIS2_SIGNUP_URL = address
    Object.assign(polis2SignupStrings, { body, link })
  }

  beforeEach(() => {
    jest.clearAllMocks()
    setSignup('https://example.invalid/made-up-form', 'Made-up body', 'Made-up link words')
    originalFetch = global.fetch
    PolisNet.getAccessTokenSilentlySPA.mockResolvedValue(MADE_UP_TOKEN)
    jest.spyOn(conversationDataUtils, 'useConversationData').mockReturnValue({
      conversation_id: 'made-up-conv',
      loading: false
    })
  })

  afterEach(() => {
    global.fetch = originalFetch
    jest.restoreAllMocks()
    setSignup(savedAddress, '', '')
  })

  const renderTopics = () => {
    const { fetchMock, calls } = deferredFetch()
    global.fetch = fetchMock
    renderWithProvider(
      userStore(MADE_UP_UID),
      <ThemeUIProvider theme={theme}>
        <MemoryRouter initialEntries={['/']}>
          <TopicModeration />
        </MemoryRouter>
      </ThemeUIProvider>
    )
    return { fetchMock, calls }
  }

  const expectNothingOfPolis2 = () => {
    expect(screen.queryByText('Topics Tree')).not.toBeInTheDocument()
    expect(screen.queryByText('Proximity Map')).not.toBeInTheDocument()
    expect(screen.queryByText('Statistics')).not.toBeInTheDocument()
    expect(screen.queryByTestId('topic-tree')).not.toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(
      screen.queryByText('Topic moderation is not enabled for this conversation.')
    ).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  }

  it('shows neither the nav, the routes nor the Pro notice while loading', async () => {
    const { fetchMock } = renderTopics()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    expect(screen.getByText('Topic Moderation')).toBeInTheDocument()
    expectNothingOfPolis2()
  })

  it("shows the nav and the routes on 'yes'", async () => {
    const { fetchMock, calls } = renderTopics()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: true })))
    expect(screen.getByText('Topics Tree')).toBeInTheDocument()
    expect(screen.getByText('Proximity Map')).toBeInTheDocument()
    expect(screen.getByText('Statistics')).toBeInTheDocument()
    expect(screen.getByTestId('topic-tree')).toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it("shows the heading and the link to the Polis 2 sign-up screen on 'no'", async () => {
    const { fetchMock, calls } = renderTopics()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: false })))
    expect(
      screen.getByText('Topic moderation is not enabled for this conversation.')
    ).toBeInTheDocument()
    expect(signupLink()).toHaveAttribute('href', '/account/polis2')
    expect(screen.queryByText(/This is a Pro feature/)).not.toBeInTheDocument()
    expect(screen.queryByText('Topics Tree')).not.toBeInTheDocument()
    expect(screen.queryByTestId('topic-tree')).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it.each([
    ['no address', [undefined, 'Made-up body', 'Made-up link words']],
    ['empty strings', ['https://example.invalid/made-up-form', '', '']]
  ])("shows the heading and no link on 'no' when the sign-up screen is off (%s)", async (_, signup) => {
    setSignup(...signup)
    const { fetchMock, calls } = renderTopics()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].resolve(jsonResponse(200, { delphi_entitled: false })))
    expect(
      screen.getByText('Topic moderation is not enabled for this conversation.')
    ).toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByRole('link')).not.toBeInTheDocument()
    expect(screen.queryByText('Topics Tree')).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it("shows the one line in place of the sign-up link on 'unknown'", async () => {
    const { fetchMock, calls } = renderTopics()
    await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1))
    await act(async () => calls[0].reject(new TypeError('Failed to fetch')))
    expect(screen.getByText(POLIS2_UNKNOWN_TEXT)).toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText('Topics Tree')).not.toBeInTheDocument()
    expect(screen.queryByTestId('topic-tree')).not.toBeInTheDocument()
  })
})

describe('polis2Access.js source', () => {
  it('never imports jwt-decode and never names the claim', () => {
    const source = fs.readFileSync(path.join(__dirname, 'polis2Access.js'), 'utf8')
    expect(source).not.toMatch(/jwt-decode|jwtDecode/)
    expect(source).not.toMatch(/delphi_enabled/)
    expect(source).not.toMatch(/localStorage|sessionStorage/)
  })
})
