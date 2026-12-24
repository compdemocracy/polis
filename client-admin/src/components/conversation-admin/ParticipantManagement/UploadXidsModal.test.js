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

  it('keeps a first XID containing the letters xid when the file has no header', async () => {
    openModal()
    const file = new File(['XID-001\nXID-002'], 'ids.txt', { type: 'text/plain' })
    fireEvent.change(screen.getByLabelText(/browse or drag and drop/), {
      target: { files: [file] }
    })
    await waitFor(() => expect(getTextarea()).toHaveValue('XID-001\nXID-002'))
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
