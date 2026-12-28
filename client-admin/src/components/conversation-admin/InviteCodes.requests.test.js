// Request equality for Invite Codes: the reads it sends on mount, on each filter
// and page, and the download, read at the transport, against edge's code.
import { act, fireEvent, screen, waitFor } from '@testing-library/react'
import { Route, Routes } from 'react-router'

import { ConversationDataProvider } from '../../util/conversation_data'
import { renderWithProviders } from '../../test-utils'
import { readBlob, recordDownloads, recordRequests, reply } from '../../test-request-recorder'
import InviteCodes from './InviteCodes'

const WAVES_READ = 'GET /api/v3/treevite/waves?conversation_id=convA'
const invitesRead = (extra = '', offset = 0) =>
  `GET /api/v3/treevite/invites?conversation_id=convA&limit=50&offset=${offset}${extra}`

const settle = (ms = 30) => act(() => new Promise((resolve) => setTimeout(resolve, ms)))

const page = (query) => {
  const offset = Number(new URLSearchParams(query).get('offset'))
  return {
    invites: [{ id: offset + 1, invite_code: `CODE${offset + 1}`, wave: 1, status: 0 }],
    pagination: { total: 120, limit: 50, offset, hasMore: offset + 50 < 120 }
  }
}

const renderCodes = (data = {}) =>
  renderWithProviders(
    <ConversationDataProvider>
      <InviteCodes />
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
      route: '/m/convA/invite-codes'
    }
  )

const MOUNT = [WAVES_READ, invitesRead(), invitesRead()]

describe('Invite Codes requests', () => {
  let net
  let respond

  beforeEach(() => {
    respond = (r) => {
      if (r.path === '/api/v3/treevite/waves') {
        return [
          { id: 7, wave: 1 },
          { id: 8, wave: 2 }
        ]
      }
      if (r.path === '/api/v3/treevite/invites') return page(r.query)
      return {}
    }
    net = recordRequests({ respond: (r) => respond(r) })
  })

  afterEach(() => net.restore())

  it('reads the waves, then the invites twice (two effects), on an enabled mount', async () => {
    renderCodes()
    await waitFor(() => expect(net.lines()).toEqual(MOUNT))
    await screen.findByText('CODE1')
    await settle()
    expect(net.lines()).toEqual(MOUNT)
    expect(net.requests.every((r) => r.auth === 'Bearer made-up-access-token')).toBe(true)
    expect(net.writes()).toEqual([])
  })

  it("reads the frame data's conversation, not the route's", async () => {
    renderWithProviders(
      <ConversationDataProvider>
        <Routes>
          <Route path="/m/:conversation_id/*" element={<InviteCodes />} />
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
        route: '/m/convB/invite-codes'
      }
    )
    await waitFor(() => expect(net.lines()).toEqual(MOUNT))
    await screen.findByText('CODE1')
    await settle()
    expect(net.lines()).toEqual(MOUNT)
  })

  it('sends nothing with Invite Tree off', async () => {
    renderCodes({ treevite_enabled: false })
    await settle()
    expect(net.requests).toEqual([])
  })

  it('reads once per filter change, with the wave row id and the status as numbers', async () => {
    renderCodes()
    await screen.findByText('CODE1')
    await screen.findByText('Wave 2')
    const [wave, status] = screen.getAllByRole('combobox')

    fireEvent.change(wave, { target: { value: '8' } })
    await waitFor(() => expect(net.lines()).toEqual([...MOUNT, invitesRead('&wave_id=8')]))

    fireEvent.change(status, { target: { value: '2' } })
    await waitFor(() =>
      expect(net.lines()).toEqual([
        ...MOUNT,
        invitesRead('&wave_id=8'),
        invitesRead('&wave_id=8&status=2')
      ])
    )

    fireEvent.click(screen.getByRole('button', { name: 'Clear Filters' }))
    await waitFor(() => expect(net.lines()).toHaveLength(MOUNT.length + 3))
    await settle()
    expect(net.lines().slice(MOUNT.length + 2)).toEqual([invitesRead()])
  })

  it('pages with the real pager, one read per page button, keeping the filter', async () => {
    renderCodes()
    await screen.findByText('CODE1')
    fireEvent.change(screen.getAllByRole('combobox')[1], { target: { value: '0' } })
    await waitFor(() => expect(net.lines()).toHaveLength(MOUNT.length + 1))
    await screen.findByText('CODE1')

    fireEvent.click(screen.getByRole('button', { name: 'Next' }))
    await screen.findByText('CODE51')
    fireEvent.click(screen.getByRole('button', { name: 'Last' }))
    await screen.findByText('CODE101')
    fireEvent.click(screen.getByRole('button', { name: 'Previous' }))
    await screen.findByText('CODE51')
    fireEvent.click(screen.getByRole('button', { name: 'First' }))
    await screen.findByText('CODE1')
    await settle()

    expect(net.lines().slice(MOUNT.length)).toEqual([
      invitesRead('&status=0'),
      invitesRead('&status=0', 50),
      invitesRead('&status=0', 100),
      invitesRead('&status=0', 50),
      invitesRead('&status=0', 0)
    ])
    expect(screen.getByText('Showing 1-50 of 120 items')).toBeInTheDocument()
  })

  it('downloads the CSV with one authenticated GET and saves its bytes under the file name', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const CSV = 'invite_code,wave\nMADEUP1,1\n'
    const base = respond
    respond = (r) => (r.path === '/api/v3/treevite/invites/csv' ? CSV : base(r))
    renderCodes()
    await screen.findByText('CODE1')
    net.clear()

    const downloads = recordDownloads()
    const iso = jest
      .spyOn(Date.prototype, 'toISOString')
      .mockReturnValue('2026-01-02T03:04:05.678Z')
    fireEvent.click(screen.getByRole('button', { name: 'Download CSV' }))
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))
    iso.mockRestore()
    await settle()
    downloads.restore()

    expect(net.lines()).toEqual(['GET /api/v3/treevite/invites/csv?conversation_id=convA'])
    expect(net.requests[0].auth).toBe('Bearer made-up-access-token')
    // Edge's path to its end: the reply's bytes as an object URL, an anchor in the
    // document named treevite_invites_<conversation>_<ISO time, : and . as ->.csv,
    // clicked once, removed, and the URL revoked; no alert. The save uses the
    // address made for this Blob, and that same address is revoked after it.
    const URL_1 = 'blob:made-up-download-1'
    expect(downloads.urls).toEqual([URL_1])
    expect(downloads.saved).toEqual([
      {
        href: URL_1,
        download: 'treevite_invites_convA_2026-01-02T03-04-05-678Z.csv',
        inDocument: true
      }
    ])
    expect(downloads.blobs).toHaveLength(1)
    expect(await readBlob(downloads.blobAt(URL_1))).toBe(CSV)
    expect(downloads.revoked).toEqual([URL_1])
    expect(downloads.events).toEqual([
      ['create', URL_1],
      ['save', URL_1],
      ['revoke', URL_1]
    ])
    expect(document.querySelectorAll('a[download]')).toHaveLength(0)
    expect(alert).not.toHaveBeenCalled()
    alert.mockRestore()
  })

  it('a double click on Download CSV sends one GET: the button is disabled from the first click', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const base = respond
    respond = (r) => (r.path === '/api/v3/treevite/invites/csv' ? 'invite_code\n' : base(r))
    renderCodes()
    await screen.findByText('CODE1')
    net.clear()
    const downloads = recordDownloads()
    const button = screen.getByRole('button', { name: 'Download CSV' })
    fireEvent.click(button)
    expect(button).toBeDisabled()
    fireEvent.click(button)
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))
    await settle()
    downloads.restore()
    expect(net.lines()).toEqual(['GET /api/v3/treevite/invites/csv?conversation_id=convA'])
    expect(downloads.saved).toHaveLength(1)
    expect(button).toBeEnabled()
    expect(alert).not.toHaveBeenCalled()
    alert.mockRestore()
  })

  it('repeats a refused invites read once, as the network helper does on 403', async () => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    jest.spyOn(console, 'warn').mockImplementation(() => {})
    respond = (r) =>
      r.path === '/api/v3/treevite/waves' ? [] : reply(403, { error: 'polis_err_made_up' })
    renderCodes()
    await waitFor(() => expect(net.lines()).toHaveLength(5), { timeout: 3000 })
    await settle(700)
    expect(net.lines()).toEqual([
      WAVES_READ,
      invitesRead(),
      invitesRead(),
      invitesRead(),
      invitesRead()
    ])
    expect(await screen.findByText(/polis_err_made_up/)).toBeInTheDocument()
    console.error.mockRestore()
    console.warn.mockRestore()
  })
})
