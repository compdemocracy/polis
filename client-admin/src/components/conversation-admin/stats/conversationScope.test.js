import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { MemoryRouter, Routes, Route } from 'react-router'
import { act, render, screen } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import rootReducer from '../../../reducers'
import {
  RECEIVE_CONVERSATION_DATA,
  REQUEST_CONVERSATION_DATA,
  populateConversationStatsStore
} from '../../../actions'
import PolisNet from '../../../util/net'
import { ConversationDataProvider } from '../../../util/conversation_data'
import ConversationStats from './index'
import theme from '../../../theme'

jest.mock('./NumberCards', () => {
  return function MockNumberCards({ data }) {
    return <div data-testid="number-cards">{JSON.stringify(data)}</div>
  }
})
jest.mock('./Voters', () => {
  return function MockVoters() {
    return <div data-testid="voters-chart" />
  }
})
jest.mock('./Commenters', () => {
  return function MockCommenters() {
    return <div data-testid="commenters-chart" />
  }
})

jest.mock('../../../util/net', () => ({
  __esModule: true,
  default: { polisGet: jest.fn() }
}))

jest.mock('react-oidc-context', () => ({
  useAuth: () => ({ isLoading: false, isAuthenticated: true })
}))

const totalsA = {
  firstCommentTimes: [1, 2],
  firstVoteTimes: [1, 2, 3],
  participant_count: 41,
  vote_count: 4141,
  comment_count: 414
}

let gets
const held = () => {
  let resolve
  const promise = new Promise((r) => {
    resolve = r
  })
  return { promise, resolve }
}

beforeEach(() => {
  jest.clearAllMocks()
  gets = {}
  PolisNet.polisGet.mockImplementation((url) => {
    const id = new URLSearchParams(url.split('?')[1]).get('conversation_id')
    return gets[id]()
  })
})

const openAsModerator = (store, conversation_id) => {
  store.dispatch({ type: REQUEST_CONVERSATION_DATA, data: { conversation_id } })
  store.dispatch({ type: RECEIVE_CONVERSATION_DATA, data: { conversation_id, is_mod: true } })
}

const renderMonitor = (store, conversation_id) =>
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <ConversationDataProvider>
          <MemoryRouter initialEntries={[`/m/${conversation_id}/stats`]}>
            <Routes>
              <Route path="/m/:conversation_id/stats" element={<ConversationStats />} />
            </Routes>
          </MemoryRouter>
        </ConversationDataProvider>
      </Provider>
    </ThemeUIProvider>
  )

describe('Monitor totals belong to the selected conversation', () => {
  it("does not show A's totals under B while B's totals are loading", async () => {
    const store = configureStore({ reducer: rootReducer })
    gets.convA = () => Promise.resolve(totalsA)
    await store.dispatch(populateConversationStatsStore('convA'))

    openAsModerator(store, 'convB')
    gets.convB = () => held().promise
    await act(async () => {
      renderMonitor(store, 'convB')
    })
    expect(PolisNet.polisGet).toHaveBeenLastCalledWith(
      '/api/v3/conversationStats?conversation_id=convB'
    )
    expect(screen.queryByTestId('number-cards')).not.toBeInTheDocument()
    expect(screen.getByText('Loading...')).toBeInTheDocument()
  })

  it("ignores A's totals when they arrive after B was opened", async () => {
    const store = configureStore({ reducer: rootReducer })
    const lateA = held()
    gets.convA = () => lateA.promise
    const loadingA = store.dispatch(populateConversationStatsStore('convA'))

    openAsModerator(store, 'convB')
    gets.convB = () => held().promise
    await act(async () => {
      renderMonitor(store, 'convB')
    })
    await act(async () => {
      lateA.resolve(totalsA)
      await loadingA
    })
    expect(screen.queryByTestId('number-cards')).not.toBeInTheDocument()
    expect(screen.getByText('Loading...')).toBeInTheDocument()
  })
})
