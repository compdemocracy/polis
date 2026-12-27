import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { act, render, screen, fireEvent, waitFor } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import { ConversationDataProvider } from '../../util/conversation_data'
import { mockAuth } from '../../test-utils'
import * as actions from '../../actions'
import * as authUtils from '../../util/auth'
import PolisNet from '../../util/net'
import { Polis2AccessProvider } from '../../util/polis2Access'
import ConversationConfig from './ConversationConfig'
import conversationData from '../../reducers/conversation_data'
import theme from '../../theme'

// Mock Auth
jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

// Mock child components
jest.mock('./CheckboxField', () => ({
  CheckboxField: ({ children, field }) => (
    <div data-testid={`checkbox-${field}`}>
      <span>{children}</span>
    </div>
  )
}))

jest.mock('./ModerateCommentSeed', () => {
  return function MockModerateCommentsSeed() {
    return <div data-testid="moderate-comments-seed">Seed Comments Component</div>
  }
})

jest.mock('../framework/Spinner', () => {
  return function MockSpinner() {
    return <div data-testid="spinner">Loading...</div>
  }
})

// Mock actions
jest.mock('../../actions', () => ({
  ...jest.requireActual('../../actions'),
  handleConversationDataUpdate: jest.fn(),
  optimisticConversationDataUpdateOnTyping: jest.fn()
}))

const createMockStore = (initialState = {}) => {
  const defaultState = {
    conversationData: {
      conversation_id: 'test123',
      topic: 'Test Topic',
      description: 'Test Description',
      is_active: true,
      vis_type: 1,
      write_type: 1,
      help_type: 0,
      subscribe_type: 1,
      strict_moderation: false,
      treevite_enabled: false,
      importance_enabled: false,
      loading: false,
      error: null,
      ...initialState
    }
  }

  return configureStore({
    reducer: { conversationData },
    preloadedState: defaultState
  })
}

const renderWithProviders = (component, { store } = {}) => {
  const mockStore = store || createMockStore()
  return render(
    <ThemeUIProvider theme={theme}>
      <Provider store={mockStore}>
        <ConversationDataProvider>{component}</ConversationDataProvider>
      </Provider>
    </ThemeUIProvider>
  )
}

describe('ConversationConfig', () => {
  beforeEach(() => {
    jest.clearAllMocks()
    actions.handleConversationDataUpdate.mockReturnValue({ type: 'UPDATE_CONVERSATION' })
    actions.optimisticConversationDataUpdateOnTyping.mockImplementation(
      jest.requireActual('../../actions').optimisticConversationDataUpdateOnTyping
    )
  })

  it('renders the Configure heading', () => {
    renderWithProviders(<ConversationConfig />)
    expect(screen.getByText('Configure')).toBeInTheDocument()
  })

  it('shows loading spinner when initially loading', () => {
    const store = createMockStore({ loading: true, topic: null, description: null })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByTestId('spinner')).toBeInTheDocument()
  })

  it('does not show loading spinner after initial render with data', () => {
    // After initial render, refs are populated, so loading won't show spinner
    const store = createMockStore({ loading: false })
    const { rerender } = renderWithProviders(<ConversationConfig />, { store })

    // Update to loading state
    const loadingStore = createMockStore({ loading: true })
    rerender(
      <ThemeUIProvider theme={theme}>
        <Provider store={loadingStore}>
          <ConversationDataProvider>
            <ConversationConfig />
          </ConversationDataProvider>
        </Provider>
      </ThemeUIProvider>
    )

    // Refs are now set, so it should show the form with saving status instead of spinner
    expect(screen.queryByTestId('spinner')).not.toBeInTheDocument()
    expect(screen.getByText(/Saving/)).toBeInTheDocument()
  })

  it('shows "Up to date" status when not loading', () => {
    renderWithProviders(<ConversationConfig />)
    expect(screen.getByText(/Up to date/)).toBeInTheDocument()
  })

  it('shows error message when there is an error', () => {
    const store = createMockStore({ error: 'Something went wrong' })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByText('Error Saving')).toBeInTheDocument()
    expect(screen.queryByText('Up to date')).not.toBeInTheDocument()
  })

  it('does not show error message when there is no error', () => {
    renderWithProviders(<ConversationConfig />)
    expect(screen.queryByText('Error Saving')).not.toBeInTheDocument()
  })

  describe('Topic field', () => {
    it('renders topic input with current value', () => {
      renderWithProviders(<ConversationConfig />)
      const topicInput = screen.getByTestId('topic')
      expect(topicInput).toBeInTheDocument()
      expect(topicInput).toHaveValue('Test Topic')
    })

    it('handles topic input changes', () => {
      renderWithProviders(<ConversationConfig />)
      const topicInput = screen.getByTestId('topic')

      fireEvent.change(topicInput, { target: { value: 'New Topic' } })

      expect(actions.optimisticConversationDataUpdateOnTyping).toHaveBeenCalledWith(
        expect.objectContaining({
          topic: 'Test Topic'
        }),
        'topic',
        'New Topic'
      )
    })

    it('does not save untouched fields when tabbing through the form', () => {
      renderWithProviders(<ConversationConfig />)
      for (const name of ['topic', 'description']) {
        const field = screen.getByTestId(name)
        fireEvent.focus(field)
        fireEvent.blur(field)
      }
      expect(actions.handleConversationDataUpdate).not.toHaveBeenCalled()
    })

    it('wraps long topics and keeps pasted text on one logical line', () => {
      renderWithProviders(<ConversationConfig />)
      const topic = screen.getByRole('textbox', { name: 'Topic' })
      fireEvent.focus(topic)
      fireEvent.change(topic, { target: { value: 'Line one\nLine two' } })
      expect(screen.getByRole('status')).toHaveTextContent('Editing')
      expect(actions.optimisticConversationDataUpdateOnTyping).toHaveBeenCalledWith(
        expect.any(Object),
        'topic',
        'Line one Line two'
      )
    })

    it('dispatches update action on topic blur', () => {
      renderWithProviders(<ConversationConfig />)
      const topicInput = screen.getByTestId('topic')

      fireEvent.blur(topicInput, { target: { value: 'Final Topic' } })

      expect(actions.handleConversationDataUpdate).toHaveBeenCalledWith(
        expect.objectContaining({
          topic: 'Test Topic'
        }),
        'topic',
        'Final Topic'
      )
    })

    it('handles empty topic value', () => {
      const store = createMockStore({ topic: '' })
      renderWithProviders(<ConversationConfig />, { store })
      const topicInput = screen.getByTestId('topic')
      expect(topicInput).toHaveValue('')
    })

    it('handles null topic value', () => {
      const store = createMockStore({ topic: null })
      renderWithProviders(<ConversationConfig />, { store })
      const topicInput = screen.getByTestId('topic')
      expect(topicInput).toHaveValue('')
    })
  })

  describe('Description field', () => {
    it('renders description textarea with current value', () => {
      renderWithProviders(<ConversationConfig />)
      const descriptionInput = screen.getByTestId('description')
      expect(descriptionInput).toBeInTheDocument()
      expect(descriptionInput).toHaveValue('Test Description')
    })

    it('handles description input changes', () => {
      renderWithProviders(<ConversationConfig />)
      const descriptionInput = screen.getByTestId('description')

      fireEvent.change(descriptionInput, { target: { value: 'New Description' } })

      expect(actions.optimisticConversationDataUpdateOnTyping).toHaveBeenCalledWith(
        expect.objectContaining({
          description: 'Test Description'
        }),
        'description',
        'New Description'
      )
    })

    it('dispatches update action on description blur', () => {
      renderWithProviders(<ConversationConfig />)
      const descriptionInput = screen.getByTestId('description')

      fireEvent.blur(descriptionInput, { target: { value: 'Final Description' } })

      expect(actions.handleConversationDataUpdate).toHaveBeenCalledWith(
        expect.objectContaining({
          description: 'Test Description'
        }),
        'description',
        'Final Description'
      )
    })

    it('handles empty description value', () => {
      const store = createMockStore({ description: '' })
      renderWithProviders(<ConversationConfig />, { store })
      const descriptionInput = screen.getByTestId('description')
      expect(descriptionInput).toHaveValue('')
    })

    it('handles null description value', () => {
      const store = createMockStore({ description: null })
      renderWithProviders(<ConversationConfig />, { store })
      const descriptionInput = screen.getByTestId('description')
      expect(descriptionInput).toHaveValue('')
    })
  })

  describe('Checkbox fields', () => {
    it('renders is_active checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-is_active')).toBeInTheDocument()
      expect(screen.getByText('Closing stops both voting and commenting.')).toBeVisible()
    })

    it('renders vis_type checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-vis_type')).toBeInTheDocument()
      expect(screen.getByText(/Participants can see the visualization/)).toBeInTheDocument()
    })

    it('renders write_type checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-write_type')).toBeInTheDocument()
      expect(screen.getByText(/Participants can submit comments/)).toBeInTheDocument()
    })

    it('renders help_type checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-help_type')).toBeInTheDocument()
      expect(
        screen.getByText(/Show explanation text above voting and visualization/)
      ).toBeInTheDocument()
    })

    it('renders subscribe_type checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-subscribe_type')).toBeInTheDocument()
      expect(
        screen.getByText(/Prompt participants to subscribe to updates. A prompt is shown/)
      ).toBeInTheDocument()
    })

    it('renders strict_moderation checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-strict_moderation')).toBeInTheDocument()
      expect(screen.getByText(/No comments shown without moderator approval/)).toBeInTheDocument()
    })

    it('renders treevite_enabled checkbox', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('checkbox-treevite_enabled')).toBeInTheDocument()
      expect(screen.getByText(/\[EXPERIMENTAL FEATURE\] Enable Invite Tree/)).toBeInTheDocument()
    })

    it('has no importance_enabled checkbox and says importance is always collected', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.queryByTestId('checkbox-importance_enabled')).not.toBeInTheDocument()
      expect(
        screen.getByText(/always see the "This comment is important" checkbox/)
      ).toBeInTheDocument()
    })
  })

  describe('Seed Comments section', () => {
    it('renders seed comments heading', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByText('Seed Comments')).toBeInTheDocument()
    })

    it('renders ModerateCommentsSeed component', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByTestId('moderate-comments-seed')).toBeInTheDocument()
    })
  })

  describe('UI Customization section', () => {
    it('renders customize UI heading', () => {
      renderWithProviders(<ConversationConfig />)
      expect(screen.getByText('Customize the user interface')).toBeInTheDocument()
    })
  })

  it('resumes an unsubmitted draft after leaving and returning to Configure', () => {
    const store = createMockStore({ topic: 'My edit', drafts: { topic: 'My edit' } })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByRole('status')).toHaveTextContent('Editing')
    fireEvent.focus(screen.getByTestId('topic'))
    fireEvent.blur(screen.getByTestId('topic'))
    expect(actions.handleConversationDataUpdate).toHaveBeenCalledWith(
      expect.any(Object),
      'topic',
      'My edit'
    )
  })

  it('keeps the form available and does not repeat a pending save', () => {
    const store = createMockStore({
      loading: true,
      topic: 'My edit',
      drafts: { topic: 'My edit' },
      pending: [{ field: 'topic', value: 'My edit' }]
    })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByRole('status')).toHaveTextContent('Saving')
    fireEvent.blur(screen.getByTestId('topic'))
    expect(actions.handleConversationDataUpdate).not.toHaveBeenCalled()
  })

  it('only warns about closing the tab while an edit or save is outstanding', () => {
    const closing = () => window.dispatchEvent(new Event('beforeunload', { cancelable: true }))
    const { unmount } = renderWithProviders(<ConversationConfig />)
    expect(closing()).toBe(true)
    fireEvent.change(screen.getByTestId('topic'), { target: { value: 'New text' } })
    expect(closing()).toBe(false)
    unmount()
    expect(closing()).toBe(true)
    const store = createMockStore({ pending: [{ field: 'is_active', value: false }] })
    renderWithProviders(<ConversationConfig />, { store })
    expect(closing()).toBe(false)
  })

  it('lets the user retry a refused text edit without retyping it', () => {
    const store = createMockStore({
      description: 'My edit',
      drafts: { description: 'My edit' },
      saveErrors: { description: { status: 503 } }
    })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByTestId('description')).toBeInvalid()
    fireEvent.click(screen.getByRole('button', { name: 'Retry saving description' }))
    expect(actions.handleConversationDataUpdate).toHaveBeenCalledWith(
      expect.any(Object),
      'description',
      'My edit'
    )
  })

  it('leaves a refused allow-list setting on Participants', () => {
    const error = { status: 409 }
    const store = createMockStore({ error, saveErrors: { use_xid_whitelist: error } })
    renderWithProviders(<ConversationConfig />, { store })
    expect(screen.getByRole('status')).toHaveTextContent('Up to date')
  })

  describe('Layout and structure', () => {
    it('renders all major sections in correct order', () => {
      const { container } = renderWithProviders(<ConversationConfig />)

      expect(screen.getByRole('heading', { level: 1, name: 'Configure' })).toBeVisible()
      expect(Array.from(container.querySelectorAll('h2'), (h) => h.textContent)).toEqual([
        'Seed Comments',
        'Customize the user interface',
        'Moderation and invitations'
      ])
    })

    it('includes the topic and description fields', () => {
      renderWithProviders(<ConversationConfig />)

      expect(screen.getByTestId('topic')).toBeInTheDocument()
      expect(screen.getByTestId('description')).toBeInTheDocument()
    })
  })
})

describe('ConversationConfig: the Topics Enabled checkbox follows the server answer', () => {
  let originalFetch
  let pending

  beforeEach(() => {
    jest.clearAllMocks()
    originalFetch = global.fetch
    pending = []
    global.fetch = jest.fn(
      () => new Promise((resolve, reject) => pending.push({ resolve, reject }))
    )
    jest.spyOn(authUtils, 'useUser').mockReturnValue({ user: { uid: 4242 } })
    jest.spyOn(PolisNet, 'getAccessTokenSilentlySPA').mockResolvedValue('made-up-access-token')
  })

  afterEach(() => {
    global.fetch = originalFetch
    jest.restoreAllMocks()
  })

  const renderAndAsk = async () => {
    renderWithProviders(
      <Polis2AccessProvider>
        <ConversationConfig />
      </Polis2AccessProvider>
    )
    await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(1))
  }

  const answer = (entitled) =>
    act(async () =>
      pending[0].resolve({
        status: 200,
        json: () => Promise.resolve({ delphi_entitled: entitled })
      })
    )

  it('is hidden while the answer loads', async () => {
    await renderAndAsk()
    expect(screen.queryByTestId('checkbox-topics_enabled')).not.toBeInTheDocument()
  })

  it("is shown on 'yes'", async () => {
    await renderAndAsk()
    await answer(true)
    expect(screen.getByTestId('checkbox-topics_enabled')).toBeInTheDocument()
  })

  it("is hidden on 'no'", async () => {
    await renderAndAsk()
    await answer(false)
    expect(screen.queryByTestId('checkbox-topics_enabled')).not.toBeInTheDocument()
  })

  it("is hidden on 'unknown'", async () => {
    await renderAndAsk()
    await act(async () => pending[0].reject(new TypeError('Failed to fetch')))
    expect(screen.queryByTestId('checkbox-topics_enabled')).not.toBeInTheDocument()
  })
})

describe('ConversationConfig: Retry after equal edits', () => {
  beforeEach(() => {
    jest.clearAllMocks()
    const actual = jest.requireActual('../../actions')
    actions.handleConversationDataUpdate.mockImplementation(actual.handleConversationDataUpdate)
    actions.optimisticConversationDataUpdateOnTyping.mockImplementation(
      actual.optimisticConversationDataUpdateOnTyping
    )
  })

  afterEach(() => {
    jest.restoreAllMocks()
  })

  it.each(['topic', 'description'])(
    'shows and retries the latest %s draft after A, B, A with the last save refused',
    async (field) => {
      const store = createMockStore({ pending: [], drafts: {}, saveErrors: {} })
      const saved = store.getState().conversationData
      let finishFirst
      const put = jest
        .spyOn(PolisNet, 'polisPut')
        .mockReturnValueOnce(
          new Promise((resolve) => {
            finishFirst = resolve
          })
        )
        .mockResolvedValueOnce({ ...saved, [field]: 'B' })
        .mockRejectedValueOnce({ status: 503 })
        .mockResolvedValueOnce({ ...saved, [field]: 'A' })
      renderWithProviders(<ConversationConfig />, { store })
      const input = screen.getByTestId(field)
      for (const value of ['A', 'B', 'A']) {
        fireEvent.change(input, { target: { value } })
        fireEvent.blur(input)
      }
      expect(put).toHaveBeenCalledTimes(1)
      await act(async () => finishFirst({ ...saved, [field]: 'A' }))
      const retry = await screen.findByRole('button', { name: `Retry saving ${field}` })
      expect(put).toHaveBeenCalledTimes(3)
      expect(screen.getByTestId(field)).toHaveValue('A')
      fireEvent.click(retry)
      await waitFor(() => expect(put).toHaveBeenCalledTimes(4))
      expect(put.mock.calls[3][1][field]).toBe('A')
      await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Up to date'))
      expect(screen.getByTestId(field)).toHaveValue('A')
    }
  )
})
