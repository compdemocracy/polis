// Request equality for Participants: the two settings PUTs (edge's whole-object
// PUT of the conversation as the screen holds it, with the one field changed),
// the list reads and downloads, read at the transport, against edge's code.
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes } from 'react-router'

import { ConversationDataProvider } from '../../util/conversation_data'
import { renderWithProviders } from '../../test-utils'
import {
  deferred,
  readBlob,
  recordDownloads,
  recordRequests,
  reply
} from '../../test-request-recorder'
import ParticipantManagement from './ParticipantManagement'

const STORED = {
  conversation_id: 'convA',
  topic: 'A made-up topic',
  is_active: true,
  use_xid_whitelist: false,
  xid_required: false,
  treevite_enabled: false,
  loading: false,
  error: null,
  optimistic: 0
}

const XIDS_READ = (offset = 0) => `GET /api/v3/xids?conversation_id=convA&limit=50&offset=${offset}`
const ALLOW_READ = 'GET /api/v3/xidAllowList?conversation_id=convA&limit=50&offset=0'

const settle = (ms = 30) => act(() => new Promise((resolve) => setTimeout(resolve, ms)))

const inUsePage = (query) => {
  const offset = Number(new URLSearchParams(query).get('offset'))
  return {
    xids: [{ pid: offset + 1, xid: `in-use-${offset + 1}`, vote_count: 3 }],
    pagination: { total: 120, limit: 50, offset, hasMore: offset + 50 < 120 }
  }
}

const renderPage = (data = {}) =>
  renderWithProviders(
    <ConversationDataProvider>
      <ParticipantManagement />
    </ConversationDataProvider>,
    { preloadedState: { conversationData: { ...STORED, ...data } }, route: '/m/convA/participants' }
  )

describe('Participants requests', () => {
  let net
  let respond

  beforeEach(() => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    respond = (r) => {
      if (r.path === '/api/v3/xids') return inUsePage(r.query)
      if (r.path === '/api/v3/xidAllowList') {
        return {
          xids: [
            { pid: null, xid: 'allow-1' },
            { pid: 2, xid: 'allow-2' }
          ],
          pagination: { total: 2, limit: 50, offset: 0, hasMore: false }
        }
      }
      if (r.method === 'PUT' && r.path === '/api/v3/conversations') return { ...r.body }
      return {}
    }
    net = recordRequests({ respond: (r) => respond(r) })
  })

  afterEach(() => {
    net.restore()
    console.error.mockRestore()
  })

  it('reads the XIDs in use once on mount, and nothing else', async () => {
    renderPage()
    await screen.findByText('in-use-1')
    await settle()
    expect(net.lines()).toEqual([XIDS_READ()])
    expect(net.requests[0].auth).toBe('Bearer made-up-access-token')
  })

  it.each([
    ['Use XID Allow List on', {}, 'use_xid_whitelist', true],
    [
      'Use XID Allow List off',
      { use_xid_whitelist: true, xid_required: true },
      'use_xid_whitelist',
      false
    ],
    ['XID Required on', {}, 'xid_required', true],
    ['XID Required off', { xid_required: true }, 'xid_required', false]
  ])(
    '%s sends one PUT of the whole conversation with that field',
    async (_n, data, field, value) => {
      renderPage(data)
      await screen.findByText('in-use-1')
      net.clear()

      fireEvent.click(screen.getByTestId(field))
      await waitFor(() => expect(net.writes()).toHaveLength(1))
      const [put] = net.writes()
      const expected = Object.assign({}, { ...STORED, ...data }, { [field]: value })
      expect(put.method).toBe('PUT')
      expect(put.path).toBe('/api/v3/conversations')
      expect(put.query).toBe('')
      expect(put.auth).toBe('Bearer made-up-access-token')
      expect(Object.keys(put.body)).toEqual(Object.keys(expected))
      expect(put.rawBody).toBe(JSON.stringify(expected))

      await waitFor(() => expect(screen.getByTestId(field).checked).toBe(value))
      await settle()
      expect(net.requests).toHaveLength(1)
    }
  )

  it('disables XID Required only for a stored allow list setting that is on', async () => {
    renderPage({ use_xid_whitelist: true })
    await screen.findByText('in-use-1')
    expect(screen.getByTestId('xid_required')).toBeDisabled()
    expect(screen.getByText('Required because XID Allow List is enabled.')).toBeInTheDocument()
    // A browser does not activate a disabled checkbox (jsdom does, so no click here).
    await settle()
    expect(net.writes()).toEqual([])
  })

  it('leaves XID Required enabled while an allow list PUT is held, and its PUT carries the stored list setting', async () => {
    const held = deferred()
    respond = (r) => (r.method === 'PUT' ? held.promise : inUsePage(r.query))
    renderPage()
    await screen.findByText('in-use-1')
    net.clear()

    fireEvent.click(screen.getByTestId('use_xid_whitelist'))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expect(screen.getByTestId('xid_required')).not.toBeDisabled()
    expect(screen.getByTestId('xid_required')).not.toBeChecked()
    expect(screen.queryByText('Required because XID Allow List is enabled.')).toBeNull()

    fireEvent.click(screen.getByTestId('xid_required'))
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    const pending = Object.assign({}, STORED, { loading: true, error: null })
    expect(net.writes()[1].rawBody).toBe(
      JSON.stringify(Object.assign({}, pending, { xid_required: true }))
    )
    await act(async () => held.resolve({ ...STORED }))
  })

  it('sends the same requested value twice for two clicks with the reply held', async () => {
    const held = deferred()
    respond = (r) => (r.method === 'PUT' ? held.promise : inUsePage(r.query))
    renderPage()
    await screen.findByText('in-use-1')
    net.clear()

    fireEvent.click(screen.getByTestId('use_xid_whitelist'))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    fireEvent.click(screen.getByTestId('use_xid_whitelist'))
    await waitFor(() => expect(net.writes()).toHaveLength(2))

    const first = Object.assign({}, STORED, { use_xid_whitelist: true })
    const second = Object.assign(
      {},
      STORED,
      { loading: true, error: null },
      { use_xid_whitelist: true }
    )
    expect(net.writes().map((w) => w.rawBody)).toEqual([
      JSON.stringify(first),
      JSON.stringify(second)
    ])
    await act(async () => held.resolve({ ...STORED, use_xid_whitelist: true }))
  })

  it('shows a 409 refusal under the switch with no further request', async () => {
    respond = (r) =>
      r.method === 'PUT'
        ? reply(409, { error: 'polis_err_xid_whitelist_fixed_after_start', status: 409 })
        : inUsePage(r.query)
    renderPage()
    await screen.findByText('in-use-1')
    net.clear()

    fireEvent.click(screen.getByTestId('use_xid_whitelist'))
    expect(await screen.findByTestId('use_xid_whitelist_error')).toHaveTextContent(
      "This setting can't change once participants have joined."
    )
    await settle()
    expect(net.lines()).toEqual(['PUT /api/v3/conversations'])
    expect(screen.getByTestId('use_xid_whitelist')).not.toBeChecked()
  })

  it('shows tabs with no counts, reads the allow list when its tab opens and again on each return', async () => {
    renderPage()
    await screen.findByText('in-use-1')
    const tabs = () => screen.getAllByRole('button', { name: /XIDs in Use|XIDs Allowed/ })
    expect(tabs().map((b) => b.textContent)).toEqual(['XIDs in Use', 'XIDs Allowed'])

    fireEvent.click(screen.getByRole('button', { name: 'XIDs Allowed' }))
    await screen.findByText('allow-2')
    expect(net.lines()).toEqual([XIDS_READ(), ALLOW_READ])
    expect(tabs().map((b) => b.textContent)).toEqual(['XIDs in Use', 'XIDs Allowed'])
    expect(screen.getByText('allow-1').closest('tr').cells[0].textContent).toBe('—')

    fireEvent.click(screen.getByRole('button', { name: 'XIDs in Use' }))
    await screen.findByText('in-use-1')
    await settle()
    expect(net.lines()).toEqual([XIDS_READ(), ALLOW_READ])

    fireEvent.click(screen.getByRole('button', { name: 'XIDs Allowed' }))
    await waitFor(() => expect(net.lines()).toEqual([XIDS_READ(), ALLOW_READ, ALLOW_READ]))
  })

  it('pages the XIDs in use with the real pager, one read per page', async () => {
    renderPage()
    await screen.findByText('in-use-1')
    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await screen.findByText('in-use-51')
    fireEvent.click(screen.getByRole('button', { name: 'Last' }))
    await screen.findByText('in-use-101')
    await settle()
    expect(net.lines()).toEqual([XIDS_READ(), XIDS_READ(50), XIDS_READ(100)])
  })

  it("reads the frame data's conversation, not the route's, for both lists", async () => {
    renderWithProviders(
      <ConversationDataProvider>
        <Routes>
          <Route path="/m/:conversation_id/*" element={<ParticipantManagement />} />
        </Routes>
      </ConversationDataProvider>,
      { preloadedState: { conversationData: { ...STORED } }, route: '/m/convB/participants' }
    )
    await screen.findByText('in-use-1')
    fireEvent.click(screen.getByRole('button', { name: 'XIDs Allowed' }))
    await screen.findByText('allow-2')
    await settle()
    expect(net.lines()).toEqual([XIDS_READ(), ALLOW_READ])
  })

  it('a double click on either Download CSV sends one GET: each button is disabled from the first click', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const base = respond
    respond = (r) => (r.path.endsWith('/csv') ? 'xid\n' : base(r))
    renderPage()
    await screen.findByText('in-use-1')
    net.clear()
    const downloads = recordDownloads()
    let button = screen.getByRole('button', { name: 'Download CSV' })
    fireEvent.click(button)
    expect(button).toBeDisabled()
    fireEvent.click(button)
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))
    await settle()
    fireEvent.click(screen.getByRole('button', { name: 'XIDs Allowed' }))
    await screen.findByText('allow-2')
    button = screen.getByRole('button', { name: 'Download CSV' })
    fireEvent.click(button)
    expect(button).toBeDisabled()
    fireEvent.click(button)
    await waitFor(() => expect(downloads.revoked).toHaveLength(2))
    await settle()
    downloads.restore()
    expect(net.lines()).toEqual([
      'GET /api/v3/xids/csv?conversation_id=convA',
      ALLOW_READ,
      'GET /api/v3/xidAllowList/csv?conversation_id=convA'
    ])
    expect(downloads.saved).toHaveLength(2)
    expect(alert).not.toHaveBeenCalled()
    alert.mockRestore()
  })

  it('downloads each list with one authenticated GET and saves its bytes under the file name', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const IN_USE_CSV = 'pid,xid\n1,in-use-1\n'
    const ALLOW_CSV = 'xid\nallow-1\nallow-2\n'
    const base = respond
    respond = (r) =>
      r.path === '/api/v3/xids/csv'
        ? IN_USE_CSV
        : r.path === '/api/v3/xidAllowList/csv'
          ? ALLOW_CSV
          : base(r)
    renderPage()
    await screen.findByText('in-use-1')
    net.clear()
    const downloads = recordDownloads()
    const iso = jest
      .spyOn(Date.prototype, 'toISOString')
      .mockReturnValue('2026-01-02T03:04:05.678Z')
    fireEvent.click(screen.getByRole('button', { name: 'Download CSV' }))
    await waitFor(() => expect(net.requests).toHaveLength(1))
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))

    fireEvent.click(screen.getByRole('button', { name: 'XIDs Allowed' }))
    await screen.findByText('allow-2')
    fireEvent.click(screen.getByRole('button', { name: 'Download CSV' }))
    await waitFor(() => expect(net.requests).toHaveLength(3))
    await waitFor(() => expect(downloads.revoked).toHaveLength(2))
    iso.mockRestore()
    await settle()
    downloads.restore()
    expect(net.lines()).toEqual([
      'GET /api/v3/xids/csv?conversation_id=convA',
      ALLOW_READ,
      'GET /api/v3/xidAllowList/csv?conversation_id=convA'
    ])
    expect(net.requests.every((r) => r.auth === 'Bearer made-up-access-token')).toBe(true)
    // Edge's path to its end for each list: the reply's bytes as an object URL, an
    // anchor in the document named <list>_<conversation>_<ISO time, : and . as ->.csv,
    // clicked once, removed, and the URL revoked; no alert. Each Blob has its own
    // address: each save uses the one made for its own list's bytes, and that same
    // address is revoked after its save, before the next list's Blob is made.
    const [IN_USE_URL, ALLOW_URL] = ['blob:made-up-download-1', 'blob:made-up-download-2']
    expect(downloads.urls).toEqual([IN_USE_URL, ALLOW_URL])
    expect(downloads.saved).toEqual([
      {
        href: IN_USE_URL,
        download: 'xids_in_use_convA_2026-01-02T03-04-05-678Z.csv',
        inDocument: true
      },
      {
        href: ALLOW_URL,
        download: 'xid_allow_list_convA_2026-01-02T03-04-05-678Z.csv',
        inDocument: true
      }
    ])
    expect(await Promise.all(downloads.blobs.map(readBlob))).toEqual([IN_USE_CSV, ALLOW_CSV])
    expect(await readBlob(downloads.blobAt(IN_USE_URL))).toBe(IN_USE_CSV)
    expect(await readBlob(downloads.blobAt(ALLOW_URL))).toBe(ALLOW_CSV)
    expect(downloads.revoked).toEqual([IN_USE_URL, ALLOW_URL])
    expect(downloads.events).toEqual([
      ['create', IN_USE_URL],
      ['save', IN_USE_URL],
      ['revoke', IN_USE_URL],
      ['create', ALLOW_URL],
      ['save', ALLOW_URL],
      ['revoke', ALLOW_URL]
    ])
    expect(document.querySelectorAll('a[download]')).toHaveLength(0)
    expect(alert).not.toHaveBeenCalled()
    alert.mockRestore()
  })
})
