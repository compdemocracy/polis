// The shell's requests, read at the transport: a page load and each gesture in
// the header and the conversation frame send exactly what the code they run
// sends, and the header itself never writes.
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../test-utils'
import { recordRequests, reply } from '../test-request-recorder'
import { resetOpsAccessForTests } from './ops/useOpsAccess'
import rootReducer from '../reducers'
import theme from '../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

// The screens inside the shell stand in as empty components, so that what is
// recorded is the shell's own requests and the conversation frame's.
jest.mock('./conversations-and-account/Conversations', () => {
  return function Screen() {
    return <div data-testid="screen-conversations" />
  }
})
jest.mock('./conversations-and-account/Integrate', () => {
  return function Screen() {
    return <div data-testid="screen-integrate" />
  }
})
jest.mock('./conversations-and-account/Account', () => {
  return function Screen() {
    return <div data-testid="screen-account" />
  }
})
jest.mock('./conversation-admin/ConversationConfig', () => {
  return function Screen() {
    return <div data-testid="screen-configure" />
  }
})
jest.mock('./conversation-admin/ShareAndEmbed', () => {
  return function Screen() {
    return <div data-testid="screen-distribute" />
  }
})
jest.mock('./conversation-admin/comment-moderation/', () => {
  return function Screen() {
    return <div data-testid="screen-moderate" />
  }
})
jest.mock('./conversation-admin/stats', () => {
  return function Screen() {
    return <div data-testid="screen-monitor" />
  }
})
jest.mock('./conversation-admin/report/Reports', () => {
  return function Screen() {
    return <div data-testid="screen-reports" />
  }
})
jest.mock('./conversation-admin/topic-moderation/', () => {
  return function Screen() {
    return <div data-testid="screen-topics" />
  }
})
jest.mock('./conversation-admin/InviteTree', () => {
  return function Screen() {
    return <div data-testid="screen-invite-tree" />
  }
})
jest.mock('./conversation-admin/InviteCodes', () => {
  return function Screen() {
    return <div data-testid="screen-invite-codes" />
  }
})
jest.mock('./conversation-admin/ParticipantManagement', () => {
  return function Screen() {
    return <div data-testid="screen-participants" />
  }
})
jest.mock('./conversation-admin/BYODConfig', () => {
  return function Screen() {
    return <div data-testid="screen-import" />
  }
})

const USER = { uid: 4242, email: 'owner@example.invalid' }

const answers =
  ({ whoami = reply(404), entitled = false, conversation = {} } = {}) =>
  (request) => {
    switch (request.path) {
      case '/api/v3/users':
        return USER
      case '/api/v3/delphi/me':
        return { delphi_entitled: entitled }
      case '/api/v3/ops/whoami':
        return whoami
      case '/api/v3/conversations':
        return {
          conversation_id: new URLSearchParams(request.query).get('conversation_id'),
          topic: 'A made-up topic',
          is_active: true,
          is_mod: true,
          is_owner: true,
          treevite_enabled: false,
          ...conversation
        }
      case '/api/v3/version':
        return { version_display: '0.0.0', commit: 'abc1234', distance: 0 }
      default:
        return reply(404)
    }
  }

let net
let App
const originalEnv = process.env

beforeAll(() => {
  // About reads the build's identity when it loads, as the build defines it.
  process.env = {
    ...originalEnv,
    POLIS_BUILD_INFO: { version_display: '0.0.0+test', commit: 'abc1234', distance: 0 }
  }
  App = require('../app').default
})

afterAll(() => {
  process.env = originalEnv
})

const renderAt = (route, options) => {
  net = recordRequests({ respond: answers(options) })
  window.history.pushState({}, 'Test page', route)
  const store = configureStore({ reducer: rootReducer })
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

// A change of address from outside the page (the address bar, Back, Forward).
const goTo = (route) =>
  act(async () => {
    window.history.pushState({}, 'Test page', route)
    window.dispatchEvent(new PopStateEvent('popstate'))
  })

// Every request sent so far, as "METHOD /path?query", sorted, so a count is a count.
const sent = () => [...net.lines()].sort()

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))

const SHELL = ['GET /api/v3/delphi/me', 'GET /api/v3/ops/whoami', 'GET /api/v3/users']

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
  mockAuth.removeUser.mockClear()
  mockAuth.signoutRedirect.mockClear()
})

afterEach(() => {
  net.restore()
})

describe('a page load', () => {
  it('on the conversation list sends the account, Polis 2 and operations reads once each', async () => {
    renderAt('/')
    await screen.findByTestId('screen-conversations')
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()
    expect(sent()).toEqual(SHELL)
    expect(net.requests.every((r) => r.auth === 'Bearer made-up-access-token')).toBe(true)
  })

  it.each([
    ['/conversations', 'conversations'],
    ['/integrate', 'integrate'],
    ['/account', 'account']
  ])('on %s sends the same three reads and nothing else', async (route, screenName) => {
    renderAt(route)
    await screen.findByTestId(`screen-${screenName}`)
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()
    expect(sent()).toEqual(SHELL)
  })

  it('on a conversation adds one read of that conversation', async () => {
    renderAt('/m/convA')
    await screen.findByTestId('screen-configure')
    await settle()
    expect(sent()).toEqual([...SHELL, 'GET /api/v3/conversations?conversation_id=convA'].sort())
  })

  it('on About adds one version read', async () => {
    renderAt('/home/about')
    await waitFor(() => expect(sent()).toContain('GET /api/v3/version'))
    await settle()
    expect(sent()).toEqual([...SHELL, 'GET /api/v3/version'].sort())
  })

  it('on Operations shares the one operations read with the header', async () => {
    renderAt('/ops')
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()
    expect(sent()).toEqual(SHELL)
  })
})

describe('the header', () => {
  it('shows the wordmark and the destinations, each a link to its page', async () => {
    renderAt('/')
    await screen.findByTestId('screen-conversations')
    const brand = screen.getByText('Polis').closest('a')
    expect(brand).toHaveAttribute('href', '/')
    expect(screen.getByRole('link', { name: 'Conversations' })).toHaveAttribute('href', '/')
    expect(screen.getByRole('link', { name: 'Integrate' })).toHaveAttribute('href', '/integrate')
    expect(screen.getByRole('link', { name: 'Account' })).toHaveAttribute('href', '/account')
    expect(screen.getByRole('link', { name: 'About' })).toHaveAttribute('href', '/home/about')
    const signOut = screen.getByRole('link', { name: /sign out/i })
    expect(signOut).toHaveAttribute('href', '/signout')
    expect(signOut).toHaveAttribute('id', 'signoutLink')
    expect(screen.queryByText(/Polis 2/)).not.toBeInTheDocument()
  })

  it('shows Operations only after the server answers 200', async () => {
    renderAt('/', { whoami: { ops: true, pages: [] } })
    expect(await screen.findByRole('link', { name: 'Operations' })).toHaveAttribute('href', '/ops')
  })

  it.each([
    ['404', reply(404)],
    ['403', reply(403)]
  ])('shows no Operations link when the server answers %s', async (_status, whoami) => {
    renderAt('/', { whoami })
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()
    expect(screen.queryByRole('link', { name: 'Operations' })).not.toBeInTheDocument()
  })

  it('moves between its destinations without sending anything but the About page read', async () => {
    renderAt('/')
    await screen.findByTestId('screen-conversations')
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()

    fireEvent.click(screen.getByRole('link', { name: 'Integrate' }))
    await screen.findByTestId('screen-integrate')
    expect(window.location.pathname).toBe('/integrate')
    fireEvent.click(screen.getByRole('link', { name: 'Account' }))
    await screen.findByTestId('screen-account')
    fireEvent.click(screen.getByRole('link', { name: 'Conversations' }))
    await screen.findByTestId('screen-conversations')
    fireEvent.click(screen.getByText('Polis').closest('a'))
    await screen.findByTestId('screen-conversations')
    await settle()
    expect(sent()).toEqual(SHELL)

    fireEvent.click(screen.getByRole('link', { name: 'About' }))
    await waitFor(() => expect(sent()).toContain('GET /api/v3/version'))
    await settle()
    expect(sent()).toEqual([...SHELL, 'GET /api/v3/version'].sort())
    expect(net.writes()).toEqual([])
  })

  it('signs out through the sign-out page, with no request of its own', async () => {
    renderAt('/')
    await screen.findByTestId('screen-conversations')
    await waitFor(() => expect(sent()).toEqual(SHELL))
    await settle()

    fireEvent.click(screen.getByRole('link', { name: /sign out/i }))
    await waitFor(() => expect(mockAuth.removeUser).toHaveBeenCalledTimes(1))
    await waitFor(() => expect(mockAuth.signoutRedirect).toHaveBeenCalledTimes(1))
    expect(window.location.pathname).toBe('/signout')
    await settle()
    expect(sent()).toEqual(SHELL)
  })
})

describe('the conversation frame', () => {
  // The smallest element holding both the frame's All and Configure links.
  const frameNav = () => {
    let element = screen.getByRole('link', { name: 'Configure' })
    while (element && !within(element).queryByRole('link', { name: 'All' })) {
      element = element.parentElement
    }
    return element
  }

  it('shows its links under the conditions the conversation and the account give', async () => {
    renderAt('/m/convA')
    await screen.findByTestId('screen-configure')
    const nav = frameNav()
    expect(within(nav).getByRole('link', { name: 'All' })).toHaveAttribute('href', '/')
    expect(within(nav).getByRole('link', { name: 'Configure' })).toHaveAttribute('href', '/m/convA')
    expect(within(nav).getByRole('link', { name: 'Distribute' })).toHaveAttribute(
      'href',
      '/m/convA/share'
    )
    expect(within(nav).getByRole('link', { name: 'Moderate' })).toHaveAttribute(
      'href',
      '/m/convA/comments'
    )
    expect(within(nav).getByRole('link', { name: 'Monitor' })).toHaveAttribute(
      'href',
      '/m/convA/stats'
    )
    expect(within(nav).getByRole('link', { name: 'Reports' })).toHaveAttribute(
      'href',
      '/m/convA/reports'
    )
    expect(within(nav).getByRole('link', { name: 'Invite Tree' })).toHaveAttribute(
      'href',
      '/m/convA/invite-tree'
    )
    expect(within(nav).queryByRole('link', { name: 'Invite Codes' })).not.toBeInTheDocument()
    expect(within(nav).queryByRole('link', { name: 'Participants' })).not.toBeInTheDocument()
    expect(within(nav).queryByRole('link', { name: 'Import' })).not.toBeInTheDocument()
    // The site's destinations stay in the header on every conversation page.
    expect(screen.getByRole('link', { name: 'Conversations' })).toHaveAttribute('href', '/')
  })

  it('adds Invite Codes when Invite Tree is on, and Participants and Import with Polis 2', async () => {
    renderAt('/m/convA', { entitled: true, conversation: { treevite_enabled: true } })
    await screen.findByTestId('screen-configure')
    await waitFor(() =>
      expect(within(frameNav()).getByRole('link', { name: 'Participants' })).toHaveAttribute(
        'href',
        '/m/convA/participants'
      )
    )
    const nav = frameNav()
    expect(within(nav).getByRole('link', { name: 'Invite Codes' })).toHaveAttribute(
      'href',
      '/m/convA/invite-codes'
    )
    expect(within(nav).getByRole('link', { name: 'Import' })).toHaveAttribute(
      'href',
      '/m/convA/import'
    )
  })

  it('shows the permission message, and nothing more is sent, without owner or moderator rights', async () => {
    renderAt('/m/convA', { conversation: { is_mod: false, is_owner: false } })
    expect(
      await screen.findByText('Your account does not have the permissions to view this page.')
    ).toBeInTheDocument()
    expect(screen.queryByTestId('screen-configure')).not.toBeInTheDocument()
    await settle()
    expect(sent()).toEqual([...SHELL, 'GET /api/v3/conversations?conversation_id=convA'].sort())
  })

  it('moves between sections without a request', async () => {
    renderAt('/m/convA')
    await screen.findByTestId('screen-configure')
    await settle()
    const before = sent()
    for (const [name, id] of [
      ['Distribute', 'distribute'],
      ['Moderate', 'moderate'],
      ['Monitor', 'monitor'],
      ['Reports', 'reports'],
      ['Invite Tree', 'invite-tree'],
      ['Configure', 'configure']
    ]) {
      fireEvent.click(within(frameNav()).getByRole('link', { name }))
      await screen.findByTestId(`screen-${id}`)
    }
    await settle()
    expect(sent()).toEqual(before)
  })

  it('reads the conversation again after All, the list, and a return', async () => {
    renderAt('/m/convA')
    await screen.findByTestId('screen-configure')
    await settle()
    fireEvent.click(within(frameNav()).getByRole('link', { name: 'All' }))
    await screen.findByTestId('screen-conversations')
    expect(window.location.pathname).toBe('/')
    await settle()
    expect(sent()).toEqual([...SHELL, 'GET /api/v3/conversations?conversation_id=convA'].sort())

    await goTo('/m/convA')
    await screen.findByTestId('screen-configure')
    await settle()
    expect(net.lines().filter((l) => l.startsWith('GET /api/v3/conversations'))).toEqual([
      'GET /api/v3/conversations?conversation_id=convA',
      'GET /api/v3/conversations?conversation_id=convA'
    ])
    expect(net.writes()).toEqual([])
  })

  it('reads the other conversation once on a direct change of address', async () => {
    renderAt('/m/convA')
    await screen.findByTestId('screen-configure')
    await settle()
    await goTo('/m/convB/share')
    await screen.findByTestId('screen-distribute')
    await settle()
    expect(net.lines().filter((l) => l.startsWith('GET /api/v3/conversations'))).toEqual([
      'GET /api/v3/conversations?conversation_id=convA',
      'GET /api/v3/conversations?conversation_id=convB'
    ])
    expect(sent().filter((l) => !l.startsWith('GET /api/v3/conversations'))).toEqual(SHELL)
  })
})
