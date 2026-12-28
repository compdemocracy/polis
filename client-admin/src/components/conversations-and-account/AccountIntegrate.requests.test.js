// Account and Integrate send no request of their own and no write, through the
// real App, store, router and network helper; the embed code's bytes are
// edge's template exactly.
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../../test-utils'
import { recordRequests, reply } from '../../test-request-recorder'
import { resetOpsAccessForTests } from '../ops/useOpsAccess'
import { UserProvider } from '../../util/auth'
import Url from '../../util/url'
import Integrate from './Integrate'
import rootReducer from '../../reducers'
import theme from '../../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const USER = {
  uid: 4242,
  hname: 'Made Up Person',
  email: 'owner@example.invalid',
  site_ids: ['polis_site_id_madeup', 'polis_site_id_second']
}

// Edge's template (Integrate.js), with its line breaks and indentation.
const edgeSnippet = (siteId) => `
    <div
      class="polis"
      data-page_id="PAGE_ID"
      data-site_id="${siteId}">
    </div>
    <script async src="${Url.urlPrefix}embed.js"></script>
  `

const SHELL = ['GET /api/v3/delphi/me', 'GET /api/v3/ops/whoami', 'GET /api/v3/users']

const answers = (user) => (request) => {
  if (request.path === '/api/v3/users') return user
  if (request.path === '/api/v3/delphi/me') return { delphi_entitled: false }
  if (request.path === '/api/v3/ops/whoami') return reply(404)
  return reply(404)
}

let net
let App
const originalEnv = process.env

beforeAll(() => {
  process.env = {
    ...originalEnv,
    POLIS_BUILD_INFO: { version_display: '0.0.0+test', commit: 'abc1234', distance: 0 }
  }
  App = require('../../app').default
})

afterAll(() => {
  process.env = originalEnv
})

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
})

afterEach(() => {
  net?.restore()
  net = null
})

const renderAt = (route, user = USER) => {
  net = recordRequests({ respond: answers(user) })
  window.history.pushState({}, 'Test page', route)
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

const sent = () => [...net.lines()].sort()
const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))

// Every click a person can make on the page's own content.
const clickEverything = (root) => {
  for (const el of root.querySelectorAll('*')) fireEvent.click(el)
}

describe('Account', () => {
  it('sends only the shell reads, shows edge fields, and no click on it sends anything', async () => {
    renderAt('/account')
    await screen.findByText('Hi Made!')
    await settle()
    expect(sent()).toEqual(SHELL)
    expect(screen.getByRole('heading', { name: 'Account' }).tagName).toBe('H3')
    expect(screen.getByText('Made Up Person')).toBeInTheDocument()
    expect(screen.getByText('owner@example.invalid')).toBeInTheDocument()
    net.clear()
    const page = screen.getByText('Hi Made!').parentElement
    clickEverything(page)
    await settle()
    expect(net.requests).toEqual([])
    expect(window.location.pathname).toBe('/account')
    expect(page.querySelectorAll('button, input, select, textarea, a')).toHaveLength(0)
  })
})

describe('Integrate', () => {
  it("sends only the shell reads, and its code is edge's bytes with the first site ID", async () => {
    renderAt('/integrate')
    const pre = await waitFor(() => {
      const el = document.querySelector('pre')
      expect(el.textContent).toContain('polis_site_id_madeup')
      return el
    })
    await settle()
    expect(sent()).toEqual(SHELL)
    expect(pre.textContent).toBe(edgeSnippet('polis_site_id_madeup'))
    expect(pre.querySelectorAll('*')).toHaveLength(0)
    expect(screen.getByRole('heading', { name: 'Integrate' }).tagName).toBe('H3')
  })

  it("shows edge's instructions, word for word", async () => {
    renderAt('/integrate')
    await screen.findByRole('heading', { name: 'Integrate' })
    for (const words of [
      'Copy and paste this code into your content management template. Each page (article, post) requires a unique string in the "PAGE_ID" field. This should be consistent over time and unique to each of your pages (like the article title).',
      'When this embed code loads on your website, it will either create a new conversation (if one is not already associated with the string passed into PAGE_ID) or load an existing conversation.',
      'This embed code will keep track of what conversations belongs on what pages via the data-page_id HTML attribute.',
      'Simply replace "PAGE_ID", either manually or in your templates, to create new conversations and load existing ones in the right place.'
    ]) {
      expect(screen.getByText(words).textContent).toBe(words)
    }
  })

  it('has no control, and no click on it sends anything or moves', async () => {
    renderAt('/integrate')
    const pre = await waitFor(() => {
      const el = document.querySelector('pre')
      expect(el.textContent).toContain('polis_site_id_madeup')
      return el
    })
    await settle()
    net.clear()
    const page = screen.getByRole('heading', { name: 'Integrate' }).parentElement
    expect(page.contains(pre)).toBe(true)
    expect(page.querySelectorAll('button, input, select, textarea, a')).toHaveLength(0)
    clickEverything(page)
    await settle()
    expect(net.requests).toEqual([])
    expect(window.location.pathname).toBe('/integrate')
  })
})

describe("Integrate's code before and without a site ID (edge's branches)", () => {
  const renderWithUser = (user) =>
    render(
      <ThemeUIProvider theme={theme}>
        <Provider
          store={configureStore({
            reducer: () => ({ user: { user, loading: false, error: null } })
          })}>
          <UserProvider>
            <Integrate />
          </UserProvider>
        </Provider>
      </ThemeUIProvider>
    )

  it.each([
    ['no user yet', null, '__loading, try refreshing__'],
    ['a user with no site IDs', { uid: 1, hname: 'Someone' }, 'undefined'],
    ['a user with an empty list', { uid: 1, hname: 'Someone', site_ids: [] }, 'undefined']
  ])('with %s shows the code with %p as its site ID', (_n, user, siteId) => {
    const rec = recordRequests({ respond: () => reply(404) })
    try {
      renderWithUser(user)
      expect(document.querySelector('pre').textContent).toBe(edgeSnippet(siteId))
      expect(rec.requests).toEqual([])
    } finally {
      rec.restore()
    }
  })
})
