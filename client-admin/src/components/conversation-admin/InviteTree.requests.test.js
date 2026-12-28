// Request equality for Invite Tree: every request the screen sends, read at the
// transport, against edge's code (POST /api/v3/treevite/waves with
// conversation_id and only the nonblank counts and parent, as numbers).
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes } from 'react-router'

import { ConversationDataProvider } from '../../util/conversation_data'
import { renderWithProviders } from '../../test-utils'
import { deferred, recordRequests, reply } from '../../test-request-recorder'
import InviteTree from './InviteTree'

const WAVES_READ = 'GET /api/v3/treevite/waves?conversation_id=convA'
const WAVES = [
  { id: 11, wave: 1, parent_wave: 0, invites_per_user: 2, owner_invites: 5, size: 12 },
  { id: 12, wave: 2, parent_wave: 1, invites_per_user: 3, owner_invites: 0, size: 36 }
]

const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 30)))

const renderTree = (data = {}) =>
  renderWithProviders(
    <ConversationDataProvider>
      <InviteTree />
    </ConversationDataProvider>,
    {
      preloadedState: {
        conversationData: {
          conversation_id: 'convA',
          treevite_enabled: true,
          loading: false,
          error: null,
          ...data
        }
      },
      route: '/m/convA/invite-tree'
    }
  )

const counts = () => screen.getAllByRole('spinbutton')
const parentSelect = () => screen.getByRole('combobox')
const createButton = () => screen.getByRole('button', { name: /Create wave|Creating/i })

const fill = ({ ipu = '', owner = '', parent = '' }) => {
  if (ipu !== '') fireEvent.change(counts()[0], { target: { value: ipu } })
  if (owner !== '') fireEvent.change(counts()[1], { target: { value: owner } })
  if (parent !== '') fireEvent.change(parentSelect(), { target: { value: parent } })
}

describe('Invite Tree requests', () => {
  let net
  let respond

  beforeEach(() => {
    respond = (r) => {
      if (r.method === 'GET' && r.path === '/api/v3/treevite/waves') return WAVES
      if (r.method === 'POST' && r.path === '/api/v3/treevite/waves') {
        return { wave: 3, invites_created: 7 }
      }
      return {}
    }
    net = recordRequests({ respond: (r) => respond(r) })
  })

  afterEach(() => net.restore())

  it('reads the waves once on a mount with Invite Tree on, with the token', async () => {
    renderTree()
    await waitFor(() => expect(net.lines()).toEqual([WAVES_READ]))
    await settle()
    expect(net.lines()).toEqual([WAVES_READ])
    expect(net.requests[0].auth).toBe('Bearer made-up-access-token')
  })

  it("uses the frame data's conversation, not the route's, for the read and the create", async () => {
    renderWithProviders(
      <ConversationDataProvider>
        <Routes>
          <Route path="/m/:conversation_id/*" element={<InviteTree />} />
        </Routes>
      </ConversationDataProvider>,
      {
        preloadedState: {
          conversationData: {
            conversation_id: 'convA',
            treevite_enabled: true,
            loading: false,
            error: null
          }
        },
        route: '/m/convB/invite-tree'
      }
    )
    await waitFor(() => expect(net.lines()).toEqual([WAVES_READ]))
    await settle()
    fill({ ipu: '2' })
    fireEvent.click(createButton())
    await waitFor(() => expect(net.lines()).toHaveLength(3))
    await settle()
    expect(net.lines()).toEqual([WAVES_READ, 'POST /api/v3/treevite/waves', WAVES_READ])
    expect(net.writes()[0].rawBody).toBe(
      JSON.stringify({ conversation_id: 'convA', invites_per_user: 2 })
    )
  })

  it('sends nothing with Invite Tree off', async () => {
    renderTree({ treevite_enabled: false })
    await settle()
    expect(net.requests).toEqual([])
  })

  it.each([
    ['per-user count, Latest', { ipu: '5' }, { conversation_id: 'convA', invites_per_user: 5 }],
    ['owner count, Latest', { owner: '10' }, { conversation_id: 'convA', owner_invites: 10 }],
    [
      'both counts, Root',
      { ipu: '5', owner: '10', parent: '0' },
      { conversation_id: 'convA', invites_per_user: 5, owner_invites: 10, parent_wave: 0 }
    ],
    [
      'per-user count, wave 2',
      { ipu: '3', parent: '2' },
      { conversation_id: 'convA', invites_per_user: 3, parent_wave: 2 }
    ],
    [
      'a zero count is sent when typed',
      { ipu: '0', owner: '4' },
      { conversation_id: 'convA', invites_per_user: 0, owner_invites: 4 }
    ],
    ['a positive fraction', { ipu: '0.5' }, { conversation_id: 'convA', invites_per_user: 0.5 }],
    [
      'a negative count beside a positive one',
      { ipu: '-3', owner: '2' },
      { conversation_id: 'convA', invites_per_user: -3, owner_invites: 2 }
    ],
    [
      'a count past the input maximum',
      { ipu: '1001' },
      { conversation_id: 'convA', invites_per_user: 1001 }
    ]
  ])("Create wave with %s posts exactly edge's body", async (_name, values, expected) => {
    renderTree()
    await waitFor(() => expect(net.lines()).toEqual([WAVES_READ]))
    await screen.findByText('Wave 2')

    fill(values)
    fireEvent.click(createButton())

    await waitFor(() =>
      expect(net.lines()).toEqual([WAVES_READ, 'POST /api/v3/treevite/waves', WAVES_READ])
    )
    const [post] = net.writes()
    expect(post.query).toBe('')
    expect(post.auth).toBe('Bearer made-up-access-token')
    expect(Object.keys(post.body)).toEqual(Object.keys(expected))
    expect(post.rawBody).toBe(JSON.stringify(expected))
    await settle()
    expect(net.writes()).toHaveLength(1)
  })

  it.each([
    ['both blank', {}],
    ['a zero per-user count', { ipu: '0' }],
    ['two zeros', { ipu: '0', owner: '0' }],
    ['a negative count alone', { ipu: '-1' }]
  ])('sends nothing with %s: Create wave is disabled', async (_name, values) => {
    renderTree()
    await waitFor(() => expect(net.lines()).toEqual([WAVES_READ]))
    fill(values)
    expect(createButton()).toBeDisabled()
    fireEvent.click(createButton())
    await settle()
    expect(net.writes()).toEqual([])
  })

  it('posts while the waves read is still outstanding', async () => {
    const read = deferred()
    respond = (r) => (r.method === 'GET' ? read.promise : { wave: 1, invites_created: 2 })
    renderTree()
    await waitFor(() => expect(net.lines()).toEqual([WAVES_READ]))

    fill({ ipu: '2' })
    expect(createButton()).not.toBeDisabled()
    fireEvent.click(createButton())
    // The POST goes out while the first read is still held.
    await waitFor(() =>
      expect(net.lines().slice(0, 2)).toEqual([WAVES_READ, 'POST /api/v3/treevite/waves'])
    )
    expect(net.writes()[0].rawBody).toBe(
      JSON.stringify({ conversation_id: 'convA', invites_per_user: 2 })
    )
    await act(async () => read.resolve([]))
  })

  it('keeps the counts and parent editable during the POST and after it, and a second click posts again', async () => {
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? WAVES : post.promise)
    renderTree()
    await screen.findByText('Wave 2')

    fill({ ipu: '5', parent: '1' })
    fireEvent.click(createButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expect(counts()[0]).not.toBeDisabled()
    expect(counts()[1]).not.toBeDisabled()
    expect(parentSelect()).not.toBeDisabled()
    expect(createButton()).toBeDisabled()

    await act(async () => post.resolve({ wave: 3, invites_created: 10 }))
    await waitFor(() => expect(net.lines()).toHaveLength(3))
    await waitFor(() => expect(createButton()).not.toBeDisabled())
    expect(counts()[0]).toHaveValue(5)
    expect(parentSelect()).toHaveValue('1')

    respond = (r) => (r.method === 'GET' ? WAVES : { wave: 4, invites_created: 10 })
    fireEvent.click(createButton())
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    const expected = JSON.stringify({
      conversation_id: 'convA',
      invites_per_user: 5,
      parent_wave: 1
    })
    expect(net.writes().map((w) => w.rawBody)).toEqual([expected, expected])
  })

  it('sends one POST for a double click', async () => {
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? WAVES : post.promise)
    renderTree()
    await screen.findByText('Wave 2')

    fill({ owner: '3' })
    fireEvent.click(createButton())
    fireEvent.click(createButton())
    await settle()
    expect(net.writes()).toHaveLength(1)
    await act(async () => post.resolve({ wave: 3, invites_created: 3 }))
    await waitFor(() => expect(net.lines()).toHaveLength(3))
  })

  it('shows a refused create and does not reread the waves', async () => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    jest.spyOn(console, 'warn').mockImplementation(() => {})
    respond = (r) => (r.method === 'GET' ? WAVES : reply(403, { error: 'polis_err_made_up' }))
    renderTree()
    await screen.findByText('Wave 2')

    fill({ ipu: '1' })
    fireEvent.click(createButton())
    await screen.findByText(/polis_err_made_up/)
    await settle()
    expect(net.lines()).toEqual([WAVES_READ, 'POST /api/v3/treevite/waves'])
    console.error.mockRestore()
    console.warn.mockRestore()
  })
})
