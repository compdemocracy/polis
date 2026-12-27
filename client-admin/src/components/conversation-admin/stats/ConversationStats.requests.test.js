// Monitor's requests and output, read at the transport: the totals are read
// once when the frame's data says the reader moderates this conversation, then
// every 10000 ms, and never written; the numbers and the charts are drawn from
// what is returned, as on edge (stats/index.js, NumberCards.js, Voters.js,
// Commenters.js; populateConversationStatsStore in actions/index.js).
import { act, render, screen } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { MemoryRouter, Routes, Route } from 'react-router'

import { mockAuth } from '../../../test-utils'
import { recordRequests } from '../../../test-request-recorder'
import { ConversationDataProvider } from '../../../util/conversation_data'
import rootReducer from '../../../reducers'
import ConversationStats from './index'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const READ = 'GET /api/v3/conversationStats?conversation_id=convA'

let net
let stats

const renderStats = (conversationData = { conversation_id: 'convA', is_mod: true }) =>
  render(
    <Provider
      store={configureStore({
        reducer: rootReducer,
        preloadedState: {
          ...rootReducer(undefined, { type: '@@init' }),
          conversationData: { loading: false, error: null, ...conversationData }
        }
      })}>
      <MemoryRouter initialEntries={['/m/convA/stats']}>
        <ConversationDataProvider>
          <Routes>
            <Route path="/m/:conversation_id/stats" element={<ConversationStats />} />
          </Routes>
        </ConversationDataProvider>
      </MemoryRouter>
    </Provider>
  )

const flush = async () => {
  for (let i = 0; i < 30; i++) {
    await act(async () => {
      await Promise.resolve()
    })
  }
}

const card = (label) => screen.getByText(label).parentElement
// The third total (votes per voter; its label is a reviewed change of edge's words).
const averageCard = () => card('participants voted').parentElement.children[2]
// Victory keeps one hidden measuring svg in the document body; the charts are in the page.
const charts = (view) => view.container.querySelectorAll('svg[role="img"]')

beforeEach(() => {
  jest.useFakeTimers({ doNotFake: ['queueMicrotask', 'nextTick', 'setImmediate'] })
  mockAuth.isAuthenticated = true
  mockAuth.isLoading = false
  stats = {
    firstVoteTimes: [1700000000000, 1700000100000, 1700000200000],
    voteTimes: [1700000000000, 1700000050000, 1700000100000, 1700000150000, 1700000200000],
    firstCommentTimes: [1700000000000, 1700000300000],
    commentTimes: [1700000000000, 1700000300000, 1700000400000]
  }
  net = recordRequests({ respond: () => stats })
})

afterEach(() => {
  net.restore()
  jest.clearAllTimers()
  jest.useRealTimers()
})

describe('Monitor: reads', () => {
  it('one read on entry, signed in, then one every 10000 ms, and no write', async () => {
    const { unmount } = renderStats()
    await flush()
    expect(net.lines()).toEqual([READ])
    expect(net.requests[0].auth).toBe('Bearer made-up-access-token')
    await act(async () => {
      jest.advanceTimersByTime(9999)
    })
    await flush()
    expect(net.lines()).toEqual([READ])
    await act(async () => {
      jest.advanceTimersByTime(1)
    })
    await flush()
    expect(net.lines()).toEqual([READ, READ])
    await act(async () => {
      jest.advanceTimersByTime(20000)
    })
    await flush()
    expect(net.lines()).toEqual([READ, READ, READ, READ])
    unmount()
    await act(async () => {
      jest.advanceTimersByTime(30000)
    })
    expect(net.lines()).toHaveLength(4)
    expect(net.writes()).toEqual([])
  })

  it('no read when the frame data is for another conversation, or the reader does not moderate', async () => {
    renderStats({ conversation_id: 'convB', is_mod: true })
    renderStats({ conversation_id: 'convA', is_mod: false })
    await flush()
    await act(async () => {
      jest.advanceTimersByTime(30000)
    })
    expect(net.lines()).toEqual([])
  })
})

describe('Monitor: output', () => {
  it('Loading... and no heading until both time lists arrive', async () => {
    stats = { firstVoteTimes: [1], voteTimes: [1] }
    renderStats()
    await flush()
    expect(screen.getByText('Loading...')).toBeInTheDocument()
    expect(screen.queryByText('Monitor')).not.toBeInTheDocument()
  })

  it('the five totals are the lengths of the lists, raw, with the reviewed labels', async () => {
    renderStats()
    await flush()
    expect(screen.getByText('Monitor')).toBeInTheDocument()
    expect(card('participants voted')).toHaveTextContent('3')
    expect(card('votes cast')).toHaveTextContent('5')
    expect(card('votes per voter')).toHaveTextContent('1.67')
    expect(card('participants who commented')).toHaveTextContent('2')
    expect(card('comments submitted')).toHaveTextContent('3')
    // Each total is drawn before its label in the page, as on edge.
    expect(card('votes cast').textContent).toBe('5 votes cast ')
  })

  it('large totals are not formatted; votes with no voters give Infinity, no votes give 0', async () => {
    stats = {
      firstVoteTimes: [],
      voteTimes: [1, 2],
      firstCommentTimes: [],
      commentTimes: Array.from({ length: 1234 }, (_, i) => i)
    }
    renderStats()
    await flush()
    expect(averageCard()).toHaveTextContent('Infinity')
    expect(card('comments submitted')).toHaveTextContent('1234')
    expect(card('comments submitted')).not.toHaveTextContent('1,234')
    stats = { firstVoteTimes: [], voteTimes: [], firstCommentTimes: [], commentTimes: [] }
    await act(async () => {
      jest.advanceTimersByTime(10000)
    })
    await flush()
    expect(averageCard().textContent).toMatch(/^0 /)
  })

  it("a chart for each list of more than one, under edge's headings", async () => {
    const view = renderStats()
    await flush()
    expect(
      screen.getByRole('heading', { level: 6, name: 'Voters over time, by time of first vote' })
    ).toBeInTheDocument()
    expect(
      screen.getByRole('heading', {
        level: 6,
        name: 'Commenters over time, by time of first comment'
      })
    ).toBeInTheDocument()
    expect(charts(view)).toHaveLength(2)
    expect(screen.queryByText(/^Voters$/)).not.toBeInTheDocument()
    expect(screen.queryByText(/^Commenters$/)).not.toBeInTheDocument()
    expect(document.querySelector('details, table')).toBeNull()
  })

  it('no chart for a list of one', async () => {
    stats = { firstVoteTimes: [1], voteTimes: [1], firstCommentTimes: [1], commentTimes: [1] }
    const view = renderStats()
    await flush()
    expect(screen.getByText('Monitor')).toBeInTheDocument()
    expect(screen.queryByRole('heading', { level: 6 })).not.toBeInTheDocument()
    expect(charts(view)).toHaveLength(0)
  })
})
