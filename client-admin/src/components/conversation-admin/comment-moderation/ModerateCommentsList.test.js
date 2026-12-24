import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { fireEvent, render, screen } from '@testing-library/react'

import * as actions from '../../../actions'
import ModerateCommentsList from './ModerateCommentsList'

jest.mock('../../../actions', () => ({
  changeCommentStatusToAccepted: jest.fn(),
  changeCommentStatusToRejected: jest.fn(),
  changeCommentCommentIsMeta: jest.fn()
}))

const comment = { tid: 1, txt: 'A comment to review', active: true, is_meta: false }
const onPageChange = jest.fn()

const page = (total, offset = 0) => ({ limit: 50, offset, total, hasMore: offset + 50 < total })

const list = (props) => (
  <ModerateCommentsList
    variant="rejected"
    loadingText="Loading comments..."
    testId="comments"
    onPageChange={onPageChange}
    {...props}
  />
)

const renderList = (props) => {
  const store = configureStore({ reducer: () => ({}) })
  jest.spyOn(store, 'dispatch')
  const wrapper = ({ children }) => <Provider store={store}>{children}</Provider>
  return { store, ...render(list(props), { wrapper }) }
}

describe('ModerateCommentsList', () => {
  beforeEach(() => {
    jest.clearAllMocks()
    actions.changeCommentStatusToAccepted.mockReturnValue({ type: 'ACCEPT_COMMENT' })
    actions.changeCommentStatusToRejected.mockReturnValue({ type: 'REJECT_COMMENT' })
  })

  it.each(['unmoderated', 'accepted', 'rejected'])('announces an empty %s list', (variant) => {
    renderList({ variant, comments: [], pagination: page(0) })
    expect(screen.getByRole('status')).toHaveTextContent(`No ${variant} comments.`)
    expect(screen.queryByRole('navigation')).not.toBeInTheDocument()
  })

  it('updates the same status element when loading finishes with no comments', () => {
    const { rerender } = renderList({ comments: null })
    const status = screen.getByRole('status')
    expect(status).toHaveTextContent('Loading comments...')

    rerender(list({ comments: [], pagination: page(0) }))
    expect(screen.getByRole('status')).toBe(status)
    expect(status).toHaveTextContent('No rejected comments.')
  })

  it('offers a way back to the first page from an empty later page', () => {
    renderList({ comments: [], pagination: page(30, 100) })
    expect(screen.getByRole('status')).toHaveTextContent('No rejected comments on this page.')
    fireEvent.click(screen.getAllByRole('button', { name: 'First' })[0])
    expect(onPageChange).toHaveBeenCalledWith(0, 50)
  })

  it.each([
    ['accepted', 'reject', 'accept', actions.changeCommentStatusToRejected],
    ['rejected', 'accept', 'reject', actions.changeCommentStatusToAccepted]
  ])('shows %s comments with a focusable %s button only', (variant, name, absent, action) => {
    const { store } = renderList({ variant, comments: [comment] })
    const button = screen.getByRole('button', { name })
    expect(screen.getByText(comment.txt)).toBeVisible()
    expect(button).toHaveAccessibleDescription(comment.txt)
    expect(screen.queryByRole('button', { name: absent })).not.toBeInTheDocument()

    button.focus()
    expect(button).toHaveFocus()
    fireEvent.click(button)
    expect(action).toHaveBeenCalledWith(comment)
    expect(store.dispatch).toHaveBeenCalledWith(action.mock.results[0].value)
  })

  it('keeps comments and decisions available while page controls wait for a refresh', () => {
    renderList({ comments: [comment], pagination: page(150, 50), loading: true })
    expect(screen.getByText(comment.txt)).toBeVisible()
    expect(screen.getByRole('button', { name: 'accept' })).toBeEnabled()
    for (const name of ['First', 'Previous', 'Next', 'Last']) {
      screen.getAllByRole('button', { name }).forEach((button) => expect(button).toBeDisabled())
    }
  })
})
