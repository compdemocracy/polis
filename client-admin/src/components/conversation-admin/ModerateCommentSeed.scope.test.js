import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import ModerateCommentsSeed from './ModerateCommentSeed'
import seedComments from '../../reducers/seed_comments'
import PolisNet from '../../util/net'
import theme from '../../theme'

jest.mock('../../util/net', () => ({
  __esModule: true,
  default: { polisPost: jest.fn(), getAccessTokenSilentlySPA: jest.fn() }
}))

const renderSeed = (store, conversation_id) =>
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <ModerateCommentsSeed params={{ conversation_id }} />
      </Provider>
    </ThemeUIProvider>
  )

const submitButton = () => screen.getAllByRole('button')[0]

beforeEach(() => {
  jest.resetAllMocks()
  // The moderation refresh after a seed submission is never answered here.
  PolisNet.getAccessTokenSilentlySPA.mockReturnValue(new Promise(() => {}))
})

describe('seed text belongs to the conversation it was typed in', () => {
  it("does not carry A's unsent text into B's editor or B's submission", () => {
    const store = configureStore({ reducer: { seed_comments: seedComments } })
    const a = renderSeed(store, 'convA')
    fireEvent.change(screen.getByTestId('seed_form'), {
      target: { value: 'Unsent text typed in A' }
    })
    expect(screen.getByTestId('seed_form')).toHaveValue('Unsent text typed in A')
    a.unmount()

    renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toHaveValue('')
    expect(submitButton()).toBeDisabled()
    fireEvent.click(submitButton())
    expect(PolisNet.polisPost).not.toHaveBeenCalled()
  })

  it("keeps B's text and state when A's submission finishes after B was opened", async () => {
    let finishA
    PolisNet.polisPost.mockReturnValueOnce(
      new Promise((resolve) => {
        finishA = resolve
      })
    )
    const store = configureStore({ reducer: { seed_comments: seedComments } })
    const a = renderSeed(store, 'convA')
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: 'Seed for A' } })
    fireEvent.click(submitButton())
    expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/comments', {
      txt: 'Seed for A',
      conversation_id: 'convA',
      is_seed: true
    })
    a.unmount()

    renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toBeEnabled()
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: 'Seed for B' } })

    await act(async () => {
      finishA({})
    })
    expect(screen.getByTestId('seed_form')).toHaveValue('Seed for B')
    expect(submitButton()).toHaveTextContent('Submit')
  })
})

// A Seed form's text and its submission state belong to the conversation they were typed and
// sent in. Each case switches conversations by unmounting and mounting the form over one store,
// as the router does, and holds the POST replies.
describe('each conversation keeps its own seed text and submission', () => {
  const held = () => {
    const reply = {}
    PolisNet.polisPost.mockReturnValueOnce(
      new Promise((resolve, reject) => {
        reply.resolve = resolve
        reply.reject = reject
      })
    )
    return reply
  }
  const newStore = () => configureStore({ reducer: { seed_comments: seedComments } })
  const type = (value) => fireEvent.change(screen.getByTestId('seed_form'), { target: { value } })

  it("does not let A1's success erase text typed in A after a visit to B", async () => {
    const a1 = held()
    const store = newStore()
    let view = renderSeed(store, 'convA')
    type('A1')
    fireEvent.click(submitButton())
    view.unmount()

    view = renderSeed(store, 'convB')
    type('Draft for B')
    view.unmount()

    view = renderSeed(store, 'convA')
    // A1 is still outstanding, so A's editor stays locked on the text that was sent.
    expect(screen.getByTestId('seed_form')).toBeDisabled()
    expect(screen.getByTestId('seed_form')).toHaveValue('A1')
    expect(submitButton()).toHaveTextContent('Saving...')
    type('A2')
    expect(screen.getByTestId('seed_form')).toHaveValue('A1')

    await act(async () => {
      a1.resolve({})
    })
    expect(screen.getByTestId('seed_form')).toBeEnabled()
    expect(screen.getByTestId('seed_form')).toHaveValue('')
    expect(submitButton()).toHaveTextContent('Success!')
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)
    expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/comments', {
      txt: 'A1',
      conversation_id: 'convA',
      is_seed: true
    })
    view.unmount()

    renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toHaveValue('Draft for B')
    expect(submitButton()).toHaveTextContent('Submit')
  })

  it('keeps unsent text in A and in B when moving between them', () => {
    held()
    const store = newStore()
    let view = renderSeed(store, 'convA')
    type('Unsent in A')
    view.unmount()

    view = renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toHaveValue('')
    type('Unsent in B')
    view.unmount()

    view = renderSeed(store, 'convA')
    expect(screen.getByTestId('seed_form')).toHaveValue('Unsent in A')
    fireEvent.click(submitButton())
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)
    expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/comments', {
      txt: 'Unsent in A',
      conversation_id: 'convA',
      is_seed: true
    })
    view.unmount()

    renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toHaveValue('Unsent in B')
  })

  it("keeps A's refused text and error when B submits while A1 is outstanding", async () => {
    const a1 = held()
    const b1 = held()
    const store = newStore()
    let view = renderSeed(store, 'convA')
    type('A1')
    fireEvent.click(submitButton())
    view.unmount()

    view = renderSeed(store, 'convB')
    type('B1')
    fireEvent.click(submitButton())
    expect(PolisNet.polisPost).toHaveBeenLastCalledWith('/api/v3/comments', {
      txt: 'B1',
      conversation_id: 'convB',
      is_seed: true
    })
    view.unmount()

    view = renderSeed(store, 'convA')
    expect(screen.getByTestId('seed_form')).toBeDisabled()
    expect(screen.getByTestId('seed_form')).toHaveValue('A1')
    expect(submitButton()).toHaveTextContent('Saving...')

    await act(async () => {
      a1.reject({ responseText: 'err_for_A1' })
    })
    expect(screen.getByTestId('seed_form')).toBeEnabled()
    expect(screen.getByTestId('seed_form')).toHaveValue('A1')
    expect(screen.getAllByText('err_for_A1').length).toBeGreaterThan(0)
    expect(submitButton()).toHaveTextContent('Submit')
    view.unmount()

    view = renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toBeDisabled()
    expect(submitButton()).toHaveTextContent('Saving...')
    expect(screen.queryByText('err_for_A1')).not.toBeInTheDocument()
    await act(async () => {
      b1.resolve({})
    })
    expect(screen.getByTestId('seed_form')).toHaveValue('')
    expect(submitButton()).toHaveTextContent('Success!')
    view.unmount()

    renderSeed(store, 'convA')
    expect(screen.getByTestId('seed_form')).toHaveValue('A1')
    expect(screen.getAllByText('err_for_A1').length).toBeGreaterThan(0)
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(2)
  })

  it("keeps A's CSV upload locked after a visit to B while the upload is outstanding", async () => {
    const upload = held()
    const store = newStore()
    let view = renderSeed(store, 'convA')
    const csvButton = () => screen.getByTestId('upload-csv-button')
    fireEvent.change(document.getElementById('csvFile'), {
      target: {
        files: [new File(['comment_text\nSeed from a file'], 'seeds.csv', { type: 'text/csv' })]
      }
    })
    await waitFor(() => expect(csvButton()).toBeEnabled())
    fireEvent.click(csvButton())
    expect(PolisNet.polisPost).toHaveBeenCalledWith('/api/v3/comments-bulk', {
      csv: 'comment_text\nSeed from a file',
      conversation_id: 'convA',
      is_seed: true
    })
    view.unmount()

    view = renderSeed(store, 'convB')
    expect(document.getElementById('csvFile')).toBeEnabled()
    type('Draft for B')
    view.unmount()

    view = renderSeed(store, 'convA')
    expect(document.getElementById('csvFile')).toBeDisabled()
    expect(csvButton()).toBeDisabled()
    expect(csvButton()).toHaveTextContent('Saving...')

    await act(async () => {
      upload.resolve({})
    })
    expect(document.getElementById('csvFile')).toBeEnabled()
    expect(csvButton()).toHaveTextContent('Success!')
    expect(PolisNet.polisPost).toHaveBeenCalledTimes(1)
    view.unmount()

    renderSeed(store, 'convB')
    expect(screen.getByTestId('seed_form')).toHaveValue('Draft for B')
    expect(submitButton()).toHaveTextContent('Submit')
  })
})
