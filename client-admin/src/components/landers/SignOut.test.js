import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { render, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router'

import SignOut from './SignOut'
import conversationData from '../../reducers/conversation_data'
import { handleConversationDataUpdate } from '../../actions'
import PolisNet, { setOidcTokenGetter } from '../../util/net'

const mockAuth = { removeUser: jest.fn(), signoutRedirect: jest.fn() }

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

jest.mock('../../util/net', () => ({
  __esModule: true,
  default: { polisGet: jest.fn(), polisPut: jest.fn() },
  setOidcTokenGetter: jest.fn()
}))

describe('SignOut', () => {
  const originalClientId = process.env.AUTH_CLIENT_ID

  beforeEach(() => {
    jest.clearAllMocks()
    process.env.AUTH_CLIENT_ID = 'made-up-client'
    mockAuth.removeUser.mockResolvedValue(undefined)
    mockAuth.signoutRedirect.mockResolvedValue(undefined)
  })

  afterEach(() => {
    process.env.AUTH_CLIENT_ID = originalClientId
  })

  it('sends a queued switch before discarding the sign-in', async () => {
    const store = configureStore({
      reducer: { conversationData },
      preloadedState: {
        conversationData: {
          conversation_id: 'made-up-conversation',
          topic: 'Before',
          is_active: true,
          pending: [],
          drafts: {},
          saveErrors: {}
        }
      }
    })
    let finishTopic
    PolisNet.polisPut
      .mockReturnValueOnce(
        new Promise((resolve) => {
          finishTopic = resolve
        })
      )
      .mockResolvedValueOnce({ conversation_id: 'made-up-conversation', is_active: false })
    const saved = store.getState().conversationData
    const topic = store.dispatch(handleConversationDataUpdate(saved, 'topic', 'After'))
    const closed = store.dispatch(handleConversationDataUpdate(saved, 'is_active', false))

    render(
      <Provider store={store}>
        <MemoryRouter>
          <SignOut />
        </MemoryRouter>
      </Provider>
    )
    await Promise.resolve()
    expect(setOidcTokenGetter).not.toHaveBeenCalled()
    expect(mockAuth.removeUser).not.toHaveBeenCalled()

    finishTopic({ conversation_id: 'made-up-conversation', topic: 'After' })
    await Promise.all([topic, closed])
    await waitFor(() => expect(mockAuth.signoutRedirect).toHaveBeenCalled())
    expect(PolisNet.polisPut).toHaveBeenCalledTimes(2)
    expect(PolisNet.polisPut.mock.calls[1][1]).toMatchObject({ is_active: false })
    expect(PolisNet.polisPut.mock.invocationCallOrder[1]).toBeLessThan(
      setOidcTokenGetter.mock.invocationCallOrder[0]
    )
    expect(setOidcTokenGetter).toHaveBeenCalledWith(null)
  })
})
