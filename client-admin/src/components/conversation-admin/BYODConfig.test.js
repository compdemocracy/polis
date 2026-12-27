import { act, fireEvent, render, screen } from '@testing-library/react'
import BYODConfig from './BYODConfig'
import PolisNet from '../../util/net'

jest.mock('../../util/net', () => ({ polisPost: jest.fn() }))
jest.mock('../../util/conversation_data', () => ({
  useConversationData: () => ({ conversation_id: 'source' })
}))
jest.mock('react-redux', () => ({
  useSelector: () => ({}),
  useDispatch: () => jest.fn()
}))
jest.mock('../../actions', () => ({}))

describe('Import files', () => {
  const OriginalReader = global.FileReader
  let readers

  beforeEach(() => {
    readers = []
    global.FileReader = jest.fn(() => {
      const reader = { readAsText: jest.fn(), abort: jest.fn() }
      readers.push(reader)
      return reader
    })
    render(<BYODConfig />)
  })

  afterEach(() => {
    global.FileReader = OriginalReader
    jest.clearAllMocks()
  })

  const choose = (label = 'Votes CSV', size = 10) =>
    fireEvent.change(screen.getByLabelText(label), { target: { files: [{ size }] } })
  const finish = (index, text) => act(() => readers[index].onload({ target: { result: text } }))
  const upload = () => screen.getByRole('button', { name: 'Upload votes' })

  it('keeps the two inputs independent and disables superseded uploads immediately', () => {
    const comments = screen.getByLabelText('Upload a CSV of seed comments')
    expect(comments.id).not.toBe(screen.getByLabelText('Votes CSV').id)
    choose('Upload a CSV of seed comments')
    finish(0, 'comment_text,original_id')
    expect(screen.getByTestId('upload-csv-button')).toBeEnabled()
    expect(upload()).toBeDisabled()
    choose()
    finish(1, 'first')
    expect(upload()).toBeEnabled()
    choose('Votes CSV', 50 * 1024 * 1024 + 1)
    expect(screen.getByRole('alert')).toHaveTextContent('50 MB')
    expect(upload()).toBeDisabled()
    expect(screen.getByTestId('upload-csv-button')).toBeEnabled()
    expect(readers).toHaveLength(2)
    expect(PolisNet.polisPost).not.toHaveBeenCalled()
  })

  it('ignores a late read and rejects a failed, empty, or cleared replacement', () => {
    choose()
    choose()
    expect(readers[0].abort).toHaveBeenCalledTimes(1)
    finish(0, 'obsolete')
    expect(upload()).toBeDisabled()
    act(() => readers[1].onerror())
    expect(screen.getByRole('alert')).toHaveTextContent('Could not read')
    expect(upload()).toBeDisabled()
    choose()
    finish(2, '   ')
    expect(screen.getByRole('alert')).toHaveTextContent('empty')
    expect(upload()).toBeDisabled()
    choose()
    finish(3, 'current')
    expect(upload()).toBeEnabled()
    fireEvent.change(screen.getByLabelText('Votes CSV'), { target: { files: [] } })
    expect(upload()).toBeDisabled()
  })

  it('can retry after a failed submission and sends the new file unchanged', async () => {
    PolisNet.polisPost
      .mockRejectedValueOnce({ message: 'Server unavailable' })
      .mockResolvedValueOnce({})
    choose()
    finish(0, 'first')
    fireEvent.click(upload())
    expect(await screen.findByRole('alert')).toHaveTextContent('Server unavailable')
    choose()
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
    const file = 'vote_id,user_id,vote_value,timestamp,comment_id\r\n'
    finish(1, file)
    fireEvent.click(upload())
    expect(PolisNet.polisPost).toHaveBeenLastCalledWith('/api/v3/votes-bulk', {
      csv: file,
      conversation_id: 'source'
    })
    expect(await screen.findByRole('status')).toHaveTextContent('successful')
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(2)
  })
})
