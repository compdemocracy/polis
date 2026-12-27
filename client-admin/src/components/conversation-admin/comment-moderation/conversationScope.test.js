import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { MemoryRouter, Routes, Route } from 'react-router'
import { act, render, screen } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import rootReducer from '../../../reducers'
import {
  REQUEST_CONVERSATION_DATA,
  changeCommentCommentIsMeta,
  changeCommentStatusToAccepted,
  changeCommentStatusToRejected,
  handleCreateConversationSubmit,
  populateAllCommentStores
} from '../../../actions'
import PolisNet from '../../../util/net'
import CommentModeration from './index'
import theme from '../../../theme'

jest.mock('../../../util/net', () => ({
  __esModule: true,
  default: {
    getAccessTokenSilentlySPA: jest.fn(),
    polisGet: jest.fn(),
    polisPost: jest.fn(),
    polisPut: jest.fn()
  }
}))

jest.mock('react-oidc-context', () => ({
  useAuth: () => ({ isLoading: false, isAuthenticated: true })
}))

const page = (total) => ({ limit: 50, offset: 0, total, hasMore: false })
const rowA = {
  tid: 7,
  txt: 'A comment awaiting moderation',
  conversation_id: 'convA',
  active: true,
  is_meta: false
}
const rowB = {
  tid: 3,
  txt: 'B comment awaiting moderation',
  conversation_id: 'convB',
  active: true,
  is_meta: false
}

// Each GET resolves from the handler for its conversation; PUTs resolve at once.
let gets
const held = () => {
  let resolve
  const promise = new Promise((r) => {
    resolve = r
  })
  return { promise, resolve }
}
const respond = (data) => ({ json: () => Promise.resolve(data) })

beforeEach(() => {
  jest.clearAllMocks()
  gets = {}
  PolisNet.getAccessTokenSilentlySPA.mockResolvedValue(null)
  global.fetch = jest.fn((url, { method }) => {
    if (method === 'PUT') return Promise.resolve(respond({}))
    const id = new URLSearchParams(url.split('?')[1]).get('conversation_id')
    return gets[id]()
  })
})

afterEach(() => {
  delete global.fetch
})

const openConversation = (store, conversation_id) =>
  store.dispatch({ type: REQUEST_CONVERSATION_DATA, data: { conversation_id } })

const renderModerate = (store, conversation_id) =>
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <MemoryRouter initialEntries={[`/m/${conversation_id}/comments`]}>
          <Routes>
            <Route path="/m/:conversation_id/comments/*" element={<CommentModeration />} />
          </Routes>
        </MemoryRouter>
      </Provider>
    </ThemeUIProvider>
  )

const puts = () => global.fetch.mock.calls.filter(([, init]) => init.method === 'PUT')

describe('moderation belongs to the selected conversation', () => {
  it("does not show A's rows under a newly created B while B's comments are loading", async () => {
    const store = configureStore({ reducer: rootReducer })
    openConversation(store, 'convA')
    gets.convA = () => Promise.resolve(respond({ comments: [rowA], pagination: page(1) }))
    await store.dispatch(populateAllCommentStores('convA'))
    expect(store.getState().mod_comments_unmoderated.unmoderated_comments).toEqual([rowA])

    // The owner returns to the list and creates B; the store survives the navigation.
    PolisNet.polisPost.mockResolvedValueOnce({ conversation_id: 'convB' })
    const navigate = jest.fn()
    await store.dispatch(handleCreateConversationSubmit(navigate, { topic: 'B' }))
    expect(navigate).toHaveBeenCalledWith('/m/convB')
    openConversation(store, 'convB')

    // B's comments GET is held.
    gets.convB = () => held().promise
    await act(async () => {
      renderModerate(store, 'convB')
    })
    expect(global.fetch).toHaveBeenCalledWith(
      expect.stringContaining('conversation_id=convB'),
      expect.anything()
    )

    expect(screen.queryByText(rowA.txt)).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /reject/ })).not.toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /accept/ })).not.toBeInTheDocument()
    expect(screen.getByText('Loading unmoderated comments...')).toBeInTheDocument()
    expect(screen.getByTestId('mod-queue').textContent.trim()).toBe('Unmoderated')
  })

  it("ignores A's response when it arrives after B was opened", async () => {
    const store = configureStore({ reducer: rootReducer })
    openConversation(store, 'convA')
    const lateA = held()
    gets.convA = () => lateA.promise
    const loadingA = store.dispatch(populateAllCommentStores('convA'))

    openConversation(store, 'convB')
    const pendingB = held()
    gets.convB = () => pendingB.promise
    await act(async () => {
      renderModerate(store, 'convB')
    })

    await act(async () => {
      lateA.resolve(respond({ comments: [rowA], pagination: page(1) }))
      await loadingA
    })
    expect(screen.queryByText(rowA.txt)).not.toBeInTheDocument()

    await act(async () => {
      pendingB.resolve(respond({ comments: [rowB], pagination: page(1) }))
    })
    expect(await screen.findByText(rowB.txt)).toBeInTheDocument()
    expect(screen.queryByText(rowA.txt)).not.toBeInTheDocument()
  })

  it("does not show B's rows under A when the moderator switches between existing conversations", async () => {
    const store = configureStore({ reducer: rootReducer })
    openConversation(store, 'convB')
    gets.convB = () => Promise.resolve(respond({ comments: [rowB], pagination: page(1) }))
    await store.dispatch(populateAllCommentStores('convB'))

    openConversation(store, 'convA')
    gets.convA = () => held().promise
    await act(async () => {
      renderModerate(store, 'convA')
    })
    expect(screen.queryByText(rowB.txt)).not.toBeInTheDocument()
  })

  it('refuses to send a PUT for a comment of another conversation', async () => {
    const store = configureStore({ reducer: rootReducer })
    openConversation(store, 'convB')
    gets.convB = () => held().promise

    await store.dispatch(changeCommentStatusToRejected({ ...rowA }))
    await store.dispatch(changeCommentStatusToAccepted({ ...rowA }))
    await store.dispatch(changeCommentCommentIsMeta({ ...rowA }, true))
    expect(puts()).toHaveLength(0)

    await store.dispatch(changeCommentStatusToRejected({ ...rowB }))
    expect(puts()).toHaveLength(1)
    expect(JSON.parse(puts()[0][1].body)).toMatchObject({
      conversation_id: 'convB',
      tid: 3,
      mod: -1
    })
  })
})
