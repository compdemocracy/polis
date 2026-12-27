// Request equality for the XID upload: POST /api/v3/xidAllowList with
// {xid_allow_list, conversation_id, replace_all} from edge's own parser and
// textarea, read at the transport; and edge's dialog lifetime.
import { act, fireEvent, screen, waitFor } from '@testing-library/react'

import { renderWithProviders } from '../../../test-utils'
import { deferred, recordRequests, reply } from '../../../test-request-recorder'
import XidAllowListTable from './XidAllowListTable'

const LIST_READ = 'GET /api/v3/xidAllowList?conversation_id=convA&limit=50&offset=0'
const ROWS = {
  xids: [{ pid: 4, xid: 'kept-1' }],
  pagination: { total: 1, limit: 50, offset: 0, hasMore: false }
}
const EMPTY = { xids: [], pagination: { total: 0, limit: 50, offset: 0, hasMore: false } }

const settle = (ms = 30) => act(() => new Promise((resolve) => setTimeout(resolve, ms)))

const openButton = () => screen.getAllByRole('button', { name: 'Upload XIDs' })[0]
const submitButton = () => screen.getAllByRole('button', { name: 'Upload XIDs' })[1]
const textarea = () => screen.getByPlaceholderText(/Paste XIDs here/)
const replaceBox = () => screen.getByRole('checkbox')
const dialogOpen = () => screen.queryByRole('heading', { name: 'Upload XIDs' }) !== null
const fileInput = () => document.querySelector('input[type="file"]')

const body = (list, replaceAll) =>
  JSON.stringify({ xid_allow_list: list, conversation_id: 'convA', replace_all: replaceAll })

// One upload at the transport, as edge's XidAllowListTable sends it: an
// authorized POST /api/v3/xidAllowList with no query, the three keys in order,
// the list as an array of strings, the id as a string, replace_all a Boolean.
const expectUpload = (post, list, replaceAll) => {
  expect(post.method).toBe('POST')
  expect(post.path).toBe('/api/v3/xidAllowList')
  expect(post.query).toBe('')
  expect(post.auth).toBe('Bearer made-up-access-token')
  expect(Object.keys(post.body)).toEqual(['xid_allow_list', 'conversation_id', 'replace_all'])
  expect(Array.isArray(post.body.xid_allow_list)).toBe(true)
  expect(post.body.xid_allow_list.every((x) => typeof x === 'string')).toBe(true)
  expect(post.body.xid_allow_list).toEqual(list)
  expect(typeof post.body.conversation_id).toBe('string')
  expect(post.body.conversation_id).toBe('convA')
  expect(typeof post.body.replace_all).toBe('boolean')
  expect(post.body.replace_all).toBe(replaceAll)
  expect(post.rawBody).toBe(body(list, replaceAll))
}

const chooseFile = async (content) => {
  fireEvent.change(fileInput(), {
    target: { files: [new File([content], 'list.csv', { type: 'text/csv' })] }
  })
  await waitFor(() => expect(screen.queryByText('Processing file...')).toBeNull())
  await settle()
}

describe('XID upload requests', () => {
  let net
  let respond
  let list
  let alert

  beforeEach(() => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    list = ROWS
    respond = (r) => (r.method === 'GET' ? list : {})
    net = recordRequests({ respond: (r) => respond(r) })
  })

  afterEach(() => {
    net.restore()
    console.error.mockRestore()
    alert.mockRestore()
  })

  const renderTable = async () => {
    renderWithProviders(<XidAllowListTable conversationId="convA" />, {
      route: '/m/convA/participants'
    })
    await waitFor(() => expect(net.lines()).toEqual([LIST_READ]))
    await waitFor(() => expect(openButton()).toBeInTheDocument())
  }

  it.each([
    ['an xid header', 'xid\nalpha\nbeta\nalpha\n', ['alpha', 'beta']],
    ['an upper-case XID header', 'XID\r\nalpha\r\n', ['alpha']],
    ['a pid,xid export', 'pid,xid\n1,alpha\n2,"be,ta"\n,gamma\n', ['alpha', 'be,ta', 'gamma']],
    ['a headerless list', 'alpha\r\nbeta\n# a note\n\n gamma \n', ['alpha', 'beta', 'gamma']],
    ['a headerless numbered CSV', '1,alpha\n2,beta\n', ['alpha', 'beta']],
    ['another header with a comma', 'participant,note\nann,x\n', ['ann']],
    [
      'a header edge does not know, kept as an XID',
      'external_id\nalpha\n',
      ['external_id', 'alpha']
    ]
  ])("a file with %s posts edge's parsed array", async (_name, content, expected) => {
    await renderTable()
    fireEvent.click(openButton())
    await chooseFile(content)
    await waitFor(() => expect(textarea()).toHaveValue(expected.join('\n')))

    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    const [post] = net.writes()
    expect(post.method).toBe('POST')
    expect(post.path).toBe('/api/v3/xidAllowList')
    expect(post.query).toBe('')
    expect(post.auth).toBe('Bearer made-up-access-token')
    expect(Object.keys(post.body)).toEqual(['xid_allow_list', 'conversation_id', 'replace_all'])
    expect(post.rawBody).toBe(body(expected, false))
    await waitFor(() =>
      expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList', LIST_READ])
    )
  })

  it.each([
    ['a header-only xid file', 'xid\n'],
    ['a header-only pid,xid file', 'pid,xid\r\n'],
    ['an empty file', ''],
    ['a file of blank lines', '\n  \n\t\n']
  ])('sends nothing for %s: Upload XIDs is disabled', async (_name, content) => {
    await renderTable()
    fireEvent.click(openButton())
    await chooseFile(content)
    expect(textarea()).toHaveValue('')
    expect(submitButton()).toBeDisabled()
    fireEvent.click(submitButton())
    await settle()
    expect(net.writes()).toEqual([])
  })

  it('sends nothing for pasted whitespace', async () => {
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: '  \n\t\n' } })
    expect(submitButton()).toBeDisabled()
    fireEvent.click(submitButton())
    await settle()
    expect(net.writes()).toEqual([])
  })

  it('posts the edited text exactly, without removing repeats, and both values of replace_all', async () => {
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? list : post.promise)
    await renderTable()
    fireEvent.click(openButton())
    await chooseFile('xid\nalpha\nbeta\n')
    await waitFor(() => expect(textarea()).toHaveValue('alpha\nbeta'))

    fireEvent.change(textarea(), { target: { value: 'alpha\nbeta\n  delta \n\nalpha' } })
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))

    fireEvent.click(replaceBox())
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    const sent = ['alpha', 'beta', 'delta', 'alpha']
    expect(net.writes().map((w) => w.rawBody)).toEqual([body(sent, false), body(sent, true)])
    expectUpload(net.writes()[0], sent, false)
    expectUpload(net.writes()[1], sent, true)
    expect(net.lines()).toEqual([
      LIST_READ,
      'POST /api/v3/xidAllowList',
      'POST /api/v3/xidAllowList'
    ])
    await act(async () => post.resolve({}))
    await waitFor(() =>
      expect(net.lines()).toEqual([
        LIST_READ,
        'POST /api/v3/xidAllowList',
        'POST /api/v3/xidAllowList',
        LIST_READ,
        LIST_READ
      ])
    )
    await settle()
    expect(net.requests).toHaveLength(5)
  })

  it('arms Replace from the checkbox and from its words, and from nothing between them', async () => {
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.click(screen.getByText('Replace all existing XIDs'))
    expect(replaceBox()).toBeChecked()
    fireEvent.click(replaceBox())
    expect(replaceBox()).not.toBeChecked()
    fireEvent.click(replaceBox().parentElement.parentElement)
    expect(replaceBox()).not.toBeChecked()
  })

  it('reads a dropped file with the same parser', async () => {
    await renderTable()
    fireEvent.click(openButton())
    const drop = screen.getByText('Click to browse or drag and drop file here').parentElement
    fireEvent.drop(drop, {
      dataTransfer: { files: [new File(['pid,xid\n7,dropped\n'], 'drop.csv')] }
    })
    await waitFor(() => expect(textarea()).toHaveValue('dropped'))
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expectUpload(net.writes()[0], ['dropped'], false)
    await waitFor(() =>
      expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList', LIST_READ])
    )
    await settle()
    expect(net.requests).toHaveLength(3)
  })

  it('with rows, keeps the dialog open and usable during the POST: no busy state, a repeat posts again, Cancel closes it', async () => {
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? list : post.promise)
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1' } })
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))

    expect(dialogOpen()).toBe(true)
    expect(submitButton()).not.toBeDisabled()
    expect(submitButton()).toHaveTextContent('Upload XIDs')
    expect(screen.getByRole('button', { name: 'Cancel' })).not.toBeDisabled()
    expect(textarea()).not.toHaveAttribute('readonly')

    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(2))

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(dialogOpen()).toBe(false)
    await act(async () => post.resolve({}))
  })

  it('with rows, a success closes the dialog and keeps the text and Replace armed for the next open; an explicit close clears them', async () => {
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1\nx2' } })
    fireEvent.click(replaceBox())
    fireEvent.click(submitButton())
    await waitFor(() => expect(dialogOpen()).toBe(false))
    await waitFor(() =>
      expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList', LIST_READ])
    )
    expect(net.writes()[0].rawBody).toBe(body(['x1', 'x2'], true))
    expectUpload(net.writes()[0], ['x1', 'x2'], true)
    fireEvent.click(openButton())
    expect(textarea()).toHaveValue('x1\nx2')
    expect(replaceBox()).toBeChecked()

    fireEvent.click(screen.getByRole('button', { name: /^(Close|✕)$/ }))
    expect(dialogOpen()).toBe(false)
    fireEvent.click(openButton())
    expect(textarea()).toHaveValue('')
    expect(replaceBox()).not.toBeChecked()
  })

  it('a list read in flight does not make the dialog busy', async () => {
    const reread = deferred()
    let reads = 0
    respond = (r) => {
      if (r.method !== 'GET') return {}
      reads += 1
      return reads === 1 ? list : reread.promise
    }
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1' } })
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.lines()).toHaveLength(3))

    fireEvent.click(openButton())
    expect(dialogOpen()).toBe(true)
    expect(submitButton()).not.toBeDisabled()
    expect(submitButton()).toHaveTextContent('Upload XIDs')
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(dialogOpen()).toBe(false)
    await act(async () => reread.resolve(list))
  })

  it('with no rows, the dialog is unmounted while the list is busy and a refused upload reopens it empty', async () => {
    list = EMPTY
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? list : post.promise)
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1' } })
    fireEvent.click(replaceBox())
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expectUpload(net.writes()[0], ['x1'], true)
    expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList'])
    // With no rows the whole branch, the dialog in it, is unmounted while the POST is open.
    expect(dialogOpen()).toBe(false)
    expect(screen.queryByPlaceholderText(/Paste XIDs here/)).toBeNull()
    expect(fileInput()).toBeNull()
    expect(screen.queryByRole('checkbox')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Upload XIDs' })).toBeNull()

    await act(async () => post.resolve(reply(500, { error: 'polis_err_made_up' })))
    await waitFor(() => expect(alert).toHaveBeenCalledTimes(1))
    expect(alert.mock.calls[0][0]).toContain('polis_err_made_up')
    expect(dialogOpen()).toBe(true)
    expect(textarea()).toHaveValue('')
    expect(replaceBox()).not.toBeChecked()
    await settle()
    expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList'])
  })

  it('with no rows, an append posts the list, unmounts the dialog while it is open, then rereads', async () => {
    list = EMPTY
    const post = deferred()
    respond = (r) => (r.method === 'GET' ? list : post.promise)
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1\n x2 \n\nx1' } })
    fireEvent.click(submitButton())
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expectUpload(net.writes()[0], ['x1', 'x2', 'x1'], false)
    expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList'])
    expect(dialogOpen()).toBe(false)
    expect(screen.queryByPlaceholderText(/Paste XIDs here/)).toBeNull()

    list = ROWS
    await act(async () => post.resolve({}))
    await waitFor(() =>
      expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList', LIST_READ])
    )
    await waitFor(() => expect(openButton()).toBeInTheDocument())
    expect(dialogOpen()).toBe(false)
    expect(alert).not.toHaveBeenCalled()
    await settle()
    expect(net.requests).toHaveLength(3)
  })

  it.each([
    [403, 'polis_err_made_up_denied'],
    [409, 'polis_err_made_up_conflict']
  ])('a %s refusal alerts once, sends one POST and does not reread', async (status, error) => {
    jest.spyOn(console, 'warn').mockImplementation(() => {})
    respond = (r) => (r.method === 'GET' ? list : reply(status, { error }))
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.change(textarea(), { target: { value: 'x1' } })
    fireEvent.click(submitButton())
    await waitFor(() => expect(alert).toHaveBeenCalledTimes(1))
    await settle(700)
    expect(net.lines()).toEqual([LIST_READ, 'POST /api/v3/xidAllowList'])
    expect(alert.mock.calls[0][0]).toContain(error)
    expect(dialogOpen()).toBe(true)
    expect(textarea()).toHaveValue('x1')
    console.warn.mockRestore()
  })

  it('closes from the overlay, Close and Cancel, not from a click inside the panel or Escape', async () => {
    await renderTable()
    fireEvent.click(openButton())
    fireEvent.click(textarea())
    fireEvent.keyDown(document, { key: 'Escape' })
    expect(dialogOpen()).toBe(true)

    const overlay = screen.getByRole('heading', { name: 'Upload XIDs' }).parentElement.parentElement
      .parentElement
    fireEvent.click(overlay)
    expect(dialogOpen()).toBe(false)

    fireEvent.click(openButton())
    fireEvent.click(screen.getByRole('button', { name: /^(Close|✕)$/ }))
    expect(dialogOpen()).toBe(false)
    fireEvent.click(openButton())
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(dialogOpen()).toBe(false)
    await settle()
    expect(net.writes()).toEqual([])
  })
})
