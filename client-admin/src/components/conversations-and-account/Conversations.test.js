import { act, fireEvent, screen, waitFor, within } from '@testing-library/react'

import { mockAuth, renderWithProviders } from '../../test-utils'
import { handleCreateConversationSubmit, populateConversationsStore } from '../../actions'
import PolisNet, { isAuthReady } from '../../util/net'
import Conversations from './Conversations'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

// Reducers read their action types from this module, so only the two network actions are replaced.
jest.mock('../../actions', () => ({
  ...jest.requireActual('../../actions'),
  __esModule: true,
  handleCreateConversationSubmit: jest.fn(),
  populateConversationsStore: jest.fn()
}))

jest.mock('../../util/net', () => ({
  __esModule: true,
  default: {
    getAccessTokenSilentlySPA: jest.fn(),
    polisGet: jest.fn(),
    polisPost: jest.fn(),
    polisPut: jest.fn()
  },
  isAuthReady: jest.fn()
}))

const LABELS = {
  search: /search/i,
  sort: /sort/i,
  sortByParticipants: /participants/i,
  sortByCreated: /newest|created/i,
  filterAll: /^all$/i,
  filterOpen: /^open$/i,
  filterClosed: /^closed$/i,
  clearFilters: /^clear filters$/i,
  showDescriptions: /^show descriptions$/i,
  hideDescriptions: /^hide descriptions$/i,
  newConversation: /new conversation/i,
  confirmCreate: /^create conversation$/i,
  allConversations: /^all conversations$/i,
  ownerEmail: /owner email/i,
  apply: /^apply$/i,
  loadError: /error loading conversations/i,
  retry: /^try again$/i
}

const OWNER_UID = 101
const SUPER_ADMIN_UID = 202

const LIBRARY = {
  conversation_id: 'synthLibrary',
  topic: 'Library hours',
  description: 'When should the library be available?',
  participant_count: 12,
  comment_count: 5,
  is_active: true,
  is_owner: true,
  created: Date.UTC(2024, 0, 15, 12),
  modified: Date.UTC(2024, 0, 15, 12)
}
const BRIDGE = {
  conversation_id: 'synthBridge',
  topic: 'Bridge repairs',
  description: 'Which repairs come first?',
  participant_count: 42,
  comment_count: 18,
  is_active: false,
  is_owner: true,
  created: Date.UTC(2024, 2, 15, 12),
  modified: Date.UTC(2024, 2, 15, 12)
}
const PARK = {
  conversation_id: 'synthPark',
  topic: 'Park lighting',
  description: 'Where is more light needed?',
  participant_count: 7,
  comment_count: 3,
  is_active: true,
  is_owner: true,
  created: Date.UTC(2024, 4, 15, 12),
  modified: Date.UTC(2024, 4, 15, 12)
}
const NOT_OWNED = {
  conversation_id: 'synthHarbour',
  topic: 'Harbour plan',
  description: 'What should the harbour become?',
  participant_count: 99,
  comment_count: 30,
  is_active: true,
  is_owner: false,
  created: Date.UTC(2024, 5, 15, 12),
  modified: Date.UTC(2024, 5, 15, 12)
}

const ALL_TOPICS = [LIBRARY, BRIDGE, PARK, NOT_OWNED].map((c) => c.topic)

const renderConversations = ({
  conversations = [LIBRARY, BRIDGE, PARK, NOT_OWNED],
  loading = false,
  error = null,
  uid = OWNER_UID
} = {}) =>
  renderWithProviders(<Conversations />, {
    preloadedState: {
      user: { user: { uid }, loading: false, error: null },
      conversations: { conversations, loading, error }
    }
  })

// Topics on the page, in document order.
const visibleTopics = () =>
  screen.queryAllByText((text) => ALL_TOPICS.includes(text)).map((el) => el.textContent.trim())

const getOpenControl = (topic) => screen.getByText(topic).closest('a, button')

const getRow = (topic) => screen.getByText(topic).closest('tr, li')

const getSearch = () => screen.getByLabelText(LABELS.search, { selector: 'input' })

const clickButton = (name) => fireEvent.click(screen.getByRole('button', { name }))

const chooseSort = (name) => {
  const select = screen.getByRole('combobox', { name: LABELS.sort })
  const option = within(select).getByRole('option', { name })
  fireEvent.change(select, { target: { value: option.value } })
}

const allConversationsResponse = (pagination = null) => ({
  ok: true,
  status: 200,
  json: () =>
    Promise.resolve({
      conversations: [{ ...NOT_OWNED, owner_email: 'owner@example.com' }],
      pagination
    })
})

const openAllConversations = () => {
  renderConversations({ uid: SUPER_ADMIN_UID })
  clickButton(LABELS.allConversations)
}

const requestedUrl = (callIndex) =>
  new URL(global.fetch.mock.calls[callIndex][0], window.location.origin)

// Leaves time for an unwanted repeat request to start.
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 50)))

describe('Conversations', () => {
  const originalFetch = global.fetch
  const originalAdminUids = process.env.ADMIN_UIDS

  beforeEach(() => {
    jest.clearAllMocks()

    mockAuth.isAuthenticated = true
    mockAuth.isLoading = false
    mockAuth.error = null

    process.env.ADMIN_UIDS = JSON.stringify([SUPER_ADMIN_UID])

    isAuthReady.mockReturnValue(true)
    PolisNet.getAccessTokenSilentlySPA.mockResolvedValue('test-token')
    populateConversationsStore.mockReturnValue({ type: 'test/populateConversations' })
    handleCreateConversationSubmit.mockImplementation((navigate) => () => {
      navigate('/m/synthCreated')
    })
    global.fetch = jest.fn().mockResolvedValue(allConversationsResponse())
  })

  afterEach(() => {
    mockAuth.isAuthenticated = false
    global.fetch = originalFetch
    if (originalAdminUids === undefined) {
      delete process.env.ADMIN_UIDS
    } else {
      process.env.ADMIN_UIDS = originalAdminUids
    }
  })

  describe('owner list', () => {
    it('has one page heading and lists only conversations the user owns', () => {
      renderConversations()

      expect(screen.getAllByRole('heading', { level: 1 })).toHaveLength(1)
      expect(visibleTopics().sort()).toEqual([BRIDGE.topic, LIBRARY.topic, PARK.topic])
      expect(getRow(BRIDGE.topic)).toHaveTextContent('42')
    })

    it('uses the loaded list without requesting it again', () => {
      renderConversations()

      expect(populateConversationsStore).not.toHaveBeenCalled()
      expect(global.fetch).not.toHaveBeenCalled()
    })

    it('offers creation when the user has no conversations', () => {
      renderConversations({ conversations: [] })

      expect(visibleTopics()).toEqual([])
      expect(screen.queryByText(LABELS.loadError)).not.toBeInTheDocument()
      expect(
        screen.getAllByRole('button', { name: LABELS.newConversation }).length
      ).toBeGreaterThan(0)
    })

    it('reports a loading error and requests the list again only on retry', () => {
      renderConversations({ conversations: null, error: 'Request failed' })

      expect(screen.getByText(LABELS.loadError)).toBeInTheDocument()
      expect(populateConversationsStore).not.toHaveBeenCalled()

      clickButton(LABELS.retry)
      expect(populateConversationsStore).toHaveBeenCalledTimes(1)
    })

    it.each([
      ['open', LIBRARY],
      ['closed', BRIDGE]
    ])('opens the admin route of an %s conversation', async (_status, conversation) => {
      renderConversations()

      const control = getOpenControl(conversation.topic)
      expect(control).toBeInTheDocument()
      fireEvent.click(control)

      await waitFor(() =>
        expect(window.location.pathname).toBe(`/m/${conversation.conversation_id}`)
      )
    })

    it('labels open and closed conversations in words', () => {
      renderConversations()

      expect(getRow(LIBRARY.topic)).toHaveTextContent('Open')
      expect(getRow(LIBRARY.topic)).not.toHaveTextContent('Closed')
      expect(getRow(BRIDGE.topic)).toHaveTextContent('Closed')
    })

    it('shows and hides descriptions on request', () => {
      renderConversations()
      expect(screen.queryByText(LIBRARY.description)).not.toBeInTheDocument()

      clickButton(LABELS.showDescriptions)
      expect(screen.getByText(LIBRARY.description)).toBeInTheDocument()
      expect(screen.getByText(BRIDGE.description)).toBeInTheDocument()
      expect(screen.queryByText(NOT_OWNED.description)).not.toBeInTheDocument()

      clickButton(LABELS.hideDescriptions)
      expect(screen.queryByText(LIBRARY.description)).not.toBeInTheDocument()
      expect(screen.getByRole('button', { name: LABELS.showDescriptions })).toBeInTheDocument()
    })
  })

  describe('sort, search and filter', () => {
    it('sorts by participants and by creation date without changing the stored list', () => {
      const { store } = renderConversations()

      chooseSort(LABELS.sortByParticipants)
      expect(visibleTopics()).toEqual([BRIDGE.topic, LIBRARY.topic, PARK.topic])

      chooseSort(LABELS.sortByCreated)
      expect(visibleTopics()).toEqual([PARK.topic, BRIDGE.topic, LIBRARY.topic])

      expect(store.getState().conversations.conversations.map((c) => c.topic)).toEqual(ALL_TOPICS)
    })

    it('searches topics without regard to case and restores the list when cleared', () => {
      renderConversations()

      fireEvent.change(getSearch(), { target: { value: 'BRIDGE' } })
      expect(visibleTopics()).toEqual([BRIDGE.topic])

      fireEvent.change(getSearch(), { target: { value: '' } })
      expect(visibleTopics()).toHaveLength(3)
    })

    it('searches hidden descriptions and clears the search and status together', () => {
      renderConversations()
      expect(screen.queryByRole('button', { name: LABELS.clearFilters })).not.toBeInTheDocument()

      fireEvent.change(getSearch(), { target: { value: 'come first' } })
      clickButton(LABELS.filterClosed)
      expect(visibleTopics()).toEqual([BRIDGE.topic])

      clickButton(LABELS.clearFilters)
      expect(getSearch()).toHaveValue('')
      expect(screen.getByRole('button', { name: LABELS.filterAll })).toHaveAttribute(
        'aria-pressed',
        'true'
      )
      expect(visibleTopics()).toHaveLength(3)
      expect(screen.queryByRole('button', { name: LABELS.clearFilters })).not.toBeInTheDocument()
    })

    it('does not reveal a conversation owned by someone else through search', () => {
      renderConversations()

      fireEvent.change(getSearch(), { target: { value: NOT_OWNED.topic } })

      expect(visibleTopics()).toEqual([])
    })

    it('filters by status and exposes the pressed filter', () => {
      renderConversations()
      const all = screen.getByRole('button', { name: LABELS.filterAll })
      const open = screen.getByRole('button', { name: LABELS.filterOpen })
      const closed = screen.getByRole('button', { name: LABELS.filterClosed })

      expect(all).toHaveAttribute('aria-pressed', 'true')

      fireEvent.click(closed)
      expect(closed).toHaveAttribute('aria-pressed', 'true')
      expect(all).toHaveAttribute('aria-pressed', 'false')
      expect(visibleTopics()).toEqual([BRIDGE.topic])

      fireEvent.click(open)
      expect(visibleTopics().sort()).toEqual([LIBRARY.topic, PARK.topic])

      fireEvent.click(all)
      expect(visibleTopics()).toHaveLength(3)
    })

    it('combines search with the status filter', () => {
      renderConversations()

      fireEvent.change(getSearch(), { target: { value: 'library' } })
      clickButton(LABELS.filterClosed)
      expect(visibleTopics()).toEqual([])

      clickButton(LABELS.filterOpen)
      expect(visibleTopics()).toEqual([LIBRARY.topic])
    })

    it('makes no requests while sorting, searching or filtering', () => {
      renderConversations()

      chooseSort(LABELS.sortByParticipants)
      fireEvent.change(getSearch(), { target: { value: 'park' } })
      clickButton(LABELS.filterOpen)

      expect(populateConversationsStore).not.toHaveBeenCalled()
      expect(global.fetch).not.toHaveBeenCalled()
    })
  })

  describe('creation', () => {
    it('does not create a conversation when the creation dialog opens', () => {
      renderConversations()

      clickButton(LABELS.newConversation)

      expect(screen.getByRole('button', { name: LABELS.confirmCreate })).toBeInTheDocument()
      expect(handleCreateConversationSubmit).not.toHaveBeenCalled()
      expect(window.location.pathname).toBe('/')
    })

    it('does not create a conversation when Escape dismisses the creation dialog', () => {
      renderConversations()
      clickButton(LABELS.newConversation)
      const dialog = screen.getByRole('dialog')

      // The browser follows Escape with these events on a modal dialog; jsdom does not.
      fireEvent.keyDown(dialog, { key: 'Escape' })
      fireEvent(dialog, new Event('cancel', { cancelable: true }))
      fireEvent(dialog, new Event('close'))

      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
      expect(handleCreateConversationSubmit).not.toHaveBeenCalled()
      expect(window.location.pathname).toBe('/')
    })

    it('cancels without creating anything', () => {
      renderConversations()
      clickButton(LABELS.newConversation)
      clickButton('Cancel')
      expect(handleCreateConversationSubmit).not.toHaveBeenCalled()
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })

    it('opens a new active draft when the details are left blank', async () => {
      renderConversations()
      clickButton(LABELS.newConversation)
      clickButton(LABELS.confirmCreate)
      expect(handleCreateConversationSubmit).toHaveBeenCalledTimes(1)
      expect(handleCreateConversationSubmit).toHaveBeenCalledWith(expect.any(Function), {
        topic: '',
        description: '',
        is_active: true
      })
      await waitFor(() => expect(window.location.pathname).toBe('/m/synthCreated'))
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    })

    it('keeps a closed draft and both fields intact when creation fails', async () => {
      handleCreateConversationSubmit.mockImplementationOnce(
        () => () => Promise.reject(new Error('Offline'))
      )
      renderConversations()
      clickButton(LABELS.newConversation)
      const dialog = within(screen.getByRole('dialog'))
      fireEvent.change(dialog.getByLabelText('Topic'), { target: { value: 'Our park' } })
      fireEvent.change(dialog.getByLabelText('Description'), {
        target: { value: 'Where should paths go?' }
      })
      fireEvent.click(dialog.getByLabelText('Open for participation'))
      clickButton(LABELS.confirmCreate)
      expect(await screen.findByRole('alert')).toHaveTextContent(/could not create/i)
      expect(dialog.getByLabelText('Topic')).toHaveValue('Our park')
      expect(dialog.getByLabelText('Description')).toHaveValue('Where should paths go?')
      expect(dialog.getByLabelText('Open for participation')).not.toBeChecked()
      clickButton(LABELS.confirmCreate)
      await waitFor(() => expect(window.location.pathname).toBe('/m/synthCreated'))
      expect(handleCreateConversationSubmit).toHaveBeenLastCalledWith(expect.any(Function), {
        topic: 'Our park',
        description: 'Where should paths go?',
        is_active: false
      })
    })
  })

  describe('authentication', () => {
    it.each([
      ['the user is signed out', { isAuthenticated: false, isLoading: false }],
      ['authentication is loading', { isAuthenticated: false, isLoading: true }]
    ])('makes no requests while %s', (_label, auth) => {
      Object.assign(mockAuth, auth)

      renderConversations({ conversations: null, uid: SUPER_ADMIN_UID })

      expect(populateConversationsStore).not.toHaveBeenCalled()
      expect(global.fetch).not.toHaveBeenCalled()
    })

    it('waits for the auth ready event before requesting the list', () => {
      isAuthReady.mockReturnValue(false)
      renderConversations({ conversations: null })
      expect(populateConversationsStore).not.toHaveBeenCalled()

      isAuthReady.mockReturnValue(true)
      act(() => {
        window.dispatchEvent(new Event('polisAuthReady'))
      })

      expect(populateConversationsStore).toHaveBeenCalledTimes(1)
      expect(global.fetch).not.toHaveBeenCalled()
    })
  })

  describe('privileged list', () => {
    it('is neither offered to nor requested for a standard user', () => {
      renderConversations()

      expect(
        screen.queryByRole('button', { name: LABELS.allConversations })
      ).not.toBeInTheDocument()
      expect(screen.queryByLabelText(LABELS.ownerEmail)).not.toBeInTheDocument()
      expect(PolisNet.getAccessTokenSilentlySPA).not.toHaveBeenCalled()
      expect(global.fetch).not.toHaveBeenCalled()
    })

    it('is not requested for a super admin until selected', () => {
      renderConversations({ uid: SUPER_ADMIN_UID })

      expect(screen.getByRole('button', { name: LABELS.allConversations })).toBeInTheDocument()
      expect(visibleTopics()).not.toContain(NOT_OWNED.topic)
      expect(global.fetch).not.toHaveBeenCalled()
    })

    it('loads with the access token and default sort when a super admin selects it', async () => {
      openAllConversations()

      expect(await screen.findByText('owner@example.com')).toBeInTheDocument()
      expect(visibleTopics()).toEqual([NOT_OWNED.topic])
      expect(global.fetch).toHaveBeenCalledTimes(1)
      expect(global.fetch.mock.calls[0][1]).toMatchObject({
        method: 'GET',
        headers: { Authorization: 'Bearer test-token' }
      })

      const url = requestedUrl(0)
      expect(url.pathname).toBe('/api/v3/all_conversations')
      expect(url.searchParams.get('sort_by')).toBe('updated')
      expect(url.searchParams.get('sort_dir')).toBe('desc')
      expect(url.searchParams.has('owner_email')).toBe(false)
    })

    it('sends changed filters only when applied, starting from the first page', async () => {
      global.fetch.mockResolvedValueOnce(
        allConversationsResponse({ limit: 50, offset: 50, total: 120, hasMore: true })
      )
      openAllConversations()
      await screen.findByText('owner@example.com')

      fireEvent.change(screen.getByLabelText(LABELS.ownerEmail), {
        target: { value: 'example.com' }
      })
      expect(global.fetch).toHaveBeenCalledTimes(1)

      clickButton(LABELS.apply)

      await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(2))
      const { searchParams } = requestedUrl(1)
      expect(searchParams.get('owner_email')).toBe('example.com')
      expect(searchParams.get('offset')).toBe('0')
      expect(searchParams.get('limit')).toBe('50')
      expect(await screen.findByText('owner@example.com')).toBeInTheDocument()
    })

    it.each([
      ['a failed request', () => Promise.reject(new Error('Request failed'))],
      [
        'a refused request',
        () => Promise.resolve({ ok: false, status: 403, json: () => Promise.resolve({}) })
      ]
    ])('reports %s once and loads again only on retry', async (_label, respond) => {
      global.fetch.mockImplementationOnce(respond)
      openAllConversations()

      expect(await screen.findByRole('alert')).toHaveTextContent(LABELS.loadError)
      await settle()
      expect(global.fetch).toHaveBeenCalledTimes(1)

      clickButton(LABELS.retry)

      expect(await screen.findByText('owner@example.com')).toBeInTheDocument()
      expect(screen.queryByRole('alert')).not.toBeInTheDocument()
      await settle()
      expect(global.fetch).toHaveBeenCalledTimes(2)
    })
  })
})
