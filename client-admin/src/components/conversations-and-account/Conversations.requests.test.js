// The conversation lists' requests, read at the transport, with the real App,
// store, router, actions and network helper. The expected requests are the ones
// edge's code sends for the same gesture, except New conversation's, where this
// option has no prompt (the block above that describe says what differs).
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../../test-utils'
import { recordRequests, reply, deferred } from '../../test-request-recorder'
import { resetOpsAccessForTests } from '../ops/useOpsAccess'
import rootReducer from '../../reducers'
import theme from '../../theme'
import Conversations from './Conversations'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

// The conversation sections stand in as empty components: what is recorded on
// the way into a conversation is the frame's own read.
jest.mock('../conversation-admin/ConversationConfig', () => {
  return function Screen() {
    return <div data-testid="screen-configure" />
  }
})

const USER = { uid: 4242, hname: 'Made Up', email: 'owner@example.invalid', site_ids: ['s1'] }

const OWNED = [
  {
    conversation_id: 'convA',
    topic: 'First made-up topic',
    description: 'A made-up description',
    participant_count: 3,
    is_owner: true
  },
  { conversation_id: 'convB', topic: 'Not mine', participant_count: 9, is_owner: false },
  {
    conversation_id: 'convC',
    topic: 'Second made-up topic',
    parent_url: 'https://example.invalid/page',
    participant_count: 0,
    is_owner: true
  }
]

const ALL = [
  {
    conversation_id: 'convX',
    topic: 'Someone else',
    participant_count: 5,
    comment_count: 2,
    modified: 1700000000000,
    created: 1690000000000,
    owner_email: 'x@example.invalid',
    is_active: true
  }
]

const LIST_READ = 'GET /api/v3/conversations?include_all_conversations_i_am_in=true'
const SHELL = ['GET /api/v3/delphi/me', 'GET /api/v3/ops/whoami', 'GET /api/v3/users']

const answers =
  ({ list = () => OWNED, create = () => ({ conversation_id: 'convNew' }), all } = {}) =>
  (request) => {
    if (request.path === '/api/v3/users') return USER
    if (request.path === '/api/v3/delphi/me') return { delphi_entitled: false }
    if (request.path === '/api/v3/ops/whoami') return reply(404)
    if (request.path === '/api/v3/conversations' && request.method === 'POST')
      return create(request)
    if (request.path === '/api/v3/conversations' && request.method === 'GET') {
      const id = new URLSearchParams(request.query).get('conversation_id')
      if (id) return { conversation_id: id, topic: 'Opened', is_owner: true, is_mod: true }
      return list(request)
    }
    if (request.path === '/api/v3/all_conversations') {
      return all
        ? all(request)
        : { conversations: ALL, pagination: { limit: 1, offset: 0, total: 3, hasMore: true } }
    }
    return reply(404)
  }

let net
let App
let consoleError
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

const renderAt = (route, options) => {
  net = recordRequests({ respond: answers(options) })
  window.history.pushState({}, 'Test page', route)
  const store = configureStore({ reducer: rootReducer })
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </Provider>
    </ThemeUIProvider>
  )
  return store
}

const sent = () => [...net.lines()].sort()
const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
// jsdom does not load another document; it reports each attempt to its virtual
// console as this error, which is how a document load is counted here.
let navigationErrors = []
const onJsdomError = (e) => {
  if (/Not implemented: navigation/.test(e?.message)) navigationErrors.push(e)
}
const documentLoads = () => navigationErrors.length

// One activation of New conversation's button, which creates at once.
const create = () => {
  fireEvent.click(screen.getByRole('button', { name: 'Create new conversation' }))
}

// The keys and clicks a browser sends, since jsdom turns no key into a click. On a
// focused button, Enter clicks it (detail 0) at each keydown whose default is not
// cancelled, and a held Enter repeats its keydown with repeat true; Space clicks
// it at the keyup when neither its first keydown nor the keyup was cancelled, and
// a held Space repeats its keydown too. A pointer click is a press, a release and
// the click, whose detail counts the clicks of one multi-click (2 for the second
// click of a double click).
const CODE = { Enter: 'Enter', ' ': 'Space' }
const keyDown = (b, key, repeat) => {
  const notCancelled = fireEvent.keyDown(b, { key, code: CODE[key], repeat })
  if (key === 'Enter' && notCancelled) fireEvent.click(b, { detail: 0 })
  return notCancelled
}
const keyUp = (b, key, armed) => {
  const notCancelled = fireEvent.keyUp(b, { key, code: CODE[key] })
  if (key === ' ' && armed && notCancelled) fireEvent.click(b, { detail: 0 })
}
// One press and release of a key, no repeat.
const tap = (b, key) => keyUp(b, key, keyDown(b, key, false))
// A key held down: its first keydown, then each call is one more repeat, and
// release() lets it go.
const holdKey = (key) => {
  let armed = null
  const hold = (b) => {
    if (armed === null) armed = keyDown(b, key, false)
    else keyDown(b, key, true)
  }
  hold.release = (b) => {
    keyUp(b, key, armed)
    armed = null
  }
  return hold
}
const pointerClick = (b, detail) => {
  fireEvent.mouseDown(b, { detail })
  fireEvent.mouseUp(b, { detail })
  fireEvent.click(b, { detail })
}
// One multi-click: each call is its next click (detail 1, 2, 3 ...).
const multiClick = () => {
  let detail = 0
  return (b) => {
    detail += 1
    pointerClick(b, detail)
  }
}
// Separate single clicks: each call is a click of its own (detail 1).
const singleClicks = () => (b) => pointerClick(b, 1)
// Each is a factory: one gesture per test.
const PRESSES = [
  ['one held Enter', () => holdKey('Enter')],
  ['one multi-click', multiClick],
  ['separate single clicks', singleClicks]
]

const ready = async () => {
  await screen.findByText('First made-up topic')
  await settle()
}

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
  consoleError = jest.spyOn(console, 'error').mockImplementation(() => {})
  navigationErrors = []
  window._virtualConsole.on('jsdomError', onJsdomError)
  delete process.env.ADMIN_UIDS
})

afterEach(() => {
  net.restore()
  consoleError.mockRestore()
  window._virtualConsole.off('jsdomError', onJsdomError)
  delete process.env.ADMIN_UIDS
})

describe('the owner list', () => {
  it('loads with one read of the list and no write', async () => {
    renderAt('/')
    await ready()
    expect(sent()).toEqual([...SHELL, LIST_READ].sort())
    expect(net.writes()).toEqual([])
    const listRead = net.requests.find((r) => r.url === LIST_READ.slice(4))
    expect(listRead.auth).toBe('Bearer made-up-access-token')
  })

  it('shows only owned rows, in the order sent, with every field edge shows', async () => {
    renderAt('/')
    await ready()
    expect(screen.queryByText('Not mine')).not.toBeInTheDocument()
    const first = screen.getByText('First made-up topic')
    const second = screen.getByText('Second made-up topic')
    expect(first.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.getByText('A made-up description')).toBeInTheDocument()
    expect(screen.getByText('Embedded on https://example.invalid/page')).toBeInTheDocument()
    expect(screen.getByText('3 participants')).toBeInTheDocument()
    expect(screen.getByText('0 participants')).toBeInTheDocument()
  })

  it.each([
    ['the title', 'First made-up topic'],
    ['the description', 'A made-up description'],
    ['the participant count', '3 participants']
  ])(
    'opens a conversation from %s with the router, adding only the frame read',
    async (_n, text) => {
      renderAt('/')
      await ready()
      net.clear()
      fireEvent.click(screen.getByText(text))
      await screen.findByTestId('screen-configure')
      await settle()
      expect(window.location.pathname).toBe('/m/convA')
      expect(net.lines()).toEqual(['GET /api/v3/conversations?conversation_id=convA'])
      expect(documentLoads()).toBe(0)
    }
  )

  it('after a refused read reads again at once, and the second read clears the error (edge)', async () => {
    const held = deferred()
    let reads = 0
    renderAt('/', {
      list: () => {
        reads += 1
        return reads === 1 ? reply(500, { error: 'made-up' }) : held.promise
      }
    })
    await waitFor(() => expect(reads).toBe(2))
    await settle()
    expect(screen.queryByText(/Error loading conversations/)).not.toBeInTheDocument()
    expect(screen.getByText('Loading conversations...')).toBeInTheDocument()
    expect(net.lines().filter((l) => l === LIST_READ)).toHaveLength(2)
    expect(net.writes()).toEqual([])
  })
})

// What this file expects that edge does not send: edge's Create new conversation
// button opens a prompt, and the draft is made by one of its three exits (the X,
// Maybe Later, Create Conversation). Here there is no prompt, so the X and Maybe
// Later exits do not exist, and one activation of the button creates: the same
// one POST, body and document load as edge's Create Conversation exit. A second
// activation before that create is answered sends nothing, so two quick clicks
// make one draft, edge's count. Once a create has succeeded the list sends no
// other: the document it started to load is the conversation, and edge removes
// its focused exit, so a held Enter there makes one draft too. After a refused or
// lost create the button works again. Every other expectation in this file is
// edge's.
describe('New conversation', () => {
  const button = () => screen.getByRole('button', { name: 'Create new conversation' })
  const expectTheCreate = (post) => {
    expect(post).toMatchObject({
      method: 'POST',
      path: '/api/v3/conversations',
      query: '',
      auth: 'Bearer made-up-access-token'
    })
    expect(post.rawBody).toBe('{"is_draft":true,"is_active":true}')
    expect(Object.keys(post.body)).toEqual(['is_draft', 'is_active'])
  }

  it('sends nothing on page load, and the page has no prompt, link or image of one', async () => {
    renderAt('/')
    await ready()
    expect(net.writes()).toEqual([])
    expect(net.lines().filter((l) => l.startsWith('POST'))).toEqual([])
    expect(documentLoads()).toBe(0)
    expect(screen.queryByText(/Introducing Polis 2/)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Maybe Later' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Close' })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Create Conversation' })).not.toBeInTheDocument()
    expect(document.querySelector('a[href*="pro.pol.is"]')).toBeNull()
    expect(document.querySelectorAll('img')).toHaveLength(0)
    expect(document.querySelectorAll('form, input, textarea, dialog')).toHaveLength(0)
    expect(button()).not.toBeDisabled()
  })

  it('one activation sends one POST of exactly {is_draft:true,is_active:true} and loads a new document', async () => {
    renderAt('/')
    await ready()
    net.clear()
    fireEvent.click(button())
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    expect(net.requests).toHaveLength(1)
    expectTheCreate(net.requests[0])
    // Not a router move: the list is still the page this document shows.
    expect(window.location.pathname).toBe('/')
    expect(screen.getByText('First made-up topic')).toBeInTheDocument()
    expect(documentLoads()).toBe(1)
  })

  it("two quick activations send one POST and load one document (edge's count)", async () => {
    renderAt('/')
    await ready()
    net.clear()
    fireEvent.click(button())
    fireEvent.click(button())
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/conversations'])
    expect(documentLoads()).toBe(1)
  })

  it('while the create is unanswered, more activations send nothing and the button is unchanged', async () => {
    const held = deferred()
    renderAt('/', { create: () => held.promise })
    await ready()
    net.clear()
    fireEvent.click(button())
    await waitFor(() => expect(net.lines()).toEqual(['POST /api/v3/conversations']))
    fireEvent.click(button())
    fireEvent.click(button())
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/conversations'])
    expect(documentLoads()).toBe(0)
    expect(button()).not.toBeDisabled()
    expect(button()).not.toHaveAttribute('aria-disabled')
    await act(async () => held.resolve({ conversation_id: 'convNew' }))
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/conversations'])
  })

  it('once a create has succeeded, further activations on the same list send nothing', async () => {
    renderAt('/')
    await ready()
    net.clear()
    fireEvent.click(button())
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    fireEvent.click(button())
    fireEvent.click(button())
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/conversations'])
    expect(documentLoads()).toBe(1)
    expect(screen.getByText('First made-up topic')).toBeInTheDocument()
    expect(button()).not.toBeDisabled()
    expect(button()).not.toHaveAttribute('aria-disabled')
  })

  it.each(PRESSES)(
    '%s across the reply (before it, as it lands, and after it with the list still shown) sends one POST',
    async (_n, gesture) => {
      const press = gesture()
      const held = deferred()
      renderAt('/', { create: () => held.promise })
      await ready()
      net.clear()
      const b = button()
      b.focus()
      press(b)
      await waitFor(() => expect(net.lines()).toEqual(['POST /api/v3/conversations']))
      press(b)
      press(b)
      await settle()
      await act(async () => {
        held.resolve({ conversation_id: 'convNew' })
        for (let i = 0; i < 25; i += 1) {
          press(b)
          await Promise.resolve()
        }
      })
      await waitFor(() => expect(documentLoads()).toBeGreaterThanOrEqual(1))
      for (let i = 0; i < 5; i += 1) {
        press(b)
        await settle()
      }
      expect(screen.getByText('First made-up topic')).toBeInTheDocument()
      expect(document.activeElement).toBe(b)
      expect(net.lines()).toEqual(['POST /api/v3/conversations'])
      expect(documentLoads()).toBe(1)
    }
  )

  it("assigns '/m/' + the reply's conversation_id to window.location", async () => {
    // A reply id that resolves back to this document turns the assignment into a
    // fragment change, which jsdom performs, so the exact address can be read.
    renderAt('/', { create: () => ({ conversation_id: '../#made-up-new' }) })
    await ready()
    create()
    await waitFor(() => expect(window.location.hash).toBe('#made-up-new'))
    expect(window.location.pathname).toBe('/')
    expect(net.writes()).toHaveLength(1)
    window.history.replaceState({}, '', '/')
  })

  it('on a refused POST still loads a new document, as edge does (its address is /m/undefined)', async () => {
    renderAt('/', { create: () => reply(500, { error: 'made-up' }) })
    await ready()
    net.clear()
    create()
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    expect(net.lines()).toEqual(['POST /api/v3/conversations'])
  })

  const FAILURES = [
    ['after a refused POST', () => reply(500, { error: 'made-up' })],
    [
      'after a POST lost on the network',
      () => {
        throw new Error('made-up network failure')
      }
    ]
  ]
  // The server may save the draft and the browser still get no id (the reply lost,
  // or a 500 from the lookup after the insert). The ref is then cleared for a
  // retry, but the rest of the same gesture is not a retry: a held Enter's repeats,
  // the second click of a double click. A separate gesture is.
  const GESTURES = [
    [
      'one held Enter (repeated keydowns, no keyup)',
      'its release and a fresh press',
      () => {
        const hold = holdKey('Enter')
        return {
          start: hold,
          more: hold,
          repeats: 5,
          retry: (b) => {
            hold.release(b)
            hold(b)
          },
          afterRetry: (b) => {
            hold(b)
            hold(b)
          }
        }
      }
    ],
    [
      'one double click (clicks of detail 1 and 2)',
      'a new single click (detail 1)',
      () => {
        const click = multiClick()
        return {
          start: click,
          more: click,
          repeats: 1,
          retry: (b) => pointerClick(b, 1),
          afterRetry: (b) => {
            pointerClick(b, 2)
            pointerClick(b, 1)
          }
        }
      }
    ]
  ]
  it.each(
    FAILURES.flatMap(([failed, failure]) =>
      GESTURES.map(([gesture, retry, make]) => [failed, gesture, retry, failure, make])
    )
  )(
    '%s with the draft saved, %s sends one POST; %s sends one more, and nothing follows its success',
    async (_f, _g, _r, failure, make) => {
      let saved = 0
      renderAt('/', {
        create: () => {
          saved += 1
          return saved === 1 ? failure() : { conversation_id: 'convNew' }
        }
      })
      await ready()
      net.clear()
      const b = button()
      b.focus()
      const g = make()
      g.start(b)
      await waitFor(() => expect(documentLoads()).toBe(1))
      await settle()
      expect(net.requests).toHaveLength(1)
      for (let i = 0; i < g.repeats; i += 1) {
        g.more(b)
        await settle()
      }
      expect(net.requests).toHaveLength(1)
      expect(saved).toBe(1)
      expect(documentLoads()).toBe(1)
      expect(button()).not.toBeDisabled()
      g.retry(b)
      await waitFor(() => expect(documentLoads()).toBe(2))
      await settle()
      expect(net.requests).toHaveLength(2)
      net.requests.forEach(expectTheCreate)
      g.afterRetry(b)
      await settle()
      expect(net.requests).toHaveLength(2)
      expect(saved).toBe(2)
      expect(documentLoads()).toBe(2)
    }
  )

  const KEYS = [
    ['Enter', 'Enter'],
    ['Space', ' ']
  ]
  it.each(KEYS)('one press and release of %s creates once', async (_n, key) => {
    renderAt('/')
    await ready()
    net.clear()
    const b = button()
    b.focus()
    tap(b, key)
    await waitFor(() => expect(documentLoads()).toBe(1))
    await settle()
    expect(net.requests).toHaveLength(1)
    expectTheCreate(net.requests[0])
  })

  it.each(
    KEYS.flatMap(([name, key]) => [
      [name, 'failed', key, () => reply(500, { error: 'made-up' }), 2],
      [name, 'succeeded', key, () => ({ conversation_id: 'convNew' }), 1]
    ])
  )(
    '%s pressed, released and pressed again after the first create %s',
    async (_n, _outcome, key, first, expected) => {
      let posts = 0
      renderAt('/', {
        create: () => {
          posts += 1
          return posts === 1 ? first() : { conversation_id: 'convNew' }
        }
      })
      await ready()
      net.clear()
      const b = button()
      b.focus()
      tap(b, key)
      await waitFor(() => expect(documentLoads()).toBe(1))
      await settle()
      tap(b, key)
      await settle()
      await waitFor(() => expect(net.requests).toHaveLength(expected))
      await waitFor(() => expect(documentLoads()).toBe(expected))
      await settle()
      expect(net.requests).toHaveLength(expected)
      expect(documentLoads()).toBe(expected)
    }
  )

  it.each(['Enter', ' '])(
    'the key %j: a native button outside any form, focusable; the keys alone send nothing, and the click a browser sends for the key creates once',
    async (key) => {
      renderAt('/')
      await ready()
      net.clear()
      const b = button()
      expect(b.tagName).toBe('BUTTON')
      expect(b.form).toBeNull()
      expect(b).not.toHaveAttribute('tabindex')
      b.focus()
      expect(document.activeElement).toBe(b)
      // jsdom does not turn a key on a button into a click, as a browser does, so
      // the keys alone must send nothing; the browser's click (detail 0) is sent
      // after them, twice.
      fireEvent.keyDown(b, { key, code: key === ' ' ? 'Space' : key })
      fireEvent.keyUp(b, { key, code: key === ' ' ? 'Space' : key })
      await settle()
      expect(net.requests).toEqual([])
      fireEvent.click(b, { detail: 0 })
      fireEvent.click(b, { detail: 0 })
      await waitFor(() => expect(documentLoads()).toBe(1))
      await settle()
      expect(net.requests).toHaveLength(1)
      expectTheCreate(net.requests[0])
    }
  )

  it('while the owner list is still loading sends one POST and no second list read', async () => {
    const held = deferred()
    renderAt('/', { list: () => held.promise })
    await waitFor(() => expect(net.lines()).toContain(LIST_READ))
    expect(screen.getByText('Loading conversations...')).toBeInTheDocument()
    create()
    await waitFor(() => expect(documentLoads()).toBe(1))
    await act(async () => held.resolve(OWNED))
    await screen.findByText('First made-up topic')
    await settle()
    expect(sent()).toEqual([...SHELL, LIST_READ, 'POST /api/v3/conversations'].sort())
  })
})

describe('the privileged list', () => {
  const allLines = () => net.lines().filter((l) => l.startsWith('GET /api/v3/all_conversations'))

  const openAll = async () => {
    process.env.ADMIN_UIDS = '[4242]'
    renderAt('/')
    await ready()
    fireEvent.click(await screen.findByText('All Conversations', { selector: 'span' }))
    await screen.findByText('Someone else')
    await settle()
  }

  it('is not offered to an account that is not an administrator', async () => {
    renderAt('/')
    await ready()
    expect(screen.queryByText('My Conversations')).not.toBeInTheDocument()
    expect(screen.queryByPlaceholderText('Owner email contains...')).not.toBeInTheDocument()
  })

  it('opens with one read sorted by update, newest first', async () => {
    await openAll()
    expect(allLines()).toEqual(['GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc'])
    expect(net.writes()).toEqual([])
    expect(net.requests.find((r) => r.path === '/api/v3/all_conversations').auth).toBe(
      'Bearer made-up-access-token'
    )
  })

  it("keeps edge's inputs, placeholders and options", async () => {
    await openAll()
    expect(screen.getByPlaceholderText('Owner email contains...')).toHaveAttribute('type', 'text')
    for (const name of [
      'Min comments',
      'Min participants',
      'Updated in last N days',
      'Created in last N days'
    ]) {
      const input = screen.getByPlaceholderText(name)
      expect(input).toHaveAttribute('type', 'number')
      expect(input).toHaveAttribute('min', '0')
      expect(input.form).toBeNull()
    }
    expect(document.querySelectorAll('form')).toHaveLength(0)
    const apply = screen.getByRole('button', { name: 'Apply' })
    expect(apply).not.toBeDisabled()
  })

  it('sends nothing while filters are typed, nor on Enter', async () => {
    await openAll()
    net.clear()
    const email = screen.getByPlaceholderText('Owner email contains...')
    fireEvent.change(email, { target: { value: 'a@b' } })
    fireEvent.keyDown(email, { key: 'Enter', code: 'Enter' })
    fireEvent.change(screen.getByPlaceholderText('Min comments'), { target: { value: '2' } })
    await settle()
    expect(net.requests).toEqual([])
  })

  it('applies every filter in one read with the query in edge order, negative and fractional values included', async () => {
    await openAll()
    net.clear()
    fireEvent.change(screen.getByPlaceholderText('Owner email contains...'), {
      target: { value: 'a@b' }
    })
    const [status, sortBy, sortDir] = screen.getAllByRole('combobox')
    fireEvent.change(status, { target: { value: 'false' } })
    fireEvent.change(screen.getByPlaceholderText('Min comments'), { target: { value: '-1' } })
    fireEvent.change(screen.getByPlaceholderText('Min participants'), {
      target: { value: '2.5' }
    })
    fireEvent.change(screen.getByPlaceholderText('Updated in last N days'), {
      target: { value: '3' }
    })
    fireEvent.change(screen.getByPlaceholderText('Created in last N days'), {
      target: { value: '4' }
    })
    fireEvent.change(sortBy, { target: { value: 'created' } })
    fireEvent.change(sortDir, { target: { value: 'asc' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await screen.findByText('Someone else')
    await settle()
    expect(allLines()).toEqual([
      'GET /api/v3/all_conversations?owner_email=a%40b&is_active=false&recently_updated_days=3&recently_created_days=4&min_comment_count=-1&min_participant_count=2.5&sort_by=created&sort_dir=asc&limit=1&offset=0'
    ])
    expect(net.writes()).toEqual([])
  })

  it('pages with the limit and offset from the reply', async () => {
    await openAll()
    net.clear()
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await screen.findByText('Someone else')
    await settle()
    expect(allLines()).toEqual([
      'GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc&limit=1&offset=1'
    ])
  })

  it('pages from a reply whose limit and offset differ: Next and First send the reply limit and the new offset', async () => {
    const page = { limit: 10, offset: 20, total: 100, hasMore: true }
    process.env.ADMIN_UIDS = '[4242]'
    renderAt('/', { all: () => ({ conversations: ALL, pagination: page }) })
    await ready()
    fireEvent.click(await screen.findByText('All Conversations', { selector: 'span' }))
    await screen.findByText('Someone else')
    await settle()
    net.clear()
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await waitFor(() => expect(allLines()).toHaveLength(1))
    await screen.findByText('Someone else')
    await settle()
    fireEvent.click(screen.getByRole('button', { name: 'First' }))
    await waitFor(() => expect(allLines()).toHaveLength(2))
    await screen.findByText('Someone else')
    await settle()
    expect(allLines()).toEqual([
      'GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc&limit=10&offset=30',
      'GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc&limit=10&offset=0'
    ])
    expect(net.writes()).toEqual([])
  })

  it('opens a conversation from any cell of its row with the router', async () => {
    await openAll()
    net.clear()
    fireEvent.click(screen.getByText('x@example.invalid'))
    await screen.findByTestId('screen-configure')
    await settle()
    expect(window.location.pathname).toBe('/m/convX')
    expect(net.lines()).toEqual(['GET /api/v3/conversations?conversation_id=convX'])
  })

  it('back on My Conversations reads nothing more and shows the owned rows', async () => {
    await openAll()
    net.clear()
    fireEvent.click(screen.getByText('My Conversations'))
    await screen.findByText('First made-up topic')
    await settle()
    expect(net.requests).toEqual([])
    expect(screen.getByText('3 participants')).toBeInTheDocument()
    expect(screen.queryByText('Someone else')).not.toBeInTheDocument()
  })
})

// The list alone, so that it can be mounted while the sign-in library is still
// loading (the application shows a spinner instead until its loading timeout).
describe('while the sign-in library is still loading', () => {
  it('a sign-in ready event reads nothing, and the list is read once loading ends', async () => {
    mockAuth.isLoading = true
    net = recordRequests({ respond: answers() })
    const store = configureStore({ reducer: rootReducer })
    const tree = () => (
      <ThemeUIProvider theme={theme}>
        <Provider store={store}>
          <BrowserRouter>
            <Conversations />
          </BrowserRouter>
        </Provider>
      </ThemeUIProvider>
    )
    const { rerender } = render(tree())
    await settle()
    act(() => {
      window.dispatchEvent(new Event('polisAuthReady'))
    })
    await settle()
    expect(net.requests).toEqual([])
    mockAuth.isLoading = false
    rerender(tree())
    await waitFor(() => expect(net.lines()).toEqual([LIST_READ]))
    await settle()
    expect(net.lines()).toEqual([LIST_READ])
  })
})
