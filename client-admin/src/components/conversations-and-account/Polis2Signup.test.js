import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { BrowserRouter, MemoryRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../../test-utils'
import App from '../../app'
import rootReducer from '../../reducers'
import theme from '../../theme'
import polis2SignupStrings from '../../strings/polis2Signup'
import { resetOpsAccessForTests } from '../ops/useOpsAccess'
import { opsGet } from '../ops/opsApi'
import { recordRequests } from '../../test-request-recorder'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))
jest.mock('../ops/opsApi', () => ({
  opsGet: jest.fn(() => Promise.resolve({ status: 404, body: {} }))
}))
jest.mock('./Conversations', () => {
  return function MockConversations() {
    return <div>Conversations content</div>
  }
})

const ADDRESS = 'https://example.invalid/made-up-form'
const BODY = 'Made-up body text for this test.'
const LINK = 'Made-up link words'

const renderAt = async (path) => {
  const store = configureStore({ reducer: rootReducer })
  let result
  await act(async () => {
    result = render(
      <ThemeUIProvider theme={theme}>
        <Provider store={store}>
          <MemoryRouter initialEntries={[path]}>
            <App />
          </MemoryRouter>
        </Provider>
      </ThemeUIProvider>
    )
  })
  return result
}

const setStrings = (body, link) => Object.assign(polis2SignupStrings, { body, link })

const expectNoItem = () =>
  expect(screen.queryByRole('link', { name: 'Polis 2' })).not.toBeInTheDocument()

const expectNoScreen = () => {
  expect(screen.queryByRole('heading', { name: 'Polis 2' })).not.toBeInTheDocument()
  expect(screen.queryByText(BODY)).not.toBeInTheDocument()
  expect(screen.queryByRole('link', { name: LINK })).not.toBeInTheDocument()
}

const expectAsUnknownRoute = async () => {
  const unknown = (await renderAt('/no-such-admin-page')).container.innerHTML
  cleanup()
  const signup = (await renderAt('/account/polis2')).container.innerHTML
  expect(signup).toBe(unknown)
  expectNoScreen()
}

const savedAddress = process.env.POLIS2_SIGNUP_URL

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isAuthenticated = true
  mockAuth.isLoading = false
  mockAuth.error = null
  delete process.env.POLIS2_SIGNUP_URL
  setStrings('', '')
})

afterEach(() => {
  setStrings('', '')
  if (savedAddress === undefined) delete process.env.POLIS2_SIGNUP_URL
  else process.env.POLIS2_SIGNUP_URL = savedAddress
})

describe('the Polis 2 sign-up screen', () => {
  it('with no address: no navigation item, and its path is an unknown route', async () => {
    setStrings(BODY, LINK)
    await renderAt('/')
    expect(screen.getByText('Conversations content')).toBeInTheDocument()
    expectNoItem()
    cleanup()
    await expectAsUnknownRoute()
  })

  it('with an address but empty strings: no navigation item and no screen', async () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    await renderAt('/')
    expect(screen.getByText('Conversations content')).toBeInTheDocument()
    expectNoItem()
    cleanup()
    await expectAsUnknownRoute()
  })

  it.each(['javascript:alert(1)', 'ftp://example.invalid/form', 'not an address'])(
    'with the non-http(s) value %p: as unset',
    async (value) => {
      process.env.POLIS2_SIGNUP_URL = value
      setStrings(BODY, LINK)
      await renderAt('/')
      expectNoItem()
      cleanup()
      await expectAsUnknownRoute()
    }
  )

  it('with an address and its strings: the item, the heading, the body and the link', async () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    setStrings(BODY, LINK)
    await renderAt('/account/polis2')

    const nav = screen.getByRole('navigation', { name: 'Primary' })
    const item = screen.getByRole('link', { name: 'Polis 2' })
    expect(nav).toContainElement(item)
    expect(item).toHaveAttribute('href', '/account/polis2')
    expect(item).toHaveClass('shell-link-current')

    expect(screen.getByRole('heading', { level: 3, name: 'Polis 2' })).toBeInTheDocument()
    expect(screen.getByText(BODY)).toBeInTheDocument()
    const link = screen.getByRole('link', { name: LINK })
    expect(link).toHaveAttribute('href', ADDRESS)
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
    expect(screen.getAllByRole('link', { name: LINK })).toHaveLength(1)
  })

  it('signed out, at its address: the sign-in page, and sign-in comes back to the screen', async () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    setStrings(BODY, LINK)
    mockAuth.isAuthenticated = false
    mockAuth.signinRedirect.mockClear()
    // A browser router, so that a redirect (to /signin, as every other
    // protected screen does) changes the address SignIn reads.
    window.history.pushState({}, '', '/account/polis2')
    try {
      await act(async () => {
        render(
          <ThemeUIProvider theme={theme}>
            <Provider store={configureStore({ reducer: rootReducer })}>
              <BrowserRouter>
                <App />
              </BrowserRouter>
            </Provider>
          </ThemeUIProvider>
        )
      })
      expect(window.location.pathname).toBe('/account/polis2')
      expectNoScreen()
      expectNoItem()
      fireEvent.click(screen.getByRole('button', { name: 'Sign In' }))
      expect(mockAuth.signinRedirect).toHaveBeenCalledWith({
        state: { returnTo: '/account/polis2' }
      })
    } finally {
      window.history.pushState({}, '', '/')
    }
  })

  it('while sign-in loads: neither the sign-in page nor the screen', async () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    setStrings(BODY, LINK)
    mockAuth.isAuthenticated = false
    mockAuth.isLoading = true
    await renderAt('/account/polis2')
    expect(screen.queryByRole('button', { name: 'Sign In' })).not.toBeInTheDocument()
    expectNoScreen()
  })

  it('signed out, with the shipped strings: its path is an unknown route', async () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    mockAuth.isAuthenticated = false
    await expectAsUnknownRoute()
    expect(screen.queryByRole('button', { name: 'Sign In' })).not.toBeInTheDocument()
  })

  it('the header word is Polis', async () => {
    await renderAt('/')
    const brand = screen.getByRole('navigation', { name: 'Primary' }).querySelector('.shell-brand')
    expect(brand).toHaveTextContent(/^Polis$/)
  })
})

// A browser router, so that a redirect changes the address SignIn reads.
const renderInBrowserAt = (path, state = null) => {
  window.history.pushState(state, '', path)
  act(() => {
    render(
      <ThemeUIProvider theme={theme}>
        <Provider store={configureStore({ reducer: rootReducer })}>
          <BrowserRouter>
            <App />
          </BrowserRouter>
        </Provider>
      </ThemeUIProvider>
    )
  })
}

// Signs in from the page now shown and returns the path sign-in comes back to.
const signInReturnsTo = () => {
  mockAuth.signinRedirect.mockClear()
  fireEvent.click(screen.getByRole('button', { name: 'Sign In' }))
  expect(mockAuth.signinRedirect).toHaveBeenCalledTimes(1)
  return mockAuth.signinRedirect.mock.calls[0][0].state.returnTo
}

const followHeaderSignIn = () => {
  fireEvent.click(screen.getByRole('link', { name: 'Sign in' }))
  expect(window.location.pathname).toBe('/signin')
}

describe('moving between the Polis 2 screen and the other signed-in screens', () => {
  beforeEach(() => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    setStrings(BODY, LINK)
  })

  it('keeps focus on the activated navigation link, with no extra request', async () => {
    const net = recordRequests()
    try {
      await journey(net)
    } finally {
      net.restore()
    }
  })

  const journey = async (net) => {
    await renderAt('/account/polis2')
    const sent = net.lines()
    const whoami = opsGet.mock.calls.length

    const account = screen.getByRole('link', { name: 'Account' })
    account.focus()
    fireEvent.click(account)
    expect(account).toBeInTheDocument()
    expect(account).toHaveClass('shell-link-current')
    expect(document.activeElement).toBe(account)

    const polis2 = screen.getByRole('link', { name: 'Polis 2' })
    polis2.focus()
    fireEvent.click(polis2)
    expect(screen.getByText(BODY)).toBeInTheDocument()
    expect(polis2).toBeInTheDocument()
    expect(document.activeElement).toBe(polis2)

    await act(async () => {})
    expect(net.lines()).toEqual(sent)
    expect(opsGet.mock.calls.length).toBe(whoami)
  }

  it('shows Operations on the first render after the move, for an account with operations', async () => {
    opsGet.mockImplementationOnce(() =>
      Promise.resolve({ status: 200, body: { ops: true, pages: [] } })
    )
    await renderAt('/account/polis2')
    expect(screen.getByRole('link', { name: 'Operations' })).toBeInTheDocument()
    const whoami = opsGet.mock.calls.length

    // Synchronous clicks: what the navigation shows before any request answers.
    fireEvent.click(screen.getByRole('link', { name: 'Account' }))
    expect(screen.getByRole('link', { name: 'Operations' })).toBeInTheDocument()
    fireEvent.click(screen.getByRole('link', { name: 'Polis 2' }))
    expect(screen.getByRole('link', { name: 'Operations' })).toBeInTheDocument()
    await act(async () => {})
    expect(opsGet.mock.calls.length).toBe(whoami)
  })
})

describe('signing in from the signed-out Polis 2 screen', () => {
  beforeEach(() => {
    mockAuth.isAuthenticated = false
  })

  afterEach(() => {
    jest.useRealTimers()
    window.history.pushState(null, '', '/')
  })

  const configure = () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    setStrings(BODY, LINK)
  }

  it("the header's Sign in link: sign-in comes back to the screen", () => {
    configure()
    renderInBrowserAt('/account/polis2')
    followHeaderSignIn()
    expect(signInReturnsTo()).toBe('/account/polis2')
  })

  it('while sign-in loads past its wait: the sign-in page at its address, coming back to it', () => {
    configure()
    jest.useFakeTimers()
    mockAuth.isLoading = true
    renderInBrowserAt('/account/polis2')
    expect(screen.queryByRole('button', { name: 'Sign In' })).not.toBeInTheDocument()
    act(() => {
      jest.advanceTimersByTime(3000)
    })
    expect(window.location.pathname).toBe('/account/polis2')
    expect(signInReturnsTo()).toBe('/account/polis2')
    followHeaderSignIn()
    expect(signInReturnsTo()).toBe('/account/polis2')
  })

  describe.each([
    ['configured', configure],
    ['with the shipped strings', () => (process.env.POLIS2_SIGNUP_URL = ADDRESS)]
  ])('every other route, %s, signs in as before', (_label, setUp) => {
    beforeEach(() => setUp())

    it('/signin directly: its button and its header link return to /signin', () => {
      renderInBrowserAt('/signin')
      expect(signInReturnsTo()).toBe('/signin')
      followHeaderSignIn()
      expect(signInReturnsTo()).toBe('/signin')
    })

    it('another protected route: sent to /signin, which returns to /signin', () => {
      renderInBrowserAt('/account')
      expect(window.location.pathname).toBe('/signin')
      expect(signInReturnsTo()).toBe('/signin')
      followHeaderSignIn()
      expect(signInReturnsTo()).toBe('/signin')
    })

    it('another protected route while sign-in loads past its wait: sent to /signin', () => {
      jest.useFakeTimers()
      mockAuth.isLoading = true
      renderInBrowserAt('/account')
      act(() => {
        jest.advanceTimersByTime(3000)
      })
      expect(window.location.pathname).toBe('/signin')
      expect(signInReturnsTo()).toBe('/signin')
    })
  })

  it('with the shipped strings, the header link and /signin ignore a return to the screen', () => {
    process.env.POLIS2_SIGNUP_URL = ADDRESS
    renderInBrowserAt('/signin', { usr: { returnTo: '/account/polis2' }, key: 'k', idx: 0 })
    expect(signInReturnsTo()).toBe('/signin')
    followHeaderSignIn()
    expect(signInReturnsTo()).toBe('/signin')
  })
})
