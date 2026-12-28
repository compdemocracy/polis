// Request equality for the Configure screen: every write a gesture sends, read at
// the transport (the shared request recorder replaces fetch; the network helper,
// the actions, the reducers and the components are the real ones). The expected
// bodies are edge's: a settings save is a PUT /api/v3/conversations of
// Object.assign({}, conversationData, { [field]: value }) taken at the gesture
// (client-admin/src/actions/index.js, updateConversationData), and a seed is a
// POST /api/v3/comments of { txt, conversation_id, is_seed: true }. The locators
// read edge's own test ids and structure, so this file runs against edge's
// components unchanged.
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { configureStore } from '@reduxjs/toolkit'
import { Provider } from 'react-redux'
import { ThemeUIProvider } from 'theme-ui'

import rootReducer from '../../reducers'
import { ConversationDataProvider } from '../../util/conversation_data'
import { Polis2AccessProvider } from '../../util/polis2Access'
import * as authUtils from '../../util/auth'
import { recordRequests, deferred, reply } from '../../test-request-recorder'
import ConversationConfig from './ConversationConfig'
import theme from '../../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => ({ isLoading: false, isAuthenticated: true })
}))

const TOKEN = 'Bearer made-up-access-token'
const COMMENT_READS = [0, 1, -1].map(
  (mod) =>
    `GET /api/v3/comments?moderation=true&include_voting_patterns=false&mod=${mod}&conversation_id=convA&limit=50&offset=0`
)

// A made-up conversation, in the shape the store holds after a load.
const snapshot = (overrides = {}) => ({
  conversation_id: 'convA',
  topic: 'A made-up topic',
  description: 'A made-up description',
  is_active: true,
  is_draft: false,
  is_data_open: false,
  owner_sees_participation_stats: false,
  strict_moderation: false,
  treevite_enabled: false,
  topics_enabled: false,
  use_xid_whitelist: true,
  xid_required: false,
  vis_type: 1,
  write_type: 0,
  help_type: 1,
  subscribe_type: 0,
  loading: false,
  error: null,
  optimistic: 0,
  ...overrides
})

let net
let held

beforeEach(() => {
  held = null
  net = recordRequests({
    respond: (r) => {
      if (r.method === 'PUT' && r.path === '/api/v3/conversations') {
        if (held) return held.promise
        return { ...r.body }
      }
      if (r.path === '/api/v3/delphi/me') return { delphi_entitled: true }
      if (r.path === '/api/v3/comments') return []
      return {}
    }
  })
  jest.spyOn(authUtils, 'useUser').mockReturnValue({ user: { uid: 4242 } })
})

afterEach(() => {
  net.restore()
  jest.restoreAllMocks()
})

const renderConfig = async (conversationData, { entitled = false } = {}) => {
  const store = configureStore({
    reducer: rootReducer,
    preloadedState: { conversationData },
    middleware: (getDefault) => getDefault({ serializableCheck: false, immutableCheck: false })
  })
  const page = entitled ? (
    <Polis2AccessProvider>
      <ConversationConfig />
    </Polis2AccessProvider>
  ) : (
    <ConversationConfig />
  )
  render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <ConversationDataProvider>{page}</ConversationDataProvider>
      </Provider>
    </ThemeUIProvider>
  )
  if (entitled) {
    await screen.findByTestId('topics_enabled')
  }
  await settle()
  net.clear()
  return store
}

// Lets every pending token read, fetch and reply run.
const settle = () =>
  act(async () => {
    for (let i = 0; i < 10; i++) await Promise.resolve()
  })

const expectedPut = (before, field, value) => Object.assign({}, before, { [field]: value })

const expectPuts = (bodies) => {
  const writes = net.writes()
  expect(writes).toHaveLength(bodies.length)
  writes.forEach((w, i) => {
    expect(w.method).toBe('PUT')
    expect(w.path).toBe('/api/v3/conversations')
    expect(w.query).toBe('')
    expect(w.auth).toBe(TOKEN)
    // Byte equality: every key, its type and the key order.
    expect(w.rawBody).toBe(JSON.stringify(bodies[i]))
    expect(Object.keys(w.body)).toEqual(Object.keys(bodies[i]))
  })
}

describe('Configure: a setting is changed only by its checkbox', () => {
  const BOOLEANS = ['is_active', 'strict_moderation', 'treevite_enabled', 'topics_enabled']
  const INTEGERS = ['vis_type', 'write_type', 'help_type', 'subscribe_type']

  describe.each(BOOLEANS)('%s', (field) => {
    const entitled = field === 'topics_enabled'

    it.each([
      [true, false],
      [false, true]
    ])('from %s, one click sends one PUT of the whole snapshot with %s', async (from, to) => {
      const store = await renderConfig(snapshot({ [field]: from }), { entitled })
      const before = store.getState().conversationData
      fireEvent.click(screen.getByTestId(field))
      await waitFor(() => expect(net.writes()).toHaveLength(1))
      await settle()
      expectPuts([expectedPut(before, field, to)])
      expect(typeof net.writes()[0].body[field]).toBe('boolean')
      expect(net.requests).toHaveLength(1)
    })

    it('a click on its explanation text or anywhere else in its row sends nothing', async () => {
      await renderConfig(snapshot(), { entitled })
      const input = screen.getByTestId(field)
      const row = input.parentElement.parentElement
      const targets = [row]
        .concat(Array.from(row.querySelectorAll('div, span')))
        .filter((el) => el !== input)
      expect(targets.length).toBeGreaterThan(1)
      for (const el of targets) fireEvent.click(el)
      await settle()
      expect(net.requests).toHaveLength(0)
    })
  })

  describe.each(INTEGERS)('%s', (field) => {
    it.each([
      [1, 0],
      [0, 1]
    ])('from %s, one click sends one PUT with the number %s', async (from, to) => {
      const store = await renderConfig(snapshot({ [field]: from }))
      const before = store.getState().conversationData
      fireEvent.click(screen.getByTestId(field))
      await waitFor(() => expect(net.writes()).toHaveLength(1))
      await settle()
      expectPuts([expectedPut(before, field, to)])
      expect(typeof net.writes()[0].body[field]).toBe('number')
      expect(net.requests).toHaveLength(1)
    })

    it('a click on its explanation text or anywhere else in its row sends nothing', async () => {
      await renderConfig(snapshot())
      const input = screen.getByTestId(field)
      const row = input.parentElement.parentElement
      const targets = [row]
        .concat(Array.from(row.querySelectorAll('div, span')))
        .filter((el) => el !== input)
      for (const el of targets) fireEvent.click(el)
      await settle()
      expect(net.requests).toHaveLength(0)
    })
  })

  it('a click on the failure text sends nothing', async () => {
    await renderConfig(snapshot({ error: 'made-up failure' }))
    fireEvent.click(screen.getByText('Error Saving'))
    await settle()
    expect(net.requests).toHaveLength(0)
  })

  it('a click on the captions and headings sends nothing', async () => {
    await renderConfig(snapshot())
    for (const text of ['Configure', 'Topic', 'Description', 'Seed Comments']) {
      fireEvent.click(screen.getByText(text))
    }
    await settle()
    expect(net.requests).toHaveLength(0)
  })
})

describe('Configure: topic and description save on every blur', () => {
  it.each(['topic', 'description'])('%s blur unchanged sends one PUT', async (field) => {
    const store = await renderConfig(snapshot())
    const before = store.getState().conversationData
    fireEvent.blur(screen.getByTestId(field))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    await settle()
    expectPuts([expectedPut(before, field, before[field])])
    expect(typeof net.writes()[0].body[field]).toBe('string')
  })

  it.each([
    ['topic', ' An edited topic '],
    ['description', 'An edited\ndescription ']
  ])(
    '%s typing sends nothing; the blur sends the snapshot with the typed text',
    async (field, text) => {
      const store = await renderConfig(snapshot())
      fireEvent.change(screen.getByTestId(field), { target: { value: text } })
      await settle()
      expect(net.requests).toHaveLength(0)
      const before = store.getState().conversationData
      expect(before[field]).toBe(text)
      expect(typeof before.optimistic).toBe('number')
      fireEvent.blur(screen.getByTestId(field))
      await waitFor(() => expect(net.writes()).toHaveLength(1))
      await settle()
      expectPuts([expectedPut(before, field, text)])
    }
  )

  it('a second blur while the first PUT is held starts its own PUT at once, with loading in it', async () => {
    const store = await renderConfig(snapshot())
    held = deferred()
    const first = store.getState().conversationData
    fireEvent.blur(screen.getByTestId('topic'))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    const second = store.getState().conversationData
    expect(second.loading).toBe(true)
    fireEvent.blur(screen.getByTestId('description'))
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    expectPuts([
      expectedPut(first, 'topic', first.topic),
      expectedPut(second, 'description', second.description)
    ])
    await act(async () => held.resolve({}))
    await settle()
    expect(net.writes()).toHaveLength(2)
  })
})

describe('Configure: seed comments', () => {
  it('Submit sends one POST /comments of the textarea text, and the three comment reads', async () => {
    await renderConfig(snapshot())
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: 'A made-up seed' } })
    await settle()
    expect(net.requests).toHaveLength(0)
    fireEvent.click(screen.getAllByText('Submit')[0])
    await waitFor(() => expect(net.requests).toHaveLength(4))
    await settle()
    const writes = net.writes()
    expect(writes).toHaveLength(1)
    expect(writes[0]).toMatchObject({ method: 'POST', path: '/api/v3/comments', query: '' })
    expect(writes[0].auth).toBe(TOKEN)
    expect(writes[0].rawBody).toBe(
      JSON.stringify({ txt: 'A made-up seed', conversation_id: 'convA', is_seed: true })
    )
    expect(
      net
        .lines()
        .filter((l) => l.startsWith('GET'))
        .sort()
    ).toEqual([...COMMENT_READS].sort())
    expect(net.requests).toHaveLength(4)
  })

  it('Submit with an empty textarea still sends the POST', async () => {
    await renderConfig(snapshot())
    fireEvent.click(screen.getAllByText('Submit')[0])
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    await settle()
    expect(net.writes()[0].rawBody).toBe(
      JSON.stringify({ txt: '', conversation_id: 'convA', is_seed: true })
    )
  })

  it('a CSV upload sends one POST /comments-bulk of the file text as read, and nothing else', async () => {
    await renderConfig(snapshot())
    const csv =
      'comment_text\r\n"A made-up seed, with a comma"\r\nUne graine inventée é\r\n  spaced  \n'
    const button = screen.getByTestId('upload-csv-button')
    expect(button).toBeDisabled()
    fireEvent.change(document.getElementById('csvFile'), {
      target: { files: [new File([csv], 'made-up.csv', { type: 'text/csv' })] }
    })
    await waitFor(() => expect(button).toBeEnabled())
    fireEvent.click(button)
    await waitFor(() => expect(net.requests).toHaveLength(1))
    await settle()
    expect(net.requests).toHaveLength(1)
    expect(net.writes()[0]).toMatchObject({
      method: 'POST',
      path: '/api/v3/comments-bulk',
      query: '',
      auth: TOKEN
    })
    expect(net.writes()[0].rawBody).toBe(
      JSON.stringify({ csv, conversation_id: 'convA', is_seed: true })
    )
  })
})

describe('Configure: what one save leaves for the next', () => {
  it("the server's reply to a save is what the next save's snapshot carries", async () => {
    net.restore()
    net = recordRequests({
      respond: (r) =>
        r.method === 'PUT'
          ? { ...r.body, topic: 'The topic as the server stored it', modified: 1700000000000 }
          : {}
    })
    const store = await renderConfig(snapshot())
    const first = store.getState().conversationData
    fireEvent.blur(screen.getByTestId('topic'))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    await settle()
    expect(screen.getByTestId('topic')).toHaveValue('The topic as the server stored it')
    const before = store.getState().conversationData
    fireEvent.blur(screen.getByTestId('description'))
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    await settle()
    expectPuts([
      expectedPut(first, 'topic', 'A made-up topic'),
      expectedPut(before, 'description', 'A made-up description')
    ])
    expect(net.writes()[1].body.topic).toBe('The topic as the server stored it')
    expect(net.writes()[1].body.modified).toBe(1700000000000)
  })

  it('a refused save shows its failure, and the next save carries the refusal in its snapshot', async () => {
    jest.spyOn(console, 'error').mockImplementation(() => {})
    let puts = 0
    net.restore()
    net = recordRequests({
      respond: (r) => {
        if (r.method !== 'PUT') return {}
        puts += 1
        return puts === 1 ? reply(500, 'made-up refusal') : { ...r.body }
      }
    })
    await renderConfig(snapshot())
    fireEvent.blur(screen.getByTestId('topic'))
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    expect(await screen.findByText('Error Saving')).toBeInTheDocument()
    fireEvent.blur(screen.getByTestId('description'))
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    await settle()
    expect(net.writes()[1].body.error).toEqual({ responseText: 'made-up refusal', status: 500 })
    expect(net.writes()[1].body.description).toBe('A made-up description')
  })
})

describe('Configure: a seed and the reads that follow it', () => {
  it('Submit sends the POST, then the three comment reads in order, before the POST is answered', async () => {
    const post = deferred()
    net.restore()
    net = recordRequests({
      respond: (r) => (r.method === 'POST' ? post.promise : r.path === '/api/v3/comments' ? [] : {})
    })
    await renderConfig(snapshot())
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: 'A made-up seed' } })
    fireEvent.click(screen.getAllByText('Submit')[0])
    await waitFor(() => expect(net.requests).toHaveLength(4))
    expect(net.lines()).toEqual(['POST /api/v3/comments', ...COMMENT_READS])
    await act(async () => post.resolve({ tid: 1, currentPid: 0 }))
    await settle()
    expect(net.requests).toHaveLength(4)
  })

  it('the seed is sent as typed, its spaces and line ending kept', async () => {
    await renderConfig(snapshot())
    const text = '  A made-up seed, spaced  \n'
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: text } })
    fireEvent.click(screen.getAllByText('Submit')[0])
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    await settle()
    expect(net.writes()[0].rawBody).toBe(
      JSON.stringify({ txt: text, conversation_id: 'convA', is_seed: true })
    )
  })

  it('after a seed is accepted the field is empty, and Submit again sends an empty seed', async () => {
    await renderConfig(snapshot())
    fireEvent.change(screen.getByTestId('seed_form'), { target: { value: 'A made-up seed' } })
    fireEvent.click(screen.getAllByText('Submit')[0])
    await waitFor(() => expect(net.writes()).toHaveLength(1))
    await settle()
    expect(screen.getByTestId('seed_form')).toHaveValue('')
    fireEvent.click(screen.getAllByRole('button', { name: 'Success!' })[0])
    await waitFor(() => expect(net.writes()).toHaveLength(2))
    await settle()
    expect(net.writes()[1]).toMatchObject({ method: 'POST', path: '/api/v3/comments', query: '' })
    expect(net.writes()[1].rawBody).toBe(
      JSON.stringify({ txt: '', conversation_id: 'convA', is_seed: true })
    )
  })
})
