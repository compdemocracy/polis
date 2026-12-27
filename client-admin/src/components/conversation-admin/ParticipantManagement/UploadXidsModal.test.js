import { useState } from 'react'
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'

import { renderWithProviders } from '../../../test-utils'
import PolisNet from '../../../util/net'
import UploadXidsModal from './UploadXidsModal'
import XidAllowListTable from './XidAllowListTable'

jest.mock('../../../util/net')

const getDialog = () => screen.getByRole('dialog', { name: 'Upload XIDs' })
const getTextarea = () => within(getDialog()).getByLabelText('Allowed XIDs')
const getSubmit = () => within(getDialog()).getByRole('button', { name: 'Upload XIDs' })
const type = (value) => fireEvent.change(getTextarea(), { target: { value } })

// jsdom does not turn Escape into a dialog dismissal. A browser sends the key,
// then a cancel event, then a close event unless the cancel was prevented.
const pressEscape = () => {
  const dialog = getDialog()
  fireEvent.keyDown(document.activeElement, { key: 'Escape' })
  if (fireEvent(dialog, new Event('cancel', { cancelable: true }))) {
    fireEvent(dialog, new Event('close'))
  }
}

const openModal = () => {
  const onUpload = jest.fn()
  const onClose = jest.fn()
  const Harness = () => {
    const [isOpen, setIsOpen] = useState(false)
    const close = () => {
      onClose()
      setIsOpen(false)
    }
    return (
      <>
        <button type="button" onClick={() => setIsOpen(true)}>
          Open
        </button>
        <UploadXidsModal isOpen={isOpen} onClose={close} onUpload={onUpload} />
      </>
    )
  }
  render(<Harness />)
  const opener = screen.getByRole('button', { name: 'Open' })
  opener.focus()
  fireEvent.click(opener)
  return { onUpload, onClose, opener }
}

describe('UploadXidsModal', () => {
  let alert

  beforeEach(() => {
    jest.clearAllMocks()
    alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
  })

  afterEach(() => {
    alert.mockRestore()
  })

  it('submits pasted XIDs, trimmed and without blank lines', () => {
    const { onUpload } = openModal()
    expect(getSubmit()).toBeDisabled()

    type('  sample-1 \n\nsample-2\n')
    fireEvent.click(getSubmit())

    expect(onUpload).toHaveBeenCalledTimes(1)
    expect(onUpload).toHaveBeenCalledWith(['sample-1', 'sample-2'], false)
  })

  it('reads a CSV file into the list and submits it only on request', async () => {
    const { onUpload } = openModal()
    const csv = 'pid,xid\n7,sample-1\n,"sample,2"\n7,sample-1\n'
    const file = new File([csv], 'xids.csv', { type: 'text/csv' })

    fireEvent.change(screen.getByLabelText(/browse or drag and drop/), {
      target: { files: [file] }
    })

    await waitFor(() => expect(getTextarea()).toHaveValue('sample-1\nsample,2'))
    expect(onUpload).not.toHaveBeenCalled()

    fireEvent.click(screen.getByLabelText('Replace all existing XIDs'))
    fireEvent.click(getSubmit())
    expect(onUpload).toHaveBeenCalledWith(['sample-1', 'sample,2'], true)
  })

  it('closes on Escape without submitting, returns focus and discards the draft', async () => {
    const { onUpload, onClose, opener } = openModal()
    type('sample-1')
    getTextarea().focus()
    expect(opener).not.toHaveFocus()

    pressEscape()

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument()
    expect(onClose).toHaveBeenCalledTimes(1)
    expect(onUpload).not.toHaveBeenCalled()
    await waitFor(() => expect(opener).toHaveFocus())

    fireEvent.click(opener)
    expect(getTextarea()).toHaveValue('')
  })

  // As on edge, a first line containing "xid" or "pid", or a first line with a
  // comma that does not start with a number, is read as a header and skipped.
  it('reads a first line containing the letters xid as a header, as edge does', async () => {
    openModal()
    const file = new File(['XID-001\nXID-002'], 'ids.txt', { type: 'text/plain' })
    fireEvent.change(screen.getByLabelText(/browse or drag and drop/), {
      target: { files: [file] }
    })
    await waitFor(() => expect(getTextarea()).toHaveValue('XID-002'))
  })

  describe('posts exactly the identifiers in the file', () => {
    const chooseFile = (content) =>
      fireEvent.change(within(getDialog()).getByLabelText(/browse or drag and drop/), {
        target: { files: [new File([content], 'xids.csv', { type: 'text/csv' })] }
      })

    const openTable = async () => {
      PolisNet.polisGet.mockResolvedValue({
        xids: [],
        pagination: { limit: 50, offset: 0, total: 0, hasMore: false }
      })
      PolisNet.polisPost.mockResolvedValue({})
      renderWithProviders(<XidAllowListTable conversationId="test123" />)
      await screen.findByText(/No XIDs in the allow list/)
      fireEvent.click(screen.getByRole('button', { name: 'Upload XIDs' }))
    }

    it.each([false, true])(
      'a header-only file previews nothing and posts nothing (replace all: %s)',
      async (replaceAll) => {
        await openTable()
        chooseFile('id,email\n')
        await waitFor(() =>
          expect(screen.queryByText('Processing file...')).not.toBeInTheDocument()
        )
        expect(getTextarea()).toHaveValue('')
        if (replaceAll) fireEvent.click(screen.getByLabelText('Replace all existing XIDs'))
        expect(getSubmit()).toBeDisabled()
        fireEvent.click(getSubmit())
        expect(PolisNet.polisPost).not.toHaveBeenCalled()
      }
    )

    const cases = [
      ['an id,email header', 'id,email\n7,sample\n', ['sample']],
      ['an XID header', 'XID\nsample-1\nsample-2\n', ['sample-1', 'sample-2']],
      ['a quoted header', '"participant","external_id"\n7,sample\n', ['sample']],
      ['a pid,xid header', 'pid,xid\n7,sample-1\n8,sample-2\n', ['sample-1', 'sample-2']],
      ['headerless pid,xid pairs', '7,sample-1\n8,sample-2\n', ['sample-1', 'sample-2']],
      ['a first identifier containing xid', 'xid-sample-1\nsample-2\n', ['sample-2']]
    ]

    it.each(
      cases.flatMap(([name, content, xids]) => [
        { name, content, xids, replaceAll: false },
        { name, content, xids, replaceAll: true }
      ])
    )('$name (replace all: $replaceAll)', async ({ content, xids, replaceAll }) => {
      await openTable()
      chooseFile(content)
      await waitFor(() => expect(getTextarea()).toHaveValue(xids.join('\n')))
      if (replaceAll) fireEvent.click(screen.getByLabelText('Replace all existing XIDs'))
      fireEvent.click(getSubmit())
      await waitFor(() => expect(PolisNet.polisPost).toHaveBeenCalledTimes(1))
      expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/xidAllowList', {
        xid_allow_list: xids,
        conversation_id: 'test123',
        replace_all: replaceAll
      })
    })
  })

  it.each([0, 1])(
    'keeps the draft only until a successful upload with %i existing XIDs',
    async (count) => {
      PolisNet.polisGet.mockResolvedValue({
        xids: count ? [{ pid: null, xid: 'sample-existing' }] : [],
        pagination: { limit: 50, offset: 0, total: count, hasMore: false }
      })
      PolisNet.polisPost.mockRejectedValueOnce(new Error('Upload failed')).mockResolvedValueOnce({})
      renderWithProviders(<XidAllowListTable conversationId="test123" />)
      await screen.findByText(count ? 'sample-existing' : /No XIDs in the allow list/)
      fireEvent.click(screen.getByRole('button', { name: 'Upload XIDs' }))

      type('sample-1')
      fireEvent.click(screen.getByLabelText('Replace all existing XIDs'))
      fireEvent.click(getSubmit())
      await waitFor(() => expect(alert).toHaveBeenCalledWith('Upload failed'))
      expect(getTextarea()).toHaveValue('sample-1')

      fireEvent.click(getSubmit())
      await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument())
      const request = {
        xid_allow_list: ['sample-1'],
        conversation_id: 'test123',
        replace_all: true
      }
      expect(PolisNet.polisPost.mock.calls.map(([, body]) => body)).toEqual([request, request])
      fireEvent.click(screen.getByRole('button', { name: 'Upload XIDs' }))
      expect(getTextarea()).toHaveValue('')
      expect(screen.getByLabelText('Replace all existing XIDs')).not.toBeChecked()
    }
  )
})
