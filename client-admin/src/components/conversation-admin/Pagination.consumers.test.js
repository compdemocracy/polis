// The pager under each list that mounts it: Moderate (in the moderation
// requests test beside the queue components), All Conversations, Invite Codes,
// and Participants (XIDs in use, XIDs allowed). Each Next sends the read the
// list's own handler sends for the page the pager computes, as on edge; the
// pager itself writes nothing.
import { act, fireEvent, render, screen } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { MemoryRouter, Routes, Route } from 'react-router'

import { mockAuth } from '../../test-utils'
import { recordRequests } from '../../test-request-recorder'
import { ConversationDataProvider } from '../../util/conversation_data'
import rootReducer from '../../reducers'
import Conversations from '../conversations-and-account/Conversations'
import InviteCodes from './InviteCodes'
import ParticipantManagement from './ParticipantManagement'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const PAGE = (offset) => ({ limit: 50, offset, total: 120, hasMore: offset + 50 < 120 })
const offsetOf = (request) => Number(new URLSearchParams(request.query).get('offset') || 0)

let net

const settle = async () => {
  for (let i = 0; i < 4; i++) {
    await act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
  }
}

const renderWith = (
  element,
  { route = '/m/convA/x', path = '/m/:conversation_id/x', state } = {}
) =>
  render(
    <Provider store={configureStore({ reducer: rootReducer, preloadedState: state })}>
      <MemoryRouter initialEntries={[route]}>
        <ConversationDataProvider>
          <Routes>
            <Route path={path} element={element} />
          </Routes>
        </ConversationDataProvider>
      </MemoryRouter>
    </Provider>
  )

const baseState = (conversationData) => ({
  ...rootReducer(undefined, { type: '@@init' }),
  conversationData: { loading: false, error: null, ...conversationData }
})

const reads = (prefix) => net.lines().filter((l) => l.startsWith(`GET ${prefix}`))

beforeEach(() => {
  mockAuth.isAuthenticated = true
  mockAuth.isLoading = false
})

afterEach(() => {
  net.restore()
})

describe('Pagination under All Conversations', () => {
  const originalUids = process.env.ADMIN_UIDS
  beforeEach(() => {
    process.env.ADMIN_UIDS = JSON.stringify([4242])
  })
  afterEach(() => {
    process.env.ADMIN_UIDS = originalUids
  })

  it('Next reads all_conversations with the next offset and no write', async () => {
    net = recordRequests({
      respond: (r) =>
        r.path === '/api/v3/all_conversations'
          ? { conversations: [], pagination: PAGE(offsetOf(r)) }
          : r.path === '/api/v3/conversations'
            ? []
            : {}
    })
    const state = {
      ...baseState({ conversation_id: 'convA' }),
      user: { user: { uid: 4242 }, loading: false, error: null }
    }
    renderWith(<Conversations />, { route: '/', path: '/', state })
    await settle()
    // The view switch (a span), not the page heading of the same words.
    fireEvent.click(screen.getAllByText('All Conversations').find((el) => el.tagName === 'SPAN'))
    await settle()
    expect(reads('/api/v3/all_conversations')).toEqual([
      'GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc'
    ])
    expect(screen.getByText('Showing 1-50 of 120 items')).toBeInTheDocument()
    net.clear()
    fireEvent.click(screen.getByText('Next'))
    await settle()
    expect(net.lines()).toEqual([
      'GET /api/v3/all_conversations?sort_by=updated&sort_dir=desc&limit=50&offset=50'
    ])
    expect(net.writes()).toEqual([])
  })
})

describe('Pagination under Invite Codes', () => {
  it('Next reads the invites at the next offset', async () => {
    net = recordRequests({
      respond: (r) =>
        r.path === '/api/v3/treevite/invites'
          ? {
              invites: [
                { id: 1, invite_code: 'made-up-code', wave: 1, status: 0, invite_used_at: null }
              ],
              pagination: PAGE(offsetOf(r))
            }
          : r.path === '/api/v3/treevite/waves'
            ? []
            : {}
    })
    renderWith(<InviteCodes />, {
      state: baseState({ conversation_id: 'convA', treevite_enabled: true })
    })
    await settle()
    expect(screen.getByText('Showing 1-50 of 120 items')).toBeInTheDocument()
    net.clear()
    fireEvent.click(screen.getByText('Next'))
    await settle()
    expect(net.lines()).toEqual([
      'GET /api/v3/treevite/invites?conversation_id=convA&limit=50&offset=50'
    ])
    net.clear()
    fireEvent.click(screen.getByText('Last'))
    await settle()
    expect(net.lines()).toEqual([
      'GET /api/v3/treevite/invites?conversation_id=convA&limit=50&offset=100'
    ])
    expect(net.writes()).toEqual([])
  })
})

describe('Pagination under Participants', () => {
  const respond = (r) =>
    r.path === '/api/v3/xids'
      ? { xids: [{ pid: 3, xid: 'made-up-xid', vote_count: 0 }], pagination: PAGE(offsetOf(r)) }
      : r.path === '/api/v3/xidAllowList'
        ? { xids: [{ pid: null, xid: 'made-up-allowed' }], pagination: PAGE(offsetOf(r)) }
        : {}

  it('XIDs in use: Next reads the next page', async () => {
    net = recordRequests({ respond })
    renderWith(<ParticipantManagement />, {
      state: baseState({ conversation_id: 'convA', use_xid_whitelist: false, xid_required: false })
    })
    await settle()
    expect(reads('/api/v3/xids')).toEqual([
      'GET /api/v3/xids?conversation_id=convA&limit=50&offset=0'
    ])
    expect(screen.getByText('Showing 1-50 of 120 items')).toBeInTheDocument()
    net.clear()
    fireEvent.click(screen.getByText('Next'))
    await settle()
    expect(net.lines()).toEqual(['GET /api/v3/xids?conversation_id=convA&limit=50&offset=50'])
    expect(net.writes()).toEqual([])
  })

  it('XIDs allowed: Next reads the next page of the allow list', async () => {
    net = recordRequests({ respond })
    renderWith(<ParticipantManagement />, {
      state: baseState({ conversation_id: 'convA', use_xid_whitelist: true, xid_required: false })
    })
    await settle()
    fireEvent.click(screen.getByText('XIDs Allowed'))
    await settle()
    expect(reads('/api/v3/xidAllowList')).toEqual([
      'GET /api/v3/xidAllowList?conversation_id=convA&limit=50&offset=0'
    ])
    net.clear()
    fireEvent.click(screen.getByText('Next'))
    await settle()
    expect(net.lines()).toEqual([
      'GET /api/v3/xidAllowList?conversation_id=convA&limit=50&offset=50'
    ])
    expect(net.writes()).toEqual([])
  })
})
