import { BrowserRouter as Router } from 'react-router'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { render, screen, fireEvent, waitFor, act } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import { ConversationDataProvider } from '../../../util/conversation_data'
import { mockAuth } from '../../../test-utils'
import { UserProvider } from '../../../util/auth'
import * as actions from '../../../actions'
import PolisNet from '../../../util/net'
import { Polis2AccessProvider, POLIS2_UNKNOWN_TEXT } from '../../../util/polis2Access'
import polis2SignupStrings from '../../../strings/polis2Signup'
import ReportsList from './ReportsList'
import theme from '../../../theme'

// Mock dependencies
jest.mock('../../../util/net')
jest.mock('../../../actions', () => ({
  populateConversationDataStore: jest.fn()
}))

// Mock Auth
jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

// Mock useParams
const mockParams = { conversation_id: 'test123' }
jest.mock('react-router', () => ({
  ...jest.requireActual('react-router'),
  useParams: () => mockParams
}))

// Create a mock store with Redux Toolkit
const createMockStore = (initialState = {}) => {
  const defaultState = {
    user: {
      user: {
        uid: 123,
        email: 'test@example.com'
      },
      loading: false,
      error: null
    },
    conversationData: {
      conversation_id: 'test123',
      is_mod: false,
      loading: false
    },
    ...initialState
  }

  const mockReducer = (state = defaultState, action) => {
    if (action.type === 'UPDATE_CONVERSATION_DATA') {
      return {
        ...state,
        conversationData: {
          ...state.conversationData,
          ...action.payload
        }
      }
    }
    return state
  }
  return configureStore({
    reducer: mockReducer,
    preloadedState: defaultState
  })
}

// Wrapper to provide all contexts
const renderWithProviders = (component, { store } = {}) => {
  const mockStore = store || createMockStore()
  return {
    store: mockStore,
    ...render(
      <Router
        future={{
          v7_startTransition: true,
          v7_relativeSplatPath: true
        }}>
        <ThemeUIProvider theme={theme}>
          <Provider store={mockStore}>
            <UserProvider>
              <ConversationDataProvider>{component}</ConversationDataProvider>
            </UserProvider>
          </Provider>
        </ThemeUIProvider>
      </Router>
    )
  }
}

describe('ReportsList', () => {
  beforeEach(() => {
    jest.clearAllMocks()
    actions.populateConversationDataStore.mockReturnValue({ type: 'POPULATE_CONVERSATION_DATA' })
    mockAuth.isAuthenticated = true
    mockAuth.isLoading = false
  })

  it('renders loading state initially', () => {
    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: false,
        loading: true // Set loading to true to see loading state
      }
    })

    renderWithProviders(<ReportsList />, { store })
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
  })

  it('does not load metadata itself (parent component handles this)', () => {
    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: false,
        loading: true
      }
    })

    renderWithProviders(<ReportsList />, { store })
    // ReportsList doesn't call populateConversationDataStore - that's done by ConversationAdminContainer
    expect(actions.populateConversationDataStore).not.toHaveBeenCalled()
  })

  it('loads reports data when user becomes moderator', async () => {
    PolisNet.polisGet = jest
      .fn()
      .mockResolvedValue([{ report_id: 'report1' }, { report_id: 'report2' }])

    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: false,
        loading: true
      }
    })

    const { rerender } = renderWithProviders(<ReportsList />, { store })

    // Update store to make user a moderator
    act(() => {
      store.dispatch({
        type: 'UPDATE_CONVERSATION_DATA',
        payload: { is_mod: true }
      })
    })

    // Force a re-render to trigger componentDidUpdate
    rerender(
      <Router
        future={{
          v7_startTransition: true,
          v7_relativeSplatPath: true
        }}>
        <ThemeUIProvider theme={theme}>
          <Provider store={store}>
            <ReportsList />
          </Provider>
        </ThemeUIProvider>
      </Router>
    )

    await waitFor(() => {
      expect(PolisNet.polisGet).toHaveBeenCalledWith('/api/v3/reports', {
        conversation_id: 'test123'
      })
    })
  })

  it('DOES load reports data when user is already a moderator on mount', async () => {
    PolisNet.polisGet = jest.fn().mockResolvedValue([])

    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: true, // User is already a moderator
        loading: true
      }
    })

    const { rerender } = renderWithProviders(<ReportsList />, { store })

    // Force a componentDidUpdate to trigger the check
    rerender(
      <Router
        future={{
          v7_startTransition: true,
          v7_relativeSplatPath: true
        }}>
        <ThemeUIProvider theme={theme}>
          <Provider store={store}>
            <ReportsList />
          </Provider>
        </ThemeUIProvider>
      </Router>
    )

    // Should load reports data after update
    await waitFor(() => {
      expect(PolisNet.polisGet).toHaveBeenCalledWith('/api/v3/reports', {
        conversation_id: 'test123'
      })
    })
  })

  it('loads reports after hard refresh when user is moderator', async () => {
    PolisNet.polisGet = jest.fn().mockResolvedValue([{ report_id: 'report1' }])

    // Simulate the scenario after a hard refresh
    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: undefined, // Metadata not loaded yet
        loading: true
      }
    })

    const { rerender } = renderWithProviders(<ReportsList />, { store })

    // Simulate metadata loading after component mount
    act(() => {
      store.dispatch({
        type: 'UPDATE_CONVERSATION_DATA',
        payload: { is_mod: true }
      })
    })

    rerender(
      <Router
        future={{
          v7_startTransition: true,
          v7_relativeSplatPath: true
        }}>
        <ThemeUIProvider theme={theme}>
          <Provider store={store}>
            <ReportsList />
          </Provider>
        </ThemeUIProvider>
      </Router>
    )

    await waitFor(() => {
      expect(PolisNet.polisGet).toHaveBeenCalled()
    })
  })

  it('creates a new report and refreshes the list', async () => {
    PolisNet.polisGet = jest.fn().mockResolvedValue([])
    PolisNet.polisPost = jest.fn().mockResolvedValue({ report_id: 'new-report' })

    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: true,
        loading: false
      }
    })

    renderWithProviders(<ReportsList />, { store })

    await waitFor(() => {
      expect(screen.getByText('Create report link')).toBeInTheDocument()
    })

    const createButton = screen.getByText('Create report link')
    fireEvent.click(createButton)

    await waitFor(() => {
      expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/reports', {
        conversation_id: 'test123',
        mod_level: -2
      })
      // polisGet should be called at least twice: initial load + refresh after create
      expect(PolisNet.polisGet).toHaveBeenCalledTimes(2)
    })
  })

  it('renders report cards correctly', async () => {
    const mockReports = [
      {
        report_id: 'report1',
        modified: Date.now() - 3600000, // 1 hour ago
        mod_level: -2
      },
      {
        report_id: 'report2',
        modified: Date.now() - 7200000, // 2 hours ago
        mod_level: 0
      }
    ]

    PolisNet.polisGet = jest.fn().mockResolvedValue(mockReports)

    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: true,
        loading: false
      }
    })

    renderWithProviders(<ReportsList />, { store })

    await waitFor(() => {
      const reportCards = screen.getAllByTestId('report-list-item')
      expect(reportCards).toHaveLength(2)

      // Check that cards contain the report IDs
      expect(reportCards[0]).toHaveTextContent('Report ID: report1')
      expect(reportCards[1]).toHaveTextContent('Report ID: report2')

      // Check that cards contain timestamps
      expect(reportCards[0]).toHaveTextContent('Modified')
      expect(reportCards[1]).toHaveTextContent('Modified')
    })
  })

  it('allows expanding report cards to show report URLs', async () => {
    const mockReports = [
      {
        report_id: 'report1',
        modified: Date.now() - 3600000,
        mod_level: -2
      }
    ]

    PolisNet.polisGet = jest.fn().mockResolvedValue(mockReports)

    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: true,
        loading: false
      }
    })

    renderWithProviders(<ReportsList />, { store })

    await waitFor(() => {
      const reportCard = screen.getByTestId('report-list-item')
      expect(reportCard).toBeInTheDocument()

      // Initially, no report URLs should be visible
      expect(screen.queryByText('Report URLs')).not.toBeInTheDocument()

      // Click the card to expand it
      fireEvent.click(reportCard)

      // Now the report URLs should be visible
      expect(screen.getByText('Report URLs')).toBeInTheDocument()
      expect(screen.getByText('Standard Report:')).toBeInTheDocument()
      expect(screen.getByText('Data Export:')).toBeInTheDocument()
    })
  })

  it('renders regardless of is_mod flag (permission checking happens at parent level)', () => {
    const store = createMockStore({
      conversationData: {
        conversation_id: 'test123',
        is_mod: false,
        loading: true,
        error: { status: 403 }
      }
    })

    renderWithProviders(<ReportsList />, { store })
    // ReportsList doesn't check permissions itself - that's handled by the parent ConversationAdmin
    // So it will show loading state even with is_mod: false
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()
  })
})

describe('ReportsList: failed requests', () => {
  const LIST_ERROR = 'Could not load reports.'
  const CREATE_ERROR = 'Could not create the report link. Please try again.'
  const report = { report_id: 'report1', modified: String(Date.now()), mod_level: -2 }

  beforeEach(() => {
    jest.clearAllMocks()
    mockAuth.isAuthenticated = true
    mockAuth.isLoading = false
  })

  const renderAsModerator = () =>
    renderWithProviders(<ReportsList />, {
      store: createMockStore({
        conversationData: { conversation_id: 'test123', is_mod: true, loading: false }
      })
    })

  it('shows an error without its details when the list fails, and loads it on retry', async () => {
    PolisNet.polisGet = jest.fn().mockRejectedValue(new Error('made-up server detail'))
    renderAsModerator()

    expect(await screen.findByRole('alert')).toHaveTextContent(LIST_ERROR)
    expect(screen.queryByText(/made-up server detail/)).not.toBeInTheDocument()
    expect(screen.queryByText('Loading Reports...')).not.toBeInTheDocument()
    expect(screen.queryByText('No reports yet.')).not.toBeInTheDocument()

    PolisNet.polisGet.mockResolvedValue([report])
    fireEvent.click(screen.getByText('Retry'))

    expect(await screen.findByTestId('report-list-item')).toHaveTextContent('Report ID: report1')
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('shows the error again when a retry fails', async () => {
    PolisNet.polisGet = jest.fn().mockRejectedValue(new Error('made-up server detail'))
    renderAsModerator()

    fireEvent.click(await screen.findByText('Retry'))
    expect(screen.getByText('Loading Reports...')).toBeInTheDocument()

    expect(await screen.findByRole('alert')).toHaveTextContent(LIST_ERROR)
    expect(screen.getByText('Retry')).toBeInTheDocument()
  })

  it('sends one creation request until the first one and its refresh finish', async () => {
    let finishCreate
    let finishRefresh
    PolisNet.polisGet = jest.fn().mockResolvedValue([report])
    PolisNet.polisPost = jest.fn(() => new Promise((resolve) => (finishCreate = resolve)))
    renderAsModerator()
    await screen.findByTestId('report-list-item')

    const createButton = screen.getByText('Create report link')
    fireEvent.click(createButton)
    fireEvent.click(createButton)
    expect(createButton).toBeDisabled()
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)

    PolisNet.polisGet.mockImplementation(() => new Promise((resolve) => (finishRefresh = resolve)))
    await act(async () => finishCreate({ report_id: 'report2' }))
    expect(createButton).toBeDisabled()

    await act(async () => finishRefresh([report, { ...report, report_id: 'report2' }]))
    expect(createButton).toBeEnabled()
    expect(screen.getAllByTestId('report-list-item')).toHaveLength(2)
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)
  })

  it('keeps the list and does not report a failed creation when only the refresh fails', async () => {
    PolisNet.polisGet = jest.fn().mockResolvedValue([report])
    PolisNet.polisPost = jest.fn().mockResolvedValue({ report_id: 'report2' })
    renderAsModerator()
    await screen.findByTestId('report-list-item')

    PolisNet.polisGet.mockRejectedValue(new Error('made-up server detail'))
    fireEvent.click(screen.getByText('Create report link'))

    expect(await screen.findByText(LIST_ERROR)).toBeInTheDocument()
    expect(screen.queryByText(CREATE_ERROR)).not.toBeInTheDocument()
    expect(screen.getByTestId('report-list-item')).toHaveTextContent('Report ID: report1')

    PolisNet.polisGet.mockResolvedValue([report, { ...report, report_id: 'report2' }])
    fireEvent.click(screen.getByText('Retry'))

    await waitFor(() => expect(screen.getAllByTestId('report-list-item')).toHaveLength(2))
    expect(screen.queryByText(LIST_ERROR)).not.toBeInTheDocument()
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)
  })
})

describe('ReportsList: the Polis 2 controls follow the server answer', () => {
  let originalFetch
  let pending

  const SELECTOR = /Select which comments will be visible in this report/
  const LABEL = 'Showing all comments, including those moderated out'
  const TOPIC_LINKS = ['Topic:', 'Topics Viz:', 'Topic Stats:', 'Topic Map Narrative:']
  // The sign-up screen is on in these tests unless one turns it off, so the
  // link's absence below is not merely the screen being off.
  const signupLink = () => screen.queryByRole('link', { name: 'Polis 2' })
  const savedAddress = process.env.POLIS2_SIGNUP_URL
  const setSignup = (address, body, link) => {
    if (address === undefined) delete process.env.POLIS2_SIGNUP_URL
    else process.env.POLIS2_SIGNUP_URL = address
    Object.assign(polis2SignupStrings, { body, link })
  }

  beforeEach(() => {
    jest.clearAllMocks()
    setSignup('https://example.invalid/made-up-form', 'Made-up body', 'Made-up link words')
    mockAuth.isAuthenticated = true
    mockAuth.isLoading = false
    originalFetch = global.fetch
    pending = []
    global.fetch = jest.fn(
      () => new Promise((resolve, reject) => pending.push({ resolve, reject }))
    )
    PolisNet.getAccessTokenSilentlySPA = jest.fn().mockResolvedValue('made-up-access-token')
    PolisNet.polisGet = jest
      .fn()
      .mockResolvedValue([{ report_id: 'r-made-up', modified: String(Date.now()), mod_level: -2 }])
  })

  afterEach(() => {
    global.fetch = originalFetch
    setSignup(savedAddress, '', '')
  })

  const renderExpanded = async () => {
    const store = createMockStore({
      conversationData: { conversation_id: 'test123', is_mod: true, loading: false }
    })
    renderWithProviders(
      <Polis2AccessProvider>
        <ReportsList />
      </Polis2AccessProvider>,
      { store }
    )
    const card = await screen.findByTestId('report-list-item')
    fireEvent.click(card)
    expect(screen.getByText('Report URLs')).toBeInTheDocument()
    await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(1))
  }

  const answer = (entitled) =>
    act(async () =>
      pending[0].resolve({
        status: 200,
        json: () => Promise.resolve({ delphi_entitled: entitled })
      })
    )

  const expectNoTopicLinks = () => {
    for (const title of TOPIC_LINKS) expect(screen.queryByText(title)).not.toBeInTheDocument()
  }

  it('shows no control and no upsell while the answer loads', async () => {
    await renderExpanded()
    expect(screen.queryByText(SELECTOR)).not.toBeInTheDocument()
    expect(screen.queryByText(LABEL)).not.toBeInTheDocument()
    expectNoTopicLinks()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
    expect(screen.getByText('Standard Report:')).toBeInTheDocument()
  })

  it("shows the selector, the label and the topic links on 'yes'", async () => {
    await renderExpanded()
    await answer(true)
    expect(screen.getByText(SELECTOR)).toBeInTheDocument()
    expect(screen.getByText(LABEL)).toBeInTheDocument()
    for (const title of TOPIC_LINKS) expect(screen.getByText(title)).toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it('keeps the selected comments after a failed creation and sends them again', async () => {
    PolisNet.polisPost = jest
      .fn()
      .mockRejectedValueOnce(new Error('made-up server detail'))
      .mockResolvedValue({ report_id: 'r-made-up-2' })
    await renderExpanded()
    await answer(true)

    const option = screen.getByLabelText('Include all comments except for moderation rejections')
    fireEvent.click(option)
    const loads = PolisNet.polisGet.mock.calls.length
    const createButton = screen.getByText('Create report link')
    fireEvent.click(createButton)

    expect(
      await screen.findByText('Could not create the report link. Please try again.')
    ).toBeInTheDocument()
    expect(screen.queryByText(/made-up server detail/)).not.toBeInTheDocument()
    expect(PolisNet.polisGet).toHaveBeenCalledTimes(loads)
    expect(option).toBeChecked()
    await waitFor(() => expect(createButton).toBeEnabled())

    fireEvent.click(createButton)
    await waitFor(() => expect(PolisNet.polisGet).toHaveBeenCalledTimes(loads + 1))
    await waitFor(() => expect(createButton).toBeEnabled())
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(2)
    expect(PolisNet.polisPost).toHaveBeenLastCalledWith('/api/v3/reports', {
      conversation_id: 'test123',
      mod_level: '-1'
    })
    expect(
      screen.queryByText('Could not create the report link. Please try again.')
    ).not.toBeInTheDocument()
  })

  it("shows the link to the Polis 2 sign-up screen on 'no'", async () => {
    await renderExpanded()
    await answer(false)
    const link = signupLink()
    expect(link).toHaveAttribute('href', '/account/polis2')
    expect(link).toHaveAttribute('target', '_blank')
    expect(screen.getAllByRole('link', { name: 'Polis 2' })).toHaveLength(1)
    expect(screen.queryByText('Analysis & Insights:')).not.toBeInTheDocument()
    expect(screen.queryByText(SELECTOR)).not.toBeInTheDocument()
    expect(screen.queryByText(LABEL)).not.toBeInTheDocument()
    expectNoTopicLinks()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it.each([
    ['no address', [undefined, 'Made-up body', 'Made-up link words']],
    ['empty strings', ['https://example.invalid/made-up-form', '', '']]
  ])("shows no link on 'no' when the sign-up screen is off (%s)", async (_, signup) => {
    setSignup(...signup)
    await renderExpanded()
    await answer(false)
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText('Analysis & Insights:')).not.toBeInTheDocument()
    expect(screen.getByText('Standard Report:')).toBeInTheDocument()
    expect(screen.queryByText(SELECTOR)).not.toBeInTheDocument()
    expectNoTopicLinks()
    expect(screen.queryByText(POLIS2_UNKNOWN_TEXT)).not.toBeInTheDocument()
  })

  it("shows the one line in place of the sign-up link on 'unknown'", async () => {
    await renderExpanded()
    await act(async () => pending[0].reject(new TypeError('Failed to fetch')))
    expect(screen.getByText(POLIS2_UNKNOWN_TEXT)).toBeInTheDocument()
    expect(signupLink()).not.toBeInTheDocument()
    expect(screen.queryByText(SELECTOR)).not.toBeInTheDocument()
    expect(screen.queryByText(LABEL)).not.toBeInTheDocument()
    expectNoTopicLinks()
  })
})
