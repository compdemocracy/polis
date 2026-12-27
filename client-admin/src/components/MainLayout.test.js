import { act, fireEvent, render, screen, within } from '@testing-library/react'
import { configureStore } from '@reduxjs/toolkit'
import { AuthContext } from 'react-oidc-context'
import { Provider } from 'react-redux'
import { MemoryRouter, Route, Routes } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import * as authUtils from '../util/auth'
import * as conversationUtils from '../util/conversation_data'
import theme from '../theme'
import ConversationAdminContainer from './conversation-admin/index'
import MainLayout from './MainLayout'
import { opsGet } from './ops/opsApi'
import { fetchOpsAccess, resetOpsAccessForTests } from './ops/useOpsAccess'

jest.mock('./ops/opsApi', () => ({ opsGet: jest.fn() }))
jest.mock('../actions', () => ({
  populateConversationDataStore: () => ({ type: 'LOAD' }),
  resetMetadataStore: () => ({ type: 'RESET' })
}))
jest.mock('./conversation-admin/ConversationConfig', () => () => 'Settings content')
jest.mock('./conversation-admin/BYODConfig', () => () => null)
jest.mock('./conversation-admin/stats', () => () => null)
jest.mock('./conversation-admin/InviteCodes', () => () => null)
jest.mock('./conversation-admin/InviteTree', () => () => null)
jest.mock('./conversation-admin/comment-moderation/', () => () => null)
jest.mock('./conversation-admin/ParticipantManagement', () => () => null)
jest.mock('./conversation-admin/report/Reports', () => () => null)
jest.mock('./conversation-admin/ShareAndEmbed', () => () => null)
jest.mock('./conversation-admin/topic-moderation/', () => () => null)

const state = { conversationData: { loading: false }, user: {} }
const auth = { isAuthenticated: true, isLoading: false, error: null }
const loaded = { conversation_id: 'example', topic: 'Example', is_active: true, loading: false }
let conversation

const tree = (path, store) => (
  <ThemeUIProvider theme={theme}>
    <AuthContext.Provider value={auth}>
      <Provider store={store}>
        <MemoryRouter initialEntries={[path]}>
          <Routes>
            <Route element={<MainLayout />}>
              <Route path="/m/:conversation_id/*" element={<ConversationAdminContainer />} />
              <Route path="*" element={<p>Page content</p>} />
            </Route>
          </Routes>
        </MemoryRouter>
      </Provider>
    </AuthContext.Provider>
  </ThemeUIProvider>
)

const renderAt = async (path, opsStatus = 404) => {
  opsGet.mockResolvedValue({ status: opsStatus, body: { ops: opsStatus === 200, pages: [] } })
  const store = configureStore({ reducer: () => state })
  const { rerender } = render(tree(path, store))
  await act(async () => {
    await fetchOpsAccess()
  })
  return () => rerender(tree(path, store))
}

const currentIn = (name) =>
  Array.from(
    screen.getByRole('navigation', { name }).querySelectorAll('[aria-current="page"]'),
    (link) => link.textContent
  )

beforeEach(() => {
  resetOpsAccessForTests()
  conversation = { ...loaded, loading: true }
  jest.spyOn(authUtils, 'useUser').mockReturnValue({ user: { uid: 1 } })
  jest.spyOn(conversationUtils, 'useConversationData').mockImplementation(() => conversation)
})

afterEach(() => jest.restoreAllMocks())

it.each([
  ['/', 'Conversations'],
  ['/conversations', 'Conversations'],
  ['/integrate', 'Integrate'],
  ['/account', 'Account'],
  ['/home/about', 'About'],
  ['/ops/usage/activity', 'Operations']
])('marks only the matching primary link on %s', async (path, label) => {
  await renderAt(path, 200)
  expect(currentIn('Primary')).toEqual([label])
  const inShell = screen.getByText('Page content').closest('.admin-shell') !== null
  expect(inShell).toBe(!['About', 'Operations'].includes(label))
})

it.each([
  ['/m/example', 'Configure'],
  ['/m/example/comments/accepted', 'Moderate']
])('marks only the matching conversation link on %s', async (path, label) => {
  await renderAt(path)
  expect(currentIn('Conversation')).toEqual([label])
  expect(currentIn('Primary')).toEqual([])
})

it.each([403, 404])('hides Operations when access answers %s', async (status) => {
  await renderAt('/', status)
  expect(screen.queryByText('Operations')).not.toBeInTheDocument()
})

it('opens the dashboard menu and dismisses it by keyboard, focus and pointer', async () => {
  await renderAt('/m/example', 200)
  const toggle = screen.getByText('Account', { selector: 'summary' })
  const menu = toggle.closest('details')
  const focus = jest.spyOn(toggle, 'focus')
  expect(menu.open).toBe(false)
  fireEvent.click(toggle)
  expect(menu.open).toBe(true)
  const link = within(menu).getByRole('link', { name: 'Operations' })
  expect(link).toHaveAttribute('href', '/ops')
  fireEvent.focusIn(link)
  expect(menu.open).toBe(true)
  fireEvent.keyDown(link, { key: 'Escape' })
  expect(menu.open).toBe(false)
  expect(focus).toHaveBeenCalledTimes(1)
  for (const leave of [fireEvent.focusIn, fireEvent.pointerDown]) {
    menu.open = true
    leave(screen.getByRole('link', { name: 'Sign out' }))
    expect(menu.open).toBe(false)
  }
})

it.each([true, false])('reveals the conversation only when permitted: %s', async (permitted) => {
  jest.spyOn(authUtils, 'checkConvoPermissions').mockReturnValue(permitted)
  const update = await renderAt('/m/example')
  expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'true')
  expect(screen.queryByText('Example')).not.toBeInTheDocument()
  conversation = loaded
  update()
  expect(screen.getByRole('main')).toHaveAttribute('aria-busy', 'false')
  expect(screen.queryAllByText(/^(Example|Open|Settings content)$/)).toHaveLength(permitted ? 3 : 0)
  expect(screen.queryAllByRole('alert')).toHaveLength(permitted ? 0 : 1)
})
