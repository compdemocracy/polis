import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter, Route, Routes, useNavigate } from 'react-router'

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

  describe('leaving the page while a queued switch is sent', () => {
    let navigate
    const List = () => {
      navigate = useNavigate()
      return <textarea aria-label="Description" />
    }
    const Page = () => {
      navigate = useNavigate()
      return <SignOut />
    }

    // A topic PUT held, a participation switch queued behind it, then Sign out.
    const signOutWithQueuedSwitch = () => {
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
      const saves = [
        store.dispatch(handleConversationDataUpdate(saved, 'topic', 'After')),
        store.dispatch(handleConversationDataUpdate(saved, 'is_active', false))
      ]
      localStorage.setItem('made-up-sign-in', 'kept')
      render(
        <Provider store={store}>
          <MemoryRouter initialEntries={['/conversations', '/signout']} initialIndex={1}>
            <Routes>
              <Route path="/conversations" element={<List />} />
              <Route path="/signout" element={<Page />} />
            </Routes>
          </MemoryRouter>
        </Provider>
      )
      const finish = async () => {
        finishTopic({ conversation_id: 'made-up-conversation', topic: 'After' })
        await Promise.all(saves)
        await new Promise((resolve) => setTimeout(resolve, 0))
      }
      return finish
    }

    afterEach(() => localStorage.clear())

    it('keeps the sign-in and the page reached with Back', async () => {
      const finish = signOutWithQueuedSwitch()
      await Promise.resolve()
      act(() => navigate(-1))
      fireEvent.change(screen.getByLabelText('Description'), { target: { value: 'Typed' } })

      await finish()

      expect(PolisNet.polisPut).toHaveBeenCalledTimes(2)
      expect(PolisNet.polisPut.mock.calls[1][1]).toMatchObject({ is_active: false })
      expect(setOidcTokenGetter).not.toHaveBeenCalled()
      expect(mockAuth.removeUser).not.toHaveBeenCalled()
      expect(mockAuth.signoutRedirect).not.toHaveBeenCalled()
      expect(localStorage.getItem('made-up-sign-in')).toBe('kept')
      expect(screen.getByLabelText('Description')).toHaveValue('Typed')
    })

    it('signs out once when the owner goes Back and then signs out again', async () => {
      const finish = signOutWithQueuedSwitch()
      await Promise.resolve()
      act(() => navigate(-1))
      act(() => navigate('/signout'))

      await finish()
      await waitFor(() => expect(mockAuth.signoutRedirect).toHaveBeenCalled())

      expect(PolisNet.polisPut).toHaveBeenCalledTimes(2)
      expect(mockAuth.removeUser).toHaveBeenCalledTimes(1)
      expect(mockAuth.signoutRedirect).toHaveBeenCalledTimes(1)
      expect(setOidcTokenGetter).toHaveBeenCalledTimes(1)
      expect(PolisNet.polisPut.mock.invocationCallOrder[1]).toBeLessThan(
        setOidcTokenGetter.mock.invocationCallOrder[0]
      )
    })
  })

  it('discards the sign-in at once when nothing is queued, as before', async () => {
    render(
      <MemoryRouter>
        <SignOut />
      </MemoryRouter>
    )
    await waitFor(() => expect(mockAuth.signoutRedirect).toHaveBeenCalledTimes(1))
    expect(setOidcTokenGetter).toHaveBeenCalledWith(null)
    expect(mockAuth.removeUser).toHaveBeenCalledTimes(1)
    expect(PolisNet.polisPut).not.toHaveBeenCalled()
  })
})
