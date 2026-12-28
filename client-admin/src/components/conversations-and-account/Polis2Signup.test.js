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
