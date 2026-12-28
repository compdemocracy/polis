// Request equality for the Import screen, read at the transport with the shared
// request recorder (real network helper, actions, reducers and FileReader). The
// expected requests are edge's: the comments CSV is POST /api/v3/comments-bulk
// { csv, conversation_id, is_seed: true } (ModerateCommentSeed), the votes CSV is
// POST /api/v3/votes-bulk { csv, conversation_id } (BYODConfig). The browser sends
// the file's text as read: it converts no vote sign (the server reads the file in
// the export convention). Locators are edge's ids, so this runs against edge too.
// The votes file is a fixture beside this test, a votes CSV that declares its
// convention on its first line, as the server's import fixtures do; the test
// reads each vote's sign from that declaration, never from a number of its own.
import { readFileSync } from 'fs'
import path from 'path'
import { act, fireEvent, render, waitFor } from '@testing-library/react'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { ThemeUIProvider } from 'theme-ui'

import rootReducer from '../../reducers'
import { ConversationDataProvider } from '../../util/conversation_data'
import { recordRequests, deferred, reply } from '../../test-request-recorder'
import BYODConfig from './BYODConfig'
import theme from '../../theme'

const TOKEN = 'Bearer made-up-access-token'

let net
let held

beforeEach(() => {
  held = null
  net = recordRequests({
    respond: () => (held ? held.promise : { status: 'processing' })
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

const renderImport = async () => {
  const store = configureStore({
    reducer: rootReducer,
    preloadedState: {
      conversationData: { conversation_id: 'convA', loading: false, error: null, optimistic: 0 }
    },
    middleware: (getDefault) => getDefault({ serializableCheck: false, immutableCheck: false })
  })
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <ConversationDataProvider>
          <BYODConfig />
        </ConversationDataProvider>
      </Provider>
    </ThemeUIProvider>
  )
  await settle()
  // Edge gives both forms the same file input id and button test id: comments first, then votes.
  const inputs = document.querySelectorAll('input[type="file"]')
  const buttons = document.querySelectorAll('[data-testid="upload-csv-button"]')
  expect(inputs).toHaveLength(2)
  expect(buttons).toHaveLength(2)
  return { comments: [inputs[0], buttons[0]], votes: [inputs[1], buttons[1]] }
}

const choose = async ([input, button], text) => {
  fireEvent.change(input, {
    target: { files: [new File([text], 'made-up.csv', { type: 'text/csv' })] }
  })
  await waitFor(() => expect(button).toBeEnabled())
}

const COMMENTS_CSV =
  'comment_text,original_id\r\nA made-up comment,550e8400-e29b-41d4-a716-446655440000\r\n"Une, deux é",550e8400-e29b-41d4-a716-446655440001\n'

const VOTES_CSV = readFileSync(
  path.join(__dirname, '__fixtures__', 'import-votes-declared.csv'),
  'utf8'
)

describe('Import: requests', () => {
  it('the votes fixture declares its convention and has an agree, a disagree and a pass row', () => {
    const DECLARATION = '# vote-convention: '
    const [first, header, ...rows] = VOTES_CSV.split('\n')
    expect(first.startsWith(DECLARATION)).toBe(true)
    const declared = Object.fromEntries(
      first
        .slice(DECLARATION.length)
        .split(';')
        .map((part) => part.split('='))
    )
    expect(declared.format).toBe('polis-export/1')
    // Both line endings are in the file, so the byte-for-byte check below covers both.
    expect(header.endsWith('\r')).toBe(true)
    const column = header.replace(/\r$/, '').split(',').indexOf('vote_value')
    const values = rows.filter(Boolean).map((row) => row.replace(/\r$/, '').split(',')[column])
    expect(values).toEqual([declared.agree.replace(/^\+/, ''), declared.disagree, declared.pass])
  })

  it('mounting sends nothing', async () => {
    await renderImport()
    expect(net.requests).toHaveLength(0)
  })

  it('the comments CSV sends one POST /comments-bulk with is_seed, the text as read', async () => {
    const { comments } = await renderImport()
    await choose(comments, COMMENTS_CSV)
    expect(net.requests).toHaveLength(0)
    fireEvent.click(comments[1])
    await waitFor(() => expect(net.requests).toHaveLength(1))
    await settle()
    expect(net.requests).toHaveLength(1)
    expect(net.requests[0]).toMatchObject({
      method: 'POST',
      path: '/api/v3/comments-bulk',
      query: '',
      auth: TOKEN
    })
    expect(net.requests[0].rawBody).toBe(
      JSON.stringify({ csv: COMMENTS_CSV, conversation_id: 'convA', is_seed: true })
    )
  })

  it('the votes CSV sends one POST /votes-bulk of the text as read, with no sign converted', async () => {
    const { votes } = await renderImport()
    await choose(votes, VOTES_CSV)
    fireEvent.click(votes[1])
    await waitFor(() => expect(net.requests).toHaveLength(1))
    await settle()
    expect(net.requests).toHaveLength(1)
    expect(net.requests[0]).toMatchObject({
      method: 'POST',
      path: '/api/v3/votes-bulk',
      query: '',
      auth: TOKEN
    })
    expect(net.requests[0].rawBody).toBe(
      JSON.stringify({ csv: VOTES_CSV, conversation_id: 'convA' })
    )
    expect(Object.keys(net.requests[0].body)).toEqual(['csv', 'conversation_id'])
  })

  it('a votes CSV of whitespace alone is still sent', async () => {
    const { votes } = await renderImport()
    await choose(votes, ' \n')
    fireEvent.click(votes[1])
    await waitFor(() => expect(net.requests).toHaveLength(1))
    expect(net.requests[0].rawBody).toBe(JSON.stringify({ csv: ' \n', conversation_id: 'convA' }))
  })

  it.each(['comments', 'votes'])(
    'a second click on the %s upload while the first is held sends nothing more',
    async (which) => {
      const forms = await renderImport()
      await choose(forms[which], which === 'votes' ? VOTES_CSV : COMMENTS_CSV)
      held = deferred()
      fireEvent.click(forms[which][1])
      await waitFor(() => expect(net.requests).toHaveLength(1))
      fireEvent.click(forms[which][1])
      await settle()
      expect(net.requests).toHaveLength(1)
      await act(async () => held.resolve({}))
      await settle()
      expect(net.requests).toHaveLength(1)
    }
  )
})

describe('Import: the votes file limit and a refused upload', () => {
  const chooseSized = (input, text, size) => {
    const file = new File([text], 'made-up.csv', { type: 'text/csv' })
    Object.defineProperty(file, 'size', { value: size })
    fireEvent.change(input, { target: { files: [file] } })
  }

  it('a votes file of exactly 50 MB is read and sent', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const { votes } = await renderImport()
    chooseSized(votes[0], VOTES_CSV, 50 * 1024 * 1024)
    await waitFor(() => expect(votes[1]).toBeEnabled())
    fireEvent.click(votes[1])
    await waitFor(() => expect(net.requests).toHaveLength(1))
    expect(net.requests[0].rawBody).toBe(
      JSON.stringify({ csv: VOTES_CSV, conversation_id: 'convA' })
    )
    expect(alert).not.toHaveBeenCalled()
  })

  it('a votes file one byte over 50 MB is refused before anything is read or sent', async () => {
    const alert = jest.spyOn(window, 'alert').mockImplementation(() => {})
    const { votes } = await renderImport()
    chooseSized(votes[0], VOTES_CSV, 50 * 1024 * 1024 + 1)
    await settle()
    expect(alert).toHaveBeenCalledTimes(1)
    expect(votes[1]).toBeDisabled()
    fireEvent.click(votes[1])
    await settle()
    expect(net.requests).toHaveLength(0)
  })

  it('after a refused votes upload the same file can be sent again, unchanged', async () => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    let posts = 0
    net.restore()
    net = recordRequests({
      respond: () => {
        posts += 1
        return posts === 1 ? reply(409, { error: 'polis_err_made_up' }) : { status: 'processing' }
      }
    })
    const { votes } = await renderImport()
    await choose(votes, VOTES_CSV)
    fireEvent.click(votes[1])
    await waitFor(() => expect(net.requests).toHaveLength(1))
    await waitFor(() => expect(votes[1]).toBeEnabled())
    fireEvent.click(votes[1])
    await waitFor(() => expect(net.requests).toHaveLength(2))
    await settle()
    const body = JSON.stringify({ csv: VOTES_CSV, conversation_id: 'convA' })
    expect(net.requests.map((r) => [r.method, r.path, r.rawBody])).toEqual([
      ['POST', '/api/v3/votes-bulk', body],
      ['POST', '/api/v3/votes-bulk', body]
    ])
  })
})
