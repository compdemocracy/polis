import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { act, fireEvent, render, screen } from '@testing-library/react'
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
