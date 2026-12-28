// Request equality for the Distribute screen, read at the transport with the
// shared request recorder. Distribute writes nothing. Its reads are edge's
// (ConversationHasCommentsCheck and ParticipantXids): on a settled mount, the
// three comment queues are read twice and GET /api/v3/conversationUuid is sent
// twice; the XID download is one authenticated GET of the CSV. Locators are
// edge's roles and ids, so this runs against edge's components too.
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { MemoryRouter, Route, Routes } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import rootReducer from '../../reducers'
import strings from '../../strings/strings'
import { ConversationDataProvider } from '../../util/conversation_data'
import { readBlob, recordDownloads, recordRequests } from '../../test-request-recorder'
import ShareAndEmbed from './ShareAndEmbed'
import theme from '../../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => ({ isLoading: false, isAuthenticated: true })
}))

const TOKEN = 'Bearer made-up-access-token'
const COMMENT_READS = [0, 1, -1].map(
  (mod) =>
    `GET /api/v3/comments?moderation=true&include_voting_patterns=false&mod=${mod}&conversation_id=convA&limit=50&offset=0`
)
const UUID_READ = 'GET /api/v3/conversationUuid?conversation_id=convA'
const XID_CSV = 'xid,pid\nmade-up,1\n'

let net
let queues

beforeEach(() => {
  queues = { 0: [], 1: [{ tid: 1, txt: 'A made-up comment' }], '-1': [] }
  net = recordRequests({
    respond: (r) => {
      if (r.path === '/api/v3/comments') {
        return queues[new URLSearchParams(r.query).get('mod')]
      }
      if (r.path === '/api/v3/conversationUuid') return { conversation_uuid: 'made-up-uuid' }
      if (r.path === '/api/v3/xid/made-up-uuid-xid.csv') return XID_CSV
      return {}
    }
  })
})

afterEach(() => {
  net.restore()
  jest.restoreAllMocks()
})

const settle = () =>
  act(async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve()
  })

// One save, to its end: the reply's bytes as the one Blob, saved from an anchor
// in the document under edge's file name at the address made for that Blob, and
// that same address revoked after the save.
const expectOneSave = async (downloads) => {
  const URL_1 = 'blob:made-up-download-1'
  expect(downloads.urls).toEqual([URL_1])
  expect(downloads.saved).toEqual([
    {
      href: URL_1,
      download: expect.stringMatching(/^\d{4}-\d{2}-\d{2}-\d{4}-convA-xid\.csv$/),
      inDocument: true
    }
  ])
  expect(downloads.blobs).toHaveLength(1)
  expect(await readBlob(downloads.blobAt(URL_1))).toBe(XID_CSV)
  expect(downloads.revoked).toEqual([URL_1])
  expect(downloads.events).toEqual([
    ['create', URL_1],
    ['save', URL_1],
    ['revoke', URL_1]
  ])
}

const renderShare = async (conversationData = {}) => {
  const store = configureStore({
    reducer: rootReducer,
    preloadedState: {
      conversationData: {
        conversation_id: 'convA',
        strict_moderation: false,
        treevite_enabled: false,
        parent_url: null,
        loading: false,
        error: null,
        ...conversationData
      }
    },
    middleware: (getDefault) => getDefault({ serializableCheck: false, immutableCheck: false })
  })
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <ConversationDataProvider>
          <MemoryRouter initialEntries={['/m/convA/share']}>
            <Routes>
              <Route path="/m/:conversation_id/share" element={<ShareAndEmbed />} />
            </Routes>
          </MemoryRouter>
        </ConversationDataProvider>
      </Provider>
    </ThemeUIProvider>
  )
  await waitFor(() => expect(net.requests.length).toBeGreaterThanOrEqual(8))
  await settle()
}

describe('Distribute: requests', () => {
  it('a settled mount reads the three queues twice and the UUID twice, and writes nothing', async () => {
    await renderShare()
    expect([...net.lines()].sort()).toEqual(
      [...COMMENT_READS, ...COMMENT_READS, UUID_READ, UUID_READ].sort()
    )
    expect(net.requests.every((r) => r.auth === TOKEN)).toBe(true)
    expect(net.writes()).toHaveLength(0)
    // Both UUID reads are bodiless GETs, as edge's polisGet sends them.
    const uuidReads = net.requests.filter((r) => r.path === '/api/v3/conversationUuid')
    expect(uuidReads).toHaveLength(2)
    for (const r of uuidReads) {
      expect(r.method).toBe('GET')
      expect(r.query).toBe('?conversation_id=convA')
      expect(r.rawBody).toBeNull()
      expect(r.body).toBeNull()
      expect(r.auth).toBe(TOKEN)
    }
  })

  it('clicks on the texts and the links send nothing', async () => {
    await renderShare()
    net.clear()
    const page = document.body
    // The file name is part of the download button, so text inside a button is
    // not inert: the download's own tests below click it.
    for (const el of page.querySelectorAll('h3, h6, span, p, pre, code, li')) {
      if (!el.closest('button')) fireEvent.click(el)
    }
    await settle()
    expect(net.requests).toHaveLength(0)
  })

  it("the XID download is one authenticated GET of the CSV, saved under edge's file name", async () => {
    await renderShare()
    net.clear()
    const downloads = recordDownloads()
    fireEvent.click(await screen.findByRole('button'))
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))
    await settle()
    downloads.restore()
    expect(net.lines()).toEqual(['GET /api/v3/xid/made-up-uuid-xid.csv'])
    expect(net.requests[0].auth).toBe(TOKEN)
    expect(net.requests[0].rawBody).toBeNull()
    await expectOneSave(downloads)
    expect(net.writes()).toHaveLength(0)
  })

  it('a click on the file name is the same download: one authenticated GET of the CSV, one save', async () => {
    await renderShare()
    net.clear()
    const downloads = recordDownloads()
    const filename = screen.getByText(/-convA-xid\.csv$/)
    expect(screen.getByRole('button')).toContainElement(filename)
    fireEvent.click(filename)
    await waitFor(() => expect(downloads.revoked).toHaveLength(1))
    await settle()
    downloads.restore()
    expect(net.lines()).toEqual(['GET /api/v3/xid/made-up-uuid-xid.csv'])
    expect(net.requests[0].auth).toBe(TOKEN)
    expect(net.requests[0].rawBody).toBeNull()
    await expectOneSave(downloads)
    expect(net.writes()).toHaveLength(0)
  })

  it('in a strict conversation with only unmoderated comments, the warning is above the link', async () => {
    queues = { 0: [{ tid: 1, txt: 'A made-up comment' }], 1: [], '-1': [] }
    await renderShare({ strict_moderation: true })
    const warning = screen.getByText(strings('share_but_no_visible_comments_warning'))
    const link = screen.getByRole('link', { name: /convA/ })
    expect(warning.compareDocumentPosition(link) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(net.writes()).toHaveLength(0)
  })
})

describe('Distribute: the order and the source of its reads', () => {
  it("the comment queues are read in edge's order, unmoderated, accepted, rejected, twice", async () => {
    await renderShare()
    expect(net.lines().filter((l) => l.startsWith('GET /api/v3/comments?'))).toEqual([
      ...COMMENT_READS,
      ...COMMENT_READS
    ])
  })

  it('the reads name the conversation in the address, not the one the store holds', async () => {
    await renderShare({ conversation_id: 'convB' })
    expect([...net.lines()].sort()).toEqual(
      [...COMMENT_READS, ...COMMENT_READS, UUID_READ, UUID_READ].sort()
    )
  })

  it('hovering, focusing or pressing the download button sends nothing; only a click downloads', async () => {
    await renderShare()
    net.clear()
    const button = await screen.findByRole('button')
    fireEvent.mouseOver(button)
    fireEvent.mouseEnter(button)
    fireEvent.focus(button)
    fireEvent.pointerDown(button)
    fireEvent.mouseDown(button)
    fireEvent.mouseUp(button)
    fireEvent.mouseLeave(button)
    fireEvent.blur(button)
    await settle()
    expect(net.requests).toHaveLength(0)
  })
})
