// Moderate's requests, read at the transport. Every decision sends exactly the
// PUT /api/v3/comments edge's actions send (the whole row it was given, with
// edge's changes: accept sets active and the accepted mod, reject the rejected
// mod, metadata replaces is_meta with the box's checked value), followed by
// edge's refresh of all three queues. The expected values come from
// actions/index.js (populateAllCommentStores, putCommentAccepted,
// putCommentRejected, putCommentCommentIsMetaChange) and
// comment-moderation/index.js (page arithmetic and polling).
import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { MemoryRouter, Routes, Route } from 'react-router'

import { mockAuth } from '../../../test-utils'
import { recordRequests, reply, deferred } from '../../../test-request-recorder'
import { setOidcTokenGetter } from '../../../util/net'
import rootReducer from '../../../reducers'
import CommentModeration from './index'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const TOKEN = 'Bearer made-up-access-token'

// A row as the moderation list returns it (made-up values).
const row = (tid, over = {}) => ({
  txt: `Made-up comment ${tid}`,
  tid,
  created: '1700000000000',
  quote_src_url: null,
  is_seed: false,
  is_meta: false,
  lang: 'en',
  pid: 7,
  velocity: 1,
  mod: 0,
  active: true,
  agree_count: 0,
  disagree_count: 0,
  pass_count: 0,
  count: 0,
  conversation_id: 'convA',
  ...over
})

const page = (comments, pagination) => ({
  comments,
  pagination: pagination || { limit: 50, offset: 0, total: comments.length, hasMore: false }
})

const readsAt = (limit, offset, conversation = 'convA') =>
  [0, 1, -1].map(
    (mod) =>
      `GET /api/v3/comments?moderation=true&include_voting_patterns=false&mod=${mod}&conversation_id=${conversation}&limit=${limit}&offset=${offset}`
  )

let net
let queues
// When set, the PUT's reply (for holding it); otherwise an empty 200.
let putReply

const respond = (request) => {
  if (request.method === 'GET' && request.path === '/api/v3/comments') {
    const mod = new URLSearchParams(request.query).get('mod')
    const q = queues[mod]
    return typeof q === 'function' ? q(request) : q
  }
  if (request.method === 'PUT' && request.path === '/api/v3/comments') {
    return putReply ? putReply(request) : {}
  }
  // Anything else is not the server's moderation route: refused, so that a
  // request to another target cannot be followed by the refresh.
  return reply(404)
}

// The store as the shipped build makes it: the production build of Redux
// Toolkit adds no mutation or serializability checks, and edge's decision
// thunks change the row they are given.
const makeStore = () =>
  configureStore({
    reducer: rootReducer,
    middleware: (getDefaultMiddleware) =>
      getDefaultMiddleware({ immutableCheck: false, serializableCheck: false })
  })

const renderAt = (route) =>
  render(
    <Provider store={makeStore()}>
      <MemoryRouter initialEntries={[route]}>
        <Routes>
          <Route
            path="/m/:conversation_id/*"
            element={
              <Routes>
                <Route path="comments/*" element={<CommentModeration />} />
              </Routes>
            }
          />
        </Routes>
      </MemoryRouter>
    </Provider>
  )

const settle = async () => {
  for (let i = 0; i < 4; i++) {
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
  }
}

const rowOf = (text) => screen.getByText(text).closest('[data-testid="pending-comment"]')

beforeEach(() => {
  mockAuth.isAuthenticated = true
  mockAuth.isLoading = false
  queues = { 0: page([]), 1: page([]), '-1': page([]) }
  putReply = null
  net = recordRequests({ respond: (r) => respond(r) })
})

afterEach(() => {
  net.restore()
})

describe('Moderate: reads', () => {
  it('a load reads the three queues once each, page size 50 at offset 0, signed in', async () => {
    renderAt('/m/convA/comments')
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 0))
    expect(net.requests.every((r) => r.auth === TOKEN)).toBe(true)
  })

  it('nothing is read while the reader is not signed in', async () => {
    mockAuth.isAuthenticated = false
    renderAt('/m/convA/comments')
    await settle()
    expect(net.lines()).toEqual([])
  })

  it('changing queue by its link sends nothing', async () => {
    queues[0] = page([row(1)])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(screen.getByTestId('filter-approved'))
    await settle()
    fireEvent.click(screen.getByTestId('filter-rejected'))
    await settle()
    fireEvent.click(screen.getByTestId('mod-queue'))
    await settle()
    expect(net.lines()).toEqual([])
  })

  it('the links show the totals as before', async () => {
    queues[0] = page([row(1), row(2)], { limit: 50, offset: 0, total: 120, hasMore: true })
    queues[1] = [row(3)]
    queues['-1'] = page([])
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.getByTestId('mod-queue')).toHaveTextContent('Unmoderated 120')
    expect(screen.getByTestId('filter-approved')).toHaveTextContent('Accepted 1')
    expect(screen.getByTestId('filter-rejected')).toHaveTextContent('Rejected 0')
  })
})

describe('Moderate: PUT /api/v3/comments', () => {
  // The exact request a decision sends: PUT /api/v3/comments with no query and
  // the sign-in token, the clicked row serialized whole (its key order kept)
  // with the decision's changes.
  const decision = (sent) => ({
    method: 'PUT',
    path: '/api/v3/comments',
    query: '',
    url: '/api/v3/comments',
    body: JSON.parse(JSON.stringify(sent)),
    rawBody: JSON.stringify(sent),
    auth: TOKEN
  })
  const PUT = 'PUT /api/v3/comments'

  // Every request since the last clear, in order: the decisions exactly, the
  // whole sequence of lines (so the count and the refresh reads), every request
  // signed in, and every read without a body.
  const expectSent = (decisions, lines) => {
    expect(net.writes()).toEqual(decisions.map(decision))
    expect(net.lines()).toEqual(lines)
    expect(net.requests.every((r) => r.auth === TOKEN)).toBe(true)
    expect(net.requests.filter((r) => r.method === 'GET').every((r) => r.rawBody === null)).toBe(
      true
    )
  }

  it('Unmoderated, accept: the whole row with active true and mod 1, then the three reads at offset 0', async () => {
    const r = row(1, { active: false })
    queues[0] = page([r, row(2)])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 1')).getByText('accept'))
    await settle()
    expectSent([{ ...r, active: true, mod: 1 }], [PUT, ...readsAt(50, 0)])
    expect(Object.keys(net.writes()[0].body)).toEqual(Object.keys(r))
  })

  it('Unmoderated, reject: the whole row with mod -1, active as it was', async () => {
    const r = row(1, { active: false })
    queues[0] = page([r])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 1')).getByText('reject'))
    await settle()
    expectSent([{ ...r, mod: -1 }], [PUT, ...readsAt(50, 0)])
  })

  it('Unmoderated, metadata: the whole row with is_meta the box now has, both ways', async () => {
    const off = row(1)
    const on = row(2, { is_meta: true })
    queues[0] = page([off, on])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 1')).getByRole('checkbox'))
    await settle()
    fireEvent.click(within(rowOf('Made-up comment 2')).getByRole('checkbox'))
    await settle()
    expectSent(
      [
        { ...off, is_meta: true },
        { ...on, is_meta: false }
      ],
      [PUT, ...readsAt(50, 0), PUT, ...readsAt(50, 0)]
    )
  })

  it('Accepted: reject and metadata only; reject sends mod -1 (a reversal)', async () => {
    const r = row(5, { mod: 1 })
    queues[1] = page([r])
    renderAt('/m/convA/comments/accepted')
    await settle()
    net.clear()
    const el = rowOf('Made-up comment 5')
    expect(within(el).queryByText('accept')).not.toBeInTheDocument()
    fireEvent.click(within(el).getByText('reject'))
    await settle()
    expectSent([{ ...r, mod: -1 }], [PUT, ...readsAt(50, 0)])
  })

  it('Accepted: metadata on the only row sends is_meta true, once', async () => {
    const r = row(5, { mod: 1 })
    queues[1] = page([r])
    renderAt('/m/convA/comments/accepted')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 5')).getByRole('checkbox'))
    await settle()
    expectSent([{ ...r, is_meta: true }], [PUT, ...readsAt(50, 0)])
  })

  it('Accepted: metadata sends is_meta, both ways', async () => {
    const off = row(5, { mod: 1 })
    const on = row(6, { mod: 1, is_meta: true })
    queues[1] = page([off, on])
    renderAt('/m/convA/comments/accepted')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 5')).getByRole('checkbox'))
    await settle()
    fireEvent.click(within(rowOf('Made-up comment 6')).getByRole('checkbox'))
    await settle()
    expectSent(
      [
        { ...off, is_meta: true },
        { ...on, is_meta: false }
      ],
      [PUT, ...readsAt(50, 0), PUT, ...readsAt(50, 0)]
    )
  })

  it('Rejected: accept and metadata only; accept sends active true and mod 1 (a reversal)', async () => {
    const r = row(6, { mod: -1, active: false })
    queues['-1'] = page([r])
    renderAt('/m/convA/comments/rejected')
    await settle()
    net.clear()
    const el = rowOf('Made-up comment 6')
    expect(within(el).queryByText('reject')).not.toBeInTheDocument()
    fireEvent.click(within(el).getByText('accept'))
    await settle()
    expectSent([{ ...r, active: true, mod: 1 }], [PUT, ...readsAt(50, 0)])
    // The refreshed row is the server's again, so metadata carries none of the
    // accept's changes.
    fireEvent.click(within(rowOf('Made-up comment 6')).getByRole('checkbox'))
    await settle()
    expectSent(
      [
        { ...r, active: true, mod: 1 },
        { ...r, is_meta: true }
      ],
      [PUT, ...readsAt(50, 0), PUT, ...readsAt(50, 0)]
    )
  })

  it('Rejected: metadata sends is_meta, both ways', async () => {
    const off = row(6, { mod: -1, active: false })
    const on = row(7, { mod: -1, is_meta: true })
    queues['-1'] = page([off, on])
    renderAt('/m/convA/comments/rejected')
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 6')).getByRole('checkbox'))
    await settle()
    fireEvent.click(within(rowOf('Made-up comment 7')).getByRole('checkbox'))
    await settle()
    expectSent(
      [
        { ...off, is_meta: true },
        { ...on, is_meta: false }
      ],
      [PUT, ...readsAt(50, 0), PUT, ...readsAt(50, 0)]
    )
  })

  it('the refresh goes to the conversation on the row, at offset 0, from a later page', async () => {
    const r = row(1, { conversation_id: 'convB' })
    queues[0] = (request) =>
      new URLSearchParams(request.query).get('offset') === '50'
        ? page([r], { limit: 50, offset: 50, total: 51, hasMore: false })
        : page([row(9)], { limit: 50, offset: 0, total: 51, hasMore: true })
    renderAt('/m/convA/comments')
    await settle()
    fireEvent.click(screen.getAllByText('Next')[0])
    await settle()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 1')).getByText('accept'))
    await settle()
    expectSent([{ ...r, active: true, mod: 1 }], [PUT, ...readsAt(50, 0, 'convB')])
  })

  it('a list without pagination shows its first 100 comments; the 100th sends, the 101st is not shown', async () => {
    const rows = Array.from({ length: 101 }, (_, i) => row(i + 1))
    queues[0] = rows
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.getAllByText('accept')).toHaveLength(100)
    expect(screen.queryByText('Made-up comment 101')).not.toBeInTheDocument()
    net.clear()
    fireEvent.click(within(rowOf('Made-up comment 100')).getByText('accept'))
    await settle()
    expectSent([{ ...rows[99], active: true, mod: 1 }], [PUT, ...readsAt(50, 0)])
  })

  it('metadata clicked twice before the first PUT is answered: both PUTs carry the box value, true', async () => {
    const r = row(1)
    queues[0] = page([r])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    const held = deferred()
    putReply = () => held.promise.then(() => ({}))
    const box = within(rowOf('Made-up comment 1')).getByRole('checkbox')
    fireEvent.click(box)
    await settle()
    // The box shows the row as last read until the refresh, so the second click
    // checks it again, while the row object already carries the first change.
    expect(box).not.toBeChecked()
    fireEvent.click(box)
    await settle()
    held.resolve()
    await settle()
    expectSent(
      [
        { ...r, is_meta: true },
        { ...r, is_meta: true }
      ],
      [PUT, PUT, ...readsAt(50, 0), ...readsAt(50, 0)]
    )
  })

  it('a double activation sends two identical PUTs and two refreshes', async () => {
    const r = row(1)
    queues[0] = page([r])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    const button = within(rowOf('Made-up comment 1')).getByText('accept')
    fireEvent.click(button)
    fireEvent.click(button)
    await settle()
    const expected = { ...r, active: true, mod: 1 }
    expectSent([expected, expected], [PUT, PUT, ...readsAt(50, 0), ...readsAt(50, 0)])
  })

  it('two decisions on one row while the sign-in token is held: each serializes the shared row in turn', async () => {
    const r = row(1, { active: false })
    queues[0] = page([r])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    const held = deferred()
    setOidcTokenGetter(() => held.promise)
    const el = rowOf('Made-up comment 1')
    fireEvent.click(within(el).getByText('accept'))
    fireEvent.click(within(el).getByText('reject'))
    await settle()
    expect(net.lines()).toEqual([])
    held.resolve('made-up-access-token')
    await settle()
    // Accept sets active on the row at the click; each PUT then assigns its mod
    // to the same row just before it is serialized.
    expectSent(
      [
        { ...r, active: true, mod: 1 },
        { ...r, active: true, mod: -1 }
      ],
      [PUT, PUT, ...readsAt(50, 0), ...readsAt(50, 0)]
    )
  })

  it('reject then metadata on one row while the token is held: the second carries the first change', async () => {
    const r = row(1)
    queues[0] = page([r])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    const held = deferred()
    setOidcTokenGetter(() => held.promise)
    const el = rowOf('Made-up comment 1')
    fireEvent.click(within(el).getByText('reject'))
    fireEvent.click(within(el).getByRole('checkbox'))
    await settle()
    expect(net.lines()).toEqual([])
    held.resolve('made-up-access-token')
    await settle()
    expectSent(
      [
        { ...r, mod: -1 },
        { ...r, mod: -1, is_meta: true }
      ],
      [PUT, PUT, ...readsAt(50, 0), ...readsAt(50, 0)]
    )
  })
})

describe('Moderate: what does not write', () => {
  it('the metadata link, the space beside it, the row and the comment text send nothing', async () => {
    queues[0] = page([row(1)])
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    const el = rowOf('Made-up comment 1')
    const link = within(el).getByText('metadata')
    expect(link.tagName).toBe('A')
    expect(link).toHaveAttribute('href', 'https://compdemocracy.org/metadata')
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).not.toHaveAttribute('rel')
    // The link comes before the box, and neither contains the other.
    const box = within(el).getByRole('checkbox')
    expect(link.compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(link.contains(box)).toBe(false)
    expect(box.closest('label')).toBeNull()
    fireEvent.click(link)
    fireEvent.click(link.parentElement)
    fireEvent.click(el)
    fireEvent.click(within(el).getByText('Made-up comment 1'))
    await settle()
    expect(net.lines()).toEqual([])
    expect(box).not.toBeChecked()
  })

  it('rows are keyed by position: the first row keeps its buttons when the list moves up', async () => {
    let served = [row(1), row(2), row(3)]
    queues[0] = () => page(served)
    renderAt('/m/convA/comments')
    await settle()
    const first = screen.getAllByText('accept')[0]
    served = [row(2), row(3)]
    fireEvent.click(first)
    await settle()
    expect(screen.queryByText('Made-up comment 1')).not.toBeInTheDocument()
    expect(screen.getAllByText('accept')[0]).toBe(first)
    expect(rowOf('Made-up comment 2')).toContainElement(first)
  })
})

describe('Moderate: the pager', () => {
  it('a single page shows its range and disabled buttons, above and below the list', async () => {
    queues[0] = page([row(1), row(2), row(3)])
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.getAllByText('Showing 1-3 of 3 items')).toHaveLength(2)
    expect(screen.getAllByText('Page 1 of 1')).toHaveLength(2)
    for (const name of ['First', 'Previous', 'Next', 'Last']) {
      screen.getAllByText(name).forEach((b) => expect(b).toBeDisabled())
    }
  })

  it('no pager for a list without pagination or with a total of 0', async () => {
    queues[0] = [row(1)]
    queues[1] = page([])
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.queryByText(/^Showing/)).not.toBeInTheDocument()
    fireEvent.click(screen.getByTestId('filter-approved'))
    await settle()
    expect(screen.queryByText(/^Showing/)).not.toBeInTheDocument()
  })

  it('Next, Last, Previous and First read all three queues at the page they reach', async () => {
    queues[0] = (request) => {
      const offset = Number(new URLSearchParams(request.query).get('offset'))
      return page([row(100 + offset)], {
        limit: 50,
        offset,
        total: 120,
        hasMore: offset + 50 < 120
      })
    }
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.getAllByText('Showing 1-50 of 120 items')).toHaveLength(2)
    net.clear()
    fireEvent.click(screen.getAllByText('Next')[0])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 50))
    net.clear()
    fireEvent.click(screen.getAllByText('Last')[1])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 100))
    expect(screen.getAllByText('Showing 101-120 of 120 items')).toHaveLength(2)
    net.clear()
    fireEvent.click(screen.getAllByText('Previous')[0])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 50))
    net.clear()
    fireEvent.click(screen.getAllByText('First')[0])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 0))
  })

  it('while a page of the unmoderated queue is being read its pager is disabled: further clicks send nothing', async () => {
    const held = deferred()
    queues[0] = (request) => {
      const offset = Number(new URLSearchParams(request.query).get('offset'))
      const answer = page([row(100 + offset)], {
        limit: 50,
        offset,
        total: 120,
        hasMore: offset + 50 < 120
      })
      return offset === 50 ? held.promise.then(() => answer) : answer
    }
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(screen.getAllByText('Next')[0])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 50))
    for (const name of ['First', 'Previous', 'Next', 'Last']) {
      screen.getAllByText(name).forEach((b) => expect(b).toBeDisabled())
    }
    fireEvent.click(screen.getAllByText('Next')[0])
    fireEvent.click(screen.getAllByText('Last')[1])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 50))
    held.resolve()
    await settle()
    expect(screen.getAllByText('Showing 51-100 of 120 items')).toHaveLength(2)
    expect(net.lines()).toEqual(readsAt(50, 50))
  })

  it('the page is computed from the returned limit and requested at size 50', async () => {
    queues[0] = page([row(1)], { limit: 1, offset: 0, total: 3, hasMore: true })
    renderAt('/m/convA/comments')
    await settle()
    net.clear()
    fireEvent.click(screen.getAllByText('Next')[0])
    await settle()
    expect(net.lines()).toEqual(readsAt(50, 50))
  })

  it('an offset past the total still shows the computed range and page', async () => {
    queues[0] = page([], { limit: 50, offset: 100, total: 20, hasMore: false })
    renderAt('/m/convA/comments')
    await settle()
    expect(screen.getAllByText('Showing 101-20 of 20 items')).toHaveLength(2)
    expect(screen.getAllByText('Page 3 of 1')).toHaveLength(2)
  })
})

describe('Moderate: polling', () => {
  beforeEach(() => {
    jest.useFakeTimers({ doNotFake: ['queueMicrotask', 'nextTick', 'setImmediate'] })
  })
  afterEach(() => {
    jest.clearAllTimers()
    jest.useRealTimers()
  })

  const flush = async () => {
    for (let i = 0; i < 30; i++) {
      await act(async () => {
        await Promise.resolve()
      })
    }
  }

  it('every 60000 ms the three queues are read at the page the effect began with', async () => {
    queues[0] = (request) => {
      const offset = Number(new URLSearchParams(request.query).get('offset'))
      return page([row(100 + offset)], {
        limit: 50,
        offset,
        total: 120,
        hasMore: offset + 50 < 120
      })
    }
    renderAt('/m/convA/comments')
    await flush()
    expect(net.lines()).toEqual(readsAt(50, 0))
    net.clear()
    fireEvent.click(screen.getAllByText('Next')[0])
    await flush()
    expect(net.lines()).toEqual(readsAt(50, 50))
    net.clear()
    await act(async () => {
      jest.advanceTimersByTime(59999)
    })
    await flush()
    expect(net.lines()).toEqual([])
    await act(async () => {
      jest.advanceTimersByTime(1)
    })
    await flush()
    expect(net.lines()).toEqual(readsAt(50, 0))
  })
})
